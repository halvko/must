//! The WebAssembly backend: MIR in, a self-contained `.wasm` module out.
//!
//! **No runtime.** The generated module has no garbage collector, no
//! unwinder, no scheduler and no support library. What it does have is
//! exactly what the three-layer platform model (P01) permits: platform
//! *imports* for effects (`print`), data segments for string literals and
//! const-baked statics, a shadow stack for locals that are borrowed or have
//! their address taken (a global and the memory past the static data;
//! see `emit.rs`), and `unreachable` for traps. The module IS a platform
//! instance: it exports `main`, and the host supplies the effects.
//!
//! **What compilation means here.** Every reachable function is
//! monomorphized (`mono.rs`), laid out into `i64` slots in locals and the
//! target's byte layout in memory (`layout.rs`) and
//! emitted as one wasm function (`emit.rs`). Trait dictionaries are
//! resolved at compile time and disappear: a bound-directed call becomes a
//! direct `call`. Nothing is dispatched dynamically anywhere.
//!
//! **Refusals, never silence.** Anything the backend cannot compile (the
//! heap builtins, a record passed by value to an `export`, a callee it
//! cannot pin down) is
//! reported as a located "not supported by the wasm backend yet" diagnostic
//! naming the construct. A program either compiles to something that
//! behaves exactly like the interpreter (which the differential harness
//! checks) or is refused, except where the language leaves the answer
//! open: undefined behavior (a bad deref, `add` off an array element)
//! compiles unchecked, and the comparison of pointers M03 leaves
//! unspecified is plain address equality.

pub mod emit;
pub mod layout;
pub mod mono;
pub mod wasm;

use base_db::Db;
use hir::{IntKind, ItemLoc};
use rustc_hash::FxHashMap;

pub use mono::Refusal;

use crate::wasm::{ExportKind, Module, ValType};

/// A compiled module plus everything a host needs to interpret what it
/// does.
pub struct Artifact {
    pub wasm: Vec<u8>,
    /// The reason table `trap_code` indexes into.
    pub traps: Vec<TrapInfo>,
    /// How many `i64` results the exported entry point returns.
    pub entry_results: usize,
    /// How many functions monomorphization produced.
    pub instances: usize,
}

/// Why a compiled program stopped. The compiled module writes the index of
/// one of these into its exported `trap_code` global immediately before
/// executing `unreachable`, so a host can always say WHICH trap fired —
/// and compare it with what the interpreter would have reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrapInfo {
    pub kind: TrapKind,
    /// The interpreter's message for this trap — in full when the backend
    /// can know it exactly, otherwise the prefix it must start with (an
    /// overflow message names the operand values, which only exist at
    /// runtime).
    pub message: String,
    /// Whether `message` is the whole message or only its beginning.
    pub exact: bool,
    /// What the backend knows about this trap beyond the message it can
    /// promise — the operation and type behind an overflow, say. Never
    /// compared against the interpreter; it exists so a `.wasm` can still
    /// explain itself.
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrapKind {
    /// `panic("…")`.
    Panic,
    /// The ruled overflow semantics: every arithmetic operation traps
    /// rather than wrapping.
    Overflow,
    DivideByZero,
    IndexOutOfBounds,
    /// A `mir::TerminatorKind::Trap` — a diagnostic the editor already
    /// shows, executed. Includes a non-exhaustive `match` reaching an
    /// uncovered case.
    Diagnostic,
    /// A block MIR marked unreachable was entered: a compiler bug if it
    /// ever fires.
    Internal,
    /// The shadow stack outgrew the memory the engine would give it. The
    /// interpreter's limit is a frame count instead, so the two sides give
    /// up at different depths (see the harness's known gaps).
    StackOverflow,
}

#[derive(Debug, Clone)]
pub enum CompileError {
    /// A construct this backend does not compile yet.
    Unsupported(Refusal),
    /// The entry item has nothing to run.
    NoEntry(String),
    /// A program this backend refuses for a reason that is NOT a missing
    /// feature — nothing here is waiting to be built, so it must not be
    /// reported with [`CompileError::Unsupported`]'s "yet".
    Rejected {
        message: String,
        origin: Option<(ItemLoc, hir::ExprId)>,
    },
}

impl CompileError {
    pub fn message(&self) -> String {
        match self {
            CompileError::Unsupported(refusal) => refusal.message(),
            CompileError::NoEntry(message) => message.clone(),
            CompileError::Rejected { message, .. } => message.clone(),
        }
    }

