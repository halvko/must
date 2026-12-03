//! The WebAssembly backend: MIR in, a self-contained `.wasm` module out.
//!
//! **No runtime.** The generated module has no garbage collector, no
//! unwinder, no scheduler and no support library. What it does have is
//! exactly what the three-layer platform model (P01) permits: platform
//! *imports* for effects (`print`), data segments for string literals and
//! const-baked statics, a shadow stack for locals that are borrowed or have
//! their address taken (a global and the memory past the static data;
//! see `emit.rs`), and `unreachable` for traps. The heap is not runtime
//! either: `alloc_array`/`dealloc_array` call the prelude's size-class allocator,
//! ordinary Must code compiled like the program's own, over a few
//! linear-memory builtins (`mono::MemoryOp`). The module IS a platform
//! instance: it exports `main`, and the host supplies the effects.
//!
//! **What compilation means here.** Every reachable function is
//! monomorphized (`mono.rs`), laid out into `i64` slots (`layout.rs`) and
//! emitted as one wasm function (`emit.rs`). Trait dictionaries are
//! resolved at compile time and disappear: a bound-directed call becomes a
//! direct `call`. Nothing is dispatched dynamically anywhere.
//!
//! **Refusals, never silence.** Anything the backend cannot compile (the
//! string and stdin builtins, an address crossing an `extern` signature to anything
//! but 64-bit integers or arrays of them, a callee it cannot pin down) is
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
    /// `alloc_array` of zero elements: reserved, as under the interpreter.
    ZeroAllocation,
}

impl TrapKind {
    /// Every kind, in code order: a kind's position here is the code the
    /// trap table and the JS host (`tools/must-wasm.js`) know it by.
    pub const ALL: [TrapKind; 8] = [
        TrapKind::Panic,
        TrapKind::Overflow,
        TrapKind::DivideByZero,
        TrapKind::IndexOutOfBounds,
        TrapKind::Diagnostic,
        TrapKind::Internal,
        TrapKind::StackOverflow,
        TrapKind::ZeroAllocation,
    ];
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