    pub fn origin(&self) -> Option<(ItemLoc, hir::ExprId)> {
        match self {
            CompileError::Unsupported(refusal) => refusal.origin.clone(),
            CompileError::NoEntry(_) => None,
            CompileError::Rejected { origin, .. } => origin.clone(),
        }
    }
}

/// The module's static data: every string literal, interned by content,
/// and the baked value of every `static` that has a place, in one data
/// segment. Only a `static`'s `shared mut` fields (#186) may be written;
/// any other write is undefined behavior.
#[derive(Debug, Default)]
pub struct StaticData {
    data: Vec<u8>,
    offsets: FxHashMap<String, u32>,
    statics: FxHashMap<ItemLoc, u32>,
}

impl StaticData {
    /// Returns `(offset, length)` — the two slots a `str` value occupies.
    pub fn intern(&mut self, text: &str) -> (u32, u32) {
        let len = text.len() as u32;
        if let Some(offset) = self.offsets.get(text) {
            return (*offset, len);
        }
        let offset = self.data.len() as u32;
        self.data.extend_from_slice(text.as_bytes());
        self.offsets.insert(text.to_owned(), offset);
        (offset, len)
    }

    /// Where a borrowed static's value was placed, if it has been.
    pub fn static_offset(&self, item: &ItemLoc) -> Option<u32> {
        self.statics.get(item).copied()
    }

    /// Place a static's value — its bytes in memory, at `align` — and
    /// answer its address.
    pub fn place_static(&mut self, item: &ItemLoc, bytes: &[u8], align: u32) -> u32 {
        let offset = self.data.len().next_multiple_of(align as usize);
        self.data.resize(offset, 0);
        self.data.extend_from_slice(bytes);
        let offset = offset as u32;
        self.statics.insert(item.clone(), offset);
        offset
    }
}

/// A trap identified by a few copyable facts, so a site can look up its
/// entry without building the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrapKey {
    Overflow {
        kind: IntKind,
        symbol: &'static str,
    },
    DivideByZero,
    RemainderByZero,
    /// A constant index the checker already reported.
    IndexConstant {
        len: u32,
        index: u128,
    },
    /// A runtime index: the message ends with a value only the run knows.
    IndexDynamic {
        len: u32,
    },
    /// A `panic` whose message is computed at runtime.
    PanicRuntime,
    Unreachable,
    /// The shadow stack outgrew the memory the engine would give it.
    StackOverflow,
}

impl TrapKey {
    fn render(self) -> TrapInfo {
        let (kind, message, exact, detail) = match self {
            // The interpreter's overflow message names the operand values,
            // so the entry carries the prefix and the operation as detail.
            TrapKey::Overflow { kind, symbol } => (
                TrapKind::Overflow,
                "arithmetic overflow: ".to_owned(),
                false,
                format!("`{symbol}` on `{}`", kind.name()),
            ),
            TrapKey::DivideByZero => (
                TrapKind::DivideByZero,
                hir::diag::DIVIDE_BY_ZERO.to_owned(),
                true,
                String::new(),
            ),
            TrapKey::RemainderByZero => (
                TrapKind::DivideByZero,
                hir::diag::REMAINDER_BY_ZERO.to_owned(),
                true,
                String::new(),
            ),
            TrapKey::IndexConstant { len, index } => (
                TrapKind::IndexOutOfBounds,
                hir::diag::index_out_of_bounds(u128::from(len), index),
                true,
                String::new(),
            ),
            TrapKey::IndexDynamic { len } => (
                TrapKind::IndexOutOfBounds,
                format!("index out of bounds: the length is {len} but the index is "),
                false,
                String::new(),
            ),
            TrapKey::PanicRuntime => (
                TrapKind::Panic,
                String::new(),
                false,
                "the message is computed at runtime; read it from the `panic_message` globals"
                    .to_owned(),
            ),
            TrapKey::Unreachable => (
                TrapKind::Internal,
                "entered an unreachable block".to_owned(),
                true,
                String::new(),
            ),
            TrapKey::StackOverflow => (
                TrapKind::StackOverflow,
                "stack overflow".to_owned(),
                false,
                String::new(),
            ),
        };
        TrapInfo {
            kind,
            message,
            exact,
            detail,
        }
    }
}

#[derive(Debug, Default)]
pub struct Traps {
    entries: Vec<TrapInfo>,
    keyed: FxHashMap<TrapKey, u32>,
    texts: FxHashMap<TrapKind, FxHashMap<Box<str>, u32>>,
}

impl Traps {
    pub fn intern_key(&mut self, key: TrapKey) -> u32 {
        if let Some(index) = self.keyed.get(&key) {
            return *index;
        }
        let index = push(&mut self.entries, key.render());
        self.keyed.insert(key, index);
        index
    }

    /// An exact message known at compile time: a `panic` literal or a
    /// planted diagnostic.
    pub fn intern_text(&mut self, kind: TrapKind, message: &str) -> u32 {
        let texts = self.texts.entry(kind).or_default();
        if let Some(index) = texts.get(message) {
            return *index;
        }
        let index = push(
            &mut self.entries,
            TrapInfo {
                kind,
                message: message.to_owned(),
                exact: true,
                detail: String::new(),
            },
        );
        texts.insert(message.into(), index);
        index
    }
}

fn push(entries: &mut Vec<TrapInfo>, entry: TrapInfo) -> u32 {
    entries.push(entry);
    (entries.len() - 1) as u32
}

/// The imports the reachable program calls.
///
/// Reachability is monomorphization's answer, not a scan of the file: an
/// `extern` item nothing calls costs the module nothing, which is the same
/// dead-code rule every other item follows.
struct Imports {
    /// Whether any reachable body calls the `print` builtin.
    print: bool,
    /// Each `extern` link called, with its boundary view and its first
    /// call site. Every declaration of one `(provider, foreign name)` pair
    /// is one import (E6); the front end has already refused two
    /// declarations of one pair with different types, so the first speaks
    /// for all.
    externs: Vec<ExternImport>,
}

struct ExternImport {
    link: hir::ExternLink,
    signature: layout::ForeignSignature,
    name: String,
    site: mono::ExternSite,
}

fn reachable_imports(mono: &mut mono::Mono<'_>) -> Imports {
    let order = mono.order.clone();
    let mut imports = Imports {
        print: false,
        externs: Vec::new(),
    };
    // Deterministic: instance registration order, then block order within
    // an instance — the same discipline `Mono::register` uses, so a module
    // is byte-identical across runs.
    for key in &order {
        let analysis = mono.analyze(key);
        let mut sites: Vec<(usize, &mono::CallTarget)> = analysis
            .calls
            .iter()
            .map(|(block, target)| (block.into_raw().into_u32() as usize, target))
            .collect();
        sites.sort_by_key(|(block, _)| *block);
        for (_, target) in sites {
            match target {
                mono::CallTarget::Print => imports.print = true,
                mono::CallTarget::Extern {
                    name,
                    link,
                    signature,
                    site,
                } if !imports.externs.iter().any(|known| known.link == **link) => {
                    imports.externs.push(ExternImport {
                        link: (**link).clone(),
                        signature: signature.clone(),
                        name: name.clone(),
                        site: site.clone(),
                    });
                }
                _ => {}
            }
        }
    }
    imports
}

/// Declare one wasm import per `extern` link, and answer the link ->
/// function-index map the emitter calls through.
///
/// CALL THIS AFTER every builtin import and before the first defined
/// function: the module's existing imports are the pairs it reserves, and
/// imports own the low function-index space.
fn declare_extern_imports(
    db: &dyn Db,
    module: &mut Module,
    externs: Vec<ExternImport>,
) -> Result<FxHashMap<hir::ExternLink, u32>, CompileError> {
    let mut indices = FxHashMap::default();
    for import in externs {
        let ExternImport {
            link,
            signature,
            name,
            site,
        } = import;
        // A pair the compiler already imports for a builtin is RESERVED.
        // Two imports of one `(module, field)` is a module with two answers
        // to the same question, and an engine resolves both — so this is a
        // silent-wrong-answer class, not a missing feature. The reserved
        // set is whatever the module imports ALREADY, so a future sibling
        // of `print` reserves itself by being declared before this runs —
        // which it must be anyway, since imports own the low index space.
        if module.imports_func(&link.lib, &link.name) {
            return Err(CompileError::Rejected {
                message: format!(
                    "the `extern` item `{name}` may not be `{link}`: this backend \
                     already imports `{link}` for the builtin of that name"
                ),
                origin: Some(site.blame(db)),
            });
        }
        let ty = module.func_type(signature.param_types(), signature.result_types());
        let index = module.import_func(&link.lib, &link.name, ty);
        indices.insert(link, index);
    }
    Ok(indices)
}