    /// Place a static's value — its slots, 8 bytes apiece, 8-aligned —
    /// and answer its address.
    pub fn place_static(&mut self, item: &ItemLoc, slots: &[i64]) -> u32 {
        let offset = self.data.len().next_multiple_of(8);
        self.data.resize(offset, 0);
        for slot in slots {
            self.data.extend_from_slice(&slot.to_le_bytes());
        }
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
    ZeroAllocation,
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
            TrapKey::ZeroAllocation => (
                TrapKind::ZeroAllocation,
                eval::ZERO_ALLOCATION.to_owned(),
                true,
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

/// Declare one wasm import per `extern` ITEM the program actually calls, and
/// answer the name -> function-index map the emitter calls through.
///
/// Reachability is monomorphization's answer, not a scan of the file: an
/// `extern` item nothing calls costs the module nothing, which is the same
/// dead-code rule every other item follows. The module name is `must` and
/// the field name is the declaring `static`'s own name — the declaration is
/// the whole contract, and there is no override surface to disagree with it.
///
/// CALL THIS AFTER every builtin import and before the first defined
/// function: the module's existing imports are the names it reserves, and
/// imports own the low function-index space.
fn collect_extern_imports(
    mono: &mut mono::Mono<'_>,
    module: &mut Module,
) -> Result<FxHashMap<String, u32>, CompileError> {
    let order = mono.order.clone();
    let mut indices: FxHashMap<String, u32> = FxHashMap::default();
    // Deterministic: instance registration order, then block order within
    // an instance — the same discipline `Mono::register` uses, so a module
    // is byte-identical across runs.
    let mut seen: Vec<(String, Vec<ValType>, Vec<ValType>)> = Vec::new();
    for key in &order {
        let analysis = mono.analyze(key);
        let mut sites: Vec<(usize, &mono::CallTarget)> = analysis
            .calls
            .iter()
            .map(|(block, target)| (block.into_raw().into_u32() as usize, target))
            .collect();
        sites.sort_by_key(|(block, _)| *block);
        for (_, target) in sites {
            if let mono::CallTarget::Extern {
                name,
                params,
                results,
                site,
            } = target
            {
                // A name the compiler already imports under is RESERVED.
                // Two imports of one `(module, field)` is a module with two
                // answers to the same question, and an engine resolves both
                // — so this is a silent-wrong-answer class, not a missing
                // feature. The reserved set is whatever the module imports
                // ALREADY, so a future sibling of `print` reserves itself by
                // being declared above this function's one call site — which
                // it must be anyway, since imports own the low index space.
                if module.imports_func(IMPORT_MODULE, name) {
                    return Err(CompileError::Rejected {
                        message: format!(
                            "an `extern` item may not be named `{name}`: this backend already \
                             imports `{IMPORT_MODULE}.{name}` for the builtin of that name, \
                             and a module cannot import one name twice"
                        ),
                        origin: Some(site.blame(mono.db)),
                    });
                }
                if !seen.iter().any(|(known, _, _)| known == name) {
                    seen.push((name.clone(), params.clone(), results.clone()));
                }
            }
        }
    }
    for (name, params, results) in seen {
        let ty = module.func_type(params, results);
        let index = module.import_func(IMPORT_MODULE, &name, ty);
        indices.insert(name, index);
    }
    Ok(indices)
}

/// The name of the exported entry point. P01: the platform owns `main`.
pub const ENTRY_EXPORT: &str = "main";
/// The module effects are imported from.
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

/// Bytes of shadow stack a compiled program has; deeper recursion traps as
/// a stack overflow.
const STACK_RESERVE: i64 = 1 << 20;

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
    let lowered = mir::mir_checked(db, entry.to_id(db));
    let Some(root) = lowered.root else {
        return Err(CompileError::NoEntry(format!(
            "`{}` has no value to run",
            entry.display_name()
        )));
    };

    let mut mono = mono::Mono::new(db);
    let key = mono::InstanceKey {
        func: mono::FnRef {
            value: eval::FnValue {
                item: entry.clone(),
                body: root,
                const_args: Vec::new(),
            },
            type_args: Vec::new(),
        },
        arg_statics: Vec::new(),
    };
    mono.register(&key).map_err(CompileError::Unsupported)?;

    let mut module = Module::new();
    let print_ty = module.func_type(vec![ValType::I32, ValType::I32], Vec::new());
    let print = module.import_func(IMPORT_MODULE, "print", print_ty);
    // The `extern` items' imports, declared BEFORE any defined function:
    // imports own the low function-index space, so the whole set has to be
    // known here. It is — monomorphization has already walked every reachable body and
    // resolved each call site, signature included.
    //
    // `print` stays hand-written above — where `collect_extern_imports`
    // sees it, and so reserves its name — rather than becoming an `extern`
    // declaration in every program: it is a builtin, and `str`'s (offset,
    // length) pair is a platform ABI this backend decided by accident (see
    // `platform-codegen-and-tooling.md`) — not something a user-written
    // signature can spell today.
    let extern_imports = collect_extern_imports(&mut mono, &mut module)?;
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
    // Where the shadow stack ends and the prelude's allocator starts
    // handing out memory, set once the static data's size is known.
    let heap_base = (needs_stack || mono.uses_heap).then(|| module.global(ValType::I64, false, 0));

    let mut data = StaticData::default();
    let mut traps = Traps::default();
    let mut func_indices = Vec::with_capacity(mono.order.len());

    // Two passes: every function index must exist before any body that
    // calls it is written.
    {
        let mut emitter = emit::Emitter {
            mono: &mut mono,
            data: &mut data,
            traps: &mut traps,
            print,
            str_eq,
            trap_global,
            panic_offset,
            panic_len,
            func_indices: &[],
            stack_pointer,
            heap_base,
            borrowed: &borrowed,
            extern_imports: &extern_imports,
        };
        let mut signatures = Vec::with_capacity(order.len());
        for key in &order {
            signatures.push(emitter.signature(key).map_err(CompileError::Unsupported)?);
        }
        for (key, (params, results)) in order.iter().zip(signatures) {
            let ty = module.func_type(params, results);
            let name = emitter.mono.mangle(key);
            func_indices.push(module.declare_func(ty, name));
        }
    }
    let entry_results = {
        let mut emitter = emit::Emitter {
            mono: &mut mono,
            data: &mut data,
            traps: &mut traps,
            print,
            str_eq,
            trap_global,
            panic_offset,
            panic_len,
            func_indices: &func_indices,
            stack_pointer,
            heap_base,
            borrowed: &borrowed,
            extern_imports: &extern_imports,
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
        emitter
            .signature(&key)
            .map_err(CompileError::Unsupported)?
            .1
            .len()
    };

    module.set_body(str_eq, emit::str_eq_body());

    // One page holds 64KiB of static data; grow only if a program needs
    // more. The shadow stack takes the next `STACK_RESERVE` bytes past it,
    // its prologues growing memory as frames need it, and the heap starts
    // where the stack ends.
    let pages = (data.data.len() as u32).div_ceil(65_536).max(1);
    let data_end = data.data.len().next_multiple_of(8) as i64;
    if let Some(sp) = stack_pointer {
        module.set_global_init(sp, data_end);
    }
    if let Some(heap) = heap_base {
        let reserve = if stack_pointer.is_some() {
            STACK_RESERVE
        } else {
            0
        };
        // Never 0: the allocator answers 0 for "out of memory".
        module.set_global_init(heap, (data_end + reserve).max(8));
    }
    module.memory(pages);
    if !data.data.is_empty() {
        module.data_segment(0, data.data.clone());
    }
    module.export("memory", ExportKind::Memory, 0);
    module.export("trap_code", ExportKind::Global, trap_global);
    module.export("panic_message_offset", ExportKind::Global, panic_offset);
    module.export("panic_message_len", ExportKind::Global, panic_len);
    module.export(ENTRY_EXPORT, ExportKind::Func, func_indices[0]);
    module.custom_section("must.traps", encode_traps(&traps.entries));

    Ok(Artifact {
        wasm: module.finish(),
        traps: traps.entries,
        entry_results,
        instances: order.len(),
    })
}

/// A trap kind's byte in the `must.traps` section; `tools/must-wasm.js`
/// names them by the same index.
fn kind_code(kind: TrapKind) -> u8 {
    let code = TrapKind::ALL.iter().position(|k| *k == kind);
    code.expect("every trap kind is in `TrapKind::ALL`") as u8
}

/// The trap table, as a custom section: a disassembler (or a host with no
/// access to this crate) can still say which trap fired.
fn encode_traps(entries: &[TrapInfo]) -> Vec<u8> {
    let mut out = Vec::new();
    wasm::uleb(&mut out, entries.len() as u64);
    for entry in entries {
        out.push(kind_code(entry.kind));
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

    #[test]
    fn the_js_host_names_every_trap_kind() {
        let js = include_str!("../../../tools/must-wasm.js");
        let start = js
            .find("const TRAP_KINDS = [")
            .expect("the JS host's kind table");
        let end = start + js[start..].find("];").expect("the table's end");
        let names: Vec<&str> = js[start..end].split('"').skip(1).step_by(2).collect();
        let kinds: Vec<String> = TrapKind::ALL.iter().map(|k| format!("{k:?}")).collect();
        assert_eq!(names, kinds);
    }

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