/// The name of the exported entry point. P01: the platform owns `main`.
pub const ENTRY_EXPORT: &str = "main";
/// The module the builtins' effects are imported from. An `extern` item
/// names its own (E4: there is no default).
pub const IMPORT_MODULE: &str = "must";

/// The native stack [`compile`] must be run on.
///
/// [`compile`] walks the call graph recursively — `mono::Mono::register`
/// descends into every callee and `mono::Mono::analyze` nests its own
/// recursion inside that walk — so its depth caps (`MAX_PATH_DEPTH`,
/// `MAX_ANALYSIS_DEPTH` in `mono.rs`) are only honest if the stack they run
/// on is known. They are calibrated to fit this budget with at least a 2x
/// margin (see `MAX_PATH_DEPTH`), and every caller runs [`compile`] on a
/// thread at least this large — this crate's tests do, and so does
/// the CLI's `compile` subcommand. `must-lsp`'s `pool.rs` is the
/// precedent — the same 8 MiB for the same kind of reason, a recursive
/// walk whose cap assumes a stack.
///
/// [`compile`] cannot provide the thread itself: `salsa::Database` is
/// `Send` but not `Sync`, so a `&dyn Db` cannot cross into a scoped
/// thread.
pub const STACK_BUDGET: usize = 8 * 1024 * 1024;

/// Compile the program whose entry point is `entry`'s initializer — the
/// same body the runner evaluates, so `must run` and `must
/// compile` execute the same code by construction.
///
/// Run this on a thread of at least [`STACK_BUDGET`] bytes: the walk over
/// the call graph is recursive, and the depth caps that keep it finite are
/// calibrated against that budget.
///
/// Monomorphization (`mono.rs`) is deliberately not a salsa query yet: it
/// runs once, whole-program, right here — the right shape for a batch CLI
/// that compiles one entry point and exits, and the wrong one for an
/// editor. Should this backend ever need to be incremental, the query
/// would key on `codegen_wasm::mono::InstanceKey`, not on `eval::Instance`
/// (whose const-args-only key omits the type-argument widths a backend
/// needs; see that type's doc).
pub fn compile(db: &dyn Db, entry: &ItemLoc) -> Result<Artifact, CompileError> {
    let exports = hir::library_exports(db, hir::library::library_of(db, entry.file));
    compile_program(db, Some(entry), exports)
}

/// Compile the library of `file` with no injected entry point: the
/// module's way in is its `export` items (`export("_start")`), each
/// exported under its name.
pub fn compile_exports(db: &dyn Db, file: base_db::SourceFile) -> Result<Artifact, CompileError> {
    let exports = hir::library_exports(db, hir::library::library_of(db, file));
    if exports.is_empty() {
        return Err(CompileError::NoEntry(
            "nothing to compile: the program has no entry point and no `export` items".to_owned(),
        ));
    }
    compile_program(db, None, exports)
}

/// An `export` item: the instance the host calls by `name`, and the
/// boundary view of its signature.
struct Export {
    key: mono::InstanceKey,
    name: String,
    signature: layout::ForeignSignature,
}

/// The instance an `export` item's value is, with its boundary view.
///
/// The front end has already refused an `export` that is not a function
/// or is generic, and `must compile` refuses a program with errors, so a
/// value of any other shape here is a bug in this backend.
fn export_root(
    db: &dyn Db,
    mono: &mut mono::Mono<'_>,
    name: &str,
    item: &ItemLoc,
) -> Result<Export, CompileError> {
    let value = match mono.force_item(item) {
        Ok(eval::Value::Fn(value)) => value,
        // TODO(#327): export the import itself.
        Ok(eval::Value::ExternFn(_)) => {
            return Err(CompileError::Unsupported(Refusal {
                what: format!(
                    "the `export` item `{}`, whose value is an `extern` item (export a \
                     function that calls it)",
                    item.display_name()
                ),
                origin: blame(db, item),
            }));
        }
        Ok(_) => return Err(export_bug(db, item, "a value that is not a function")),
        Err(message) => {
            return Err(CompileError::Rejected {
                message,
                origin: None,
            });
        }
    };
    let hir::Ty::Fn(sig) = hir::ty::signature(db, item.to_id(db)) else {
        return Err(export_bug(db, item, "a type that is not a function's"));
    };
    let signature = layout::ForeignSignature::new(db, &sig.params, &sig.ret).map_err(|err| {
        CompileError::Unsupported(Refusal {
            what: format!(
                "{} in the `export` item `{}`'s signature",
                err.0,
                item.display_name()
            ),
            origin: blame(db, item),
        })
    })?;
    Ok(Export {
        key: mono::InstanceKey {
            func: mono::FnRef {
                value,
                type_args: Vec::new(),
            },
            arg_statics: Vec::new(),
        },
        name: name.to_owned(),
        signature,
    })
}

fn export_bug(db: &dyn Db, item: &ItemLoc, what: &str) -> CompileError {
    CompileError::Rejected {
        message: format!(
            "the `export` item `{}` has {what} (that is a bug in the wasm backend, not in \
             your program)",
            item.display_name()
        ),
        origin: blame(db, item),
    }
}

/// Where a diagnostic about an `export` item points: its value, where the
/// signature is written.
fn blame(db: &dyn Db, item: &ItemLoc) -> Option<(ItemLoc, hir::ExprId)> {
    hir::body::body(db, item.to_id(db))
        .root
        .map(|root| (item.clone(), root))
}

fn compile_program(
    db: &dyn Db,
    entry: Option<&ItemLoc>,
    exports: &[(String, ItemLoc)],
) -> Result<Artifact, CompileError> {
    let mut mono = mono::Mono::new(db);
    let entry = match entry {
        Some(entry) => {
            let lowered = mir::mir_checked(db, entry.to_id(db));
            let Some(root) = lowered.root else {
                return Err(CompileError::NoEntry(format!(
                    "`{}` has no value to run",
                    entry.display_name()
                )));
            };
            Some(mono::InstanceKey {
                func: mono::FnRef {
                    value: eval::FnValue {
                        item: entry.clone(),
                        body: root,
                        const_args: Vec::new(),
                    },
                    type_args: Vec::new(),
                },
                arg_statics: Vec::new(),
            })
        }
        None => None,
    };
    let mut roots = Vec::with_capacity(exports.len());
    for (name, item) in exports {
        roots.push(export_root(db, &mut mono, name, item)?);
    }
    let entry_index = match &entry {
        Some(key) => Some(mono.register(key).map_err(CompileError::Unsupported)?),
        None => None,
    };
    let mut export_indices = Vec::with_capacity(roots.len());
    for root in &roots {
        export_indices.push(
            mono.register(&root.key)
                .map_err(CompileError::Unsupported)?,
        );
    }

    let mut module = Module::new();
    let imports = reachable_imports(&mut mono);
    // `print` is imported only when something prints: an engine refuses an
    // import it has no answer for, and a WASI engine has none for
    // `must.print`.
    //
    // `print` stays hand-written here — where `declare_extern_imports` sees it,
    // and so reserves its name — rather than becoming an `extern`
    // declaration in every program: it is a builtin, and `str`'s (offset,
    // length) pair is a platform ABI this backend decided by accident (see
    // `platform-codegen-and-tooling.md`) — not something a user-written
    // signature can spell today.
    let print = imports.print.then(|| {
        let print_ty = module.func_type(vec![ValType::I32, ValType::I32], Vec::new());
        module.import_func(IMPORT_MODULE, "print", print_ty)
    });
    // The `extern` items' imports, declared BEFORE any defined function:
    // imports own the low function-index space, so the whole set has to be
    // known here. It is — monomorphization has already walked every
    // reachable body and resolved each call site, signature included.
    let extern_imports = declare_extern_imports(db, &mut module, imports.externs)?;
    let order = mono.order.clone();
    let str_eq_ty = module.func_type(
        vec![ValType::I64, ValType::I64, ValType::I64, ValType::I64],
        vec![ValType::I64],
    );
    let str_eq = module.declare_func(str_eq_ty, "must.str_eq".to_owned());
    let trap_global = module.global(ValType::I32, true, -1);
    // Where a runtime-computed `panic` message lives when one fires.
    let panic_offset = module.global(ValType::I64, true, 0);
    let panic_len = module.global(ValType::I64, true, 0);
    // The shadow stack exists only when some reachable body borrows a
    // local. Its start is set once the static data's size is known.
    let borrowed: Vec<Vec<bool>> = order
        .iter()
        .map(|key| {
            let lowered = mir::mir_checked(db, key.func.value.item.to_id(db));
            emit::borrowed_locals(&lowered.bodies[key.func.value.body])
        })
        .collect();
    let needs_stack = borrowed.iter().flatten().any(|&b| b);
    let stack_pointer = needs_stack.then(|| module.global(ValType::I64, true, 0));

    let exported: FxHashMap<_, _> = roots
        .iter()
        .map(|root| (root.key.clone(), root.signature.clone()))
        .collect();

    let mut data = StaticData::default();
    let mut traps = Traps::default();
    let mut func_indices = Vec::with_capacity(mono.order.len());
    // Each instance's result slot count, by registration order.
    let mut result_counts = Vec::with_capacity(order.len());

    // Two passes: every function index must exist before any body that
    // calls it is written.
    {
        let mut emitter = emit::Emitter {
            mono: &mut mono,
            data: &mut data,
            layouts: FxHashMap::default(),
            traps: &mut traps,
            print,
            str_eq,
            trap_global,
            panic_offset,
            panic_len,
            func_indices: &[],
            stack_pointer,
            borrowed: &borrowed,
            extern_imports: &extern_imports,
            exported: &exported,
        };
        let mut signatures = Vec::with_capacity(order.len());
        for key in &order {
            signatures.push(emitter.signature(key).map_err(CompileError::Unsupported)?);
        }
        for (key, (params, results)) in order.iter().zip(signatures) {
            result_counts.push(results.len());
            let ty = module.func_type(params, results);
            let name = emitter.mono.mangle(key);
            func_indices.push(module.declare_func(ty, name));
        }
    }
    {
        let mut emitter = emit::Emitter {
            mono: &mut mono,
            data: &mut data,
            layouts: FxHashMap::default(),
            traps: &mut traps,
            print,
            str_eq,
            trap_global,
            panic_offset,
            panic_len,
            func_indices: &func_indices,
            stack_pointer,
            borrowed: &borrowed,
            extern_imports: &extern_imports,
            exported: &exported,
        };
        let mut bodies = Vec::with_capacity(order.len());
        for (index, key) in order.iter().enumerate() {
            bodies.push(
                emitter
                    .emit(key, index)
                    .map_err(CompileError::Unsupported)?,
            );
        }
        for (index, body) in func_indices.iter().zip(bodies) {
            module.set_body(*index, body);
        }
    }
    let entry_results = entry_index.map_or(0, |index| result_counts[index as usize]);

    module.set_body(str_eq, emit::str_eq_body());

    // One page holds 64KiB of static data; grow only if a program needs
    // more. The shadow stack starts at the next `STACK_ALIGN` boundary past it,
    // and its prologues grow memory as frames need it.
    let pages = (data.data.len() as u32).div_ceil(65_536).max(1);
    if let Some(sp) = stack_pointer {
        module.set_global_init(
            sp,
            data.data
                .len()
                .next_multiple_of(layout::STACK_ALIGN as usize) as i64,
        );
    }
    module.memory(pages);
    if !data.data.is_empty() {
        module.data_segment(0, data.data.clone());
    }
    module.export("memory", ExportKind::Memory, 0);
    module.export("trap_code", ExportKind::Global, trap_global);
    module.export("panic_message_offset", ExportKind::Global, panic_offset);
    module.export("panic_message_len", ExportKind::Global, panic_len);
    if let Some(index) = entry_index {
        module.export(ENTRY_EXPORT, ExportKind::Func, func_indices[index as usize]);
    }
    for (root, index) in roots.iter().zip(export_indices) {
        let item = &root.key.func.value.item;
        // A name the module already exports for its host is not the
        // program's to take.
        if module.exports_name(&root.name) {
            return Err(CompileError::Rejected {
                message: format!(
                    "`{}` may not be exported as `{}`: the compiled module exports `{}` itself",
                    item.display_name(),
                    root.name,
                    root.name
                ),
                origin: blame(db, item),
            });
        }
        module.export(&root.name, ExportKind::Func, func_indices[index as usize]);
    }
    module.custom_section("must.traps", encode_traps(&traps.entries));

    Ok(Artifact {
        wasm: module.finish(),
        traps: traps.entries,
        entry_results,
        instances: order.len(),
    })
}

/// The trap table, as a custom section: a disassembler (or a host with no
/// access to this crate) can still say which trap fired.
fn encode_traps(entries: &[TrapInfo]) -> Vec<u8> {
    let mut out = Vec::new();
    wasm::uleb(&mut out, entries.len() as u64);
    for entry in entries {
        out.push(match entry.kind {
            TrapKind::Panic => 0,
            TrapKind::Overflow => 1,
            TrapKind::DivideByZero => 2,
            TrapKind::IndexOutOfBounds => 3,
            TrapKind::Diagnostic => 4,
            TrapKind::Internal => 5,
            TrapKind::StackOverflow => 6,
        });
        out.push(u8::from(entry.exact));
        wasm::uleb(&mut out, entry.message.len() as u64);
        out.extend_from_slice(entry.message.as_bytes());
        wasm::uleb(&mut out, entry.detail.len() as u64);
        out.extend_from_slice(entry.detail.as_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(traps: &Traps) -> Vec<(TrapKind, &str, bool, &str)> {
        traps
            .entries
            .iter()
            .map(|e| (e.kind, e.message.as_str(), e.exact, e.detail.as_str()))
            .collect()
    }

    /// Interning the same key or text twice yields one entry and one index,
    /// indices follow first use across both paths, and each entry carries
    /// the message the interpreter reports.
    #[test]
    fn traps_dedup_and_keep_first_use_order() {
        let mut traps = Traps::default();
        let add = TrapKey::Overflow {
            kind: IntKind::I32,
            symbol: "+",
        };
        assert_eq!(traps.intern_key(add), 0);
        assert_eq!(traps.intern_text(TrapKind::Panic, "boom"), 1);
        assert_eq!(traps.intern_key(TrapKey::PanicRuntime), 2);
        assert_eq!(traps.intern_text(TrapKind::Panic, ""), 3);
        assert_eq!(traps.intern_text(TrapKind::Diagnostic, "boom"), 4);
        assert_eq!(
            traps.intern_key(TrapKey::IndexConstant { len: 3, index: 5 }),
            5
        );
        assert_eq!(traps.intern_key(TrapKey::IndexDynamic { len: 3 }), 6);
        assert_eq!(traps.intern_key(TrapKey::DivideByZero), 7);
        assert_eq!(traps.intern_key(TrapKey::Unreachable), 8);
        let sub = TrapKey::Overflow {
            kind: IntKind::I32,
            symbol: "-",
        };
        assert_eq!(traps.intern_key(sub), 9);

        assert_eq!(traps.intern_key(add), 0);
        assert_eq!(traps.intern_text(TrapKind::Panic, "boom"), 1);
        assert_eq!(traps.intern_key(TrapKey::PanicRuntime), 2);
        assert_eq!(traps.intern_text(TrapKind::Diagnostic, "boom"), 4);
        assert_eq!(
            traps.intern_key(TrapKey::IndexConstant { len: 3, index: 5 }),
            5
        );
        assert_eq!(traps.intern_key(TrapKey::IndexDynamic { len: 3 }), 6);
        assert_eq!(traps.intern_key(TrapKey::IndexDynamic { len: 4 }), 10);
        assert_eq!(traps.intern_key(TrapKey::StackOverflow), 11);
        assert_eq!(traps.intern_key(TrapKey::StackOverflow), 11);

        let runtime_panic =
            "the message is computed at runtime; read it from the `panic_message` globals";
        assert_eq!(
            summary(&traps),
            [
                (
                    TrapKind::Overflow,
                    "arithmetic overflow: ",
                    false,
                    "`+` on `i32`"
                ),
                (TrapKind::Panic, "boom", true, ""),
                (TrapKind::Panic, "", false, runtime_panic),
                (TrapKind::Panic, "", true, ""),
                (TrapKind::Diagnostic, "boom", true, ""),
                (
                    TrapKind::IndexOutOfBounds,
                    "index out of bounds: the length is 3 but the index is 5",
                    true,
                    "",
                ),
                (
                    TrapKind::IndexOutOfBounds,
                    "index out of bounds: the length is 3 but the index is ",
                    false,
                    "",
                ),
                (
                    TrapKind::DivideByZero,
                    "attempt to divide by zero",
                    true,
                    ""
                ),
                (TrapKind::Internal, "entered an unreachable block", true, ""),
                (
                    TrapKind::Overflow,
                    "arithmetic overflow: ",
                    false,
                    "`-` on `i32`"
                ),
                (
                    TrapKind::IndexOutOfBounds,
                    "index out of bounds: the length is 4 but the index is ",
                    false,
                    "",
                ),
                (TrapKind::StackOverflow, "stack overflow", false, ""),
            ]
        );
    }
}
