//! Lexical scopes and name resolution.
//!
//! [`expr_scopes`] depends only on the item's own [`Body`]; [`resolutions`]
//! additionally reads [`file_scope`] (range-free names of the file's items
//! and imports), so an
//! edit inside another item's body never reaches it, and adding/removing
//! items only re-resolves names — it never re-runs body lowering.

use base_db::{Db, SourceFile};
use la_arena::{Arena, ArenaMap, Idx};
use rustc_hash::FxHashMap;

use crate::body::{BindingId, Body, ExprData, ExprId, Stmt, body};
use crate::item_tree::{GenericParamData, GenericParamKind, ItemKind, TypeRef, item_tree};
use crate::library::{ImportTarget, LibraryId, file_imports};
use crate::ty::{GenericArg, NamedTy, Ty};
use crate::{ItemId, ItemLoc};

pub type ScopeId = Idx<ScopeData>;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExprScopes {
    scopes: Arena<ScopeData>,
    scope_of: ArenaMap<ExprId, ScopeId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScopeData {
    parent: Option<ScopeId>,
    entries: Vec<(String, BindingId)>,
}

impl ExprScopes {
    pub fn scope_of(&self, expr: ExprId) -> Option<ScopeId> {
        self.scope_of.get(expr).copied()
    }

    pub fn resolve_in_scope(&self, mut scope: ScopeId, name: &str) -> Option<BindingId> {
        loop {
            let data = &self.scopes[scope];
            // Latest entry wins, so shadowing within one scope works too.
            if let Some((_, binding)) = data.entries.iter().rev().find(|(n, _)| n == name) {
                return Some(*binding);
            }
            scope = data.parent?;
        }
    }

    /// All bindings visible from `scope`, shadowing respected.
    pub fn visible_bindings(&self, scope: ScopeId) -> Vec<(String, BindingId)> {
        self.visible_bindings_with_depth(scope)
            .into_iter()
            .map(|(name, binding, _)| (name, binding))
            .collect()
    }

    /// [`Self::visible_bindings`] plus each binding's **definition-scope
    /// distance**: how many scope hops separate `scope` from the scope that
    /// declares it (`0` — declared in `scope` itself). Completions rank the
    /// `match` scrutinee slot by exactly this number, nearest first.
    ///
    /// The count is the *real* chain distance, not a hand-made tier list,
    /// because [`compute_expr_scopes`] already allocates one scope per
    /// binding construct: a `let` opens a child scope of the statement
    /// before it, a fn literal's parameters open one under whatever encloses
    /// the literal, and a match arm's bindings open one under the match.
    /// Nesting is therefore strictly monotone — an inner `let` always beats
    /// an outer one, every `let` in a body always beats that body's
    /// parameters, and a closure's own bindings will always beat its
    /// captures' the day closures land, with no rule to add.
    ///
    /// Shadowing: the nearest declaration of a name wins, and the distance
    /// reported is *its* distance (the shadowed outer one is not offered at
    /// all, so its greater distance never competes).
    pub fn visible_bindings_with_depth(&self, scope: ScopeId) -> Vec<(String, BindingId, u32)> {
        let mut seen = FxHashMap::default();
        let mut current = Some(scope);
        let mut depth = 0;
        while let Some(scope) = current {
            let data = &self.scopes[scope];
            for (name, binding) in data.entries.iter().rev() {
                seen.entry(name.clone()).or_insert((*binding, depth));
            }
            current = data.parent;
            depth += 1;
        }
        seen.into_iter()
            .map(|(name, (binding, depth))| (name, binding, depth))
            .collect()
    }
}

#[salsa::tracked(returns(ref))]
pub fn expr_scopes<'db>(db: &'db dyn Db, item: ItemId<'db>) -> ExprScopes {
    let body = body(db, item);
    let mut scopes = ExprScopes::default();
    let root_scope = scopes.scopes.alloc(ScopeData::default());
    if let Some(root) = body.root {
        compute_expr_scopes(body, &mut scopes, root, root_scope);
    }
    scopes
}

fn compute_expr_scopes(body: &Body, scopes: &mut ExprScopes, expr: ExprId, scope: ScopeId) {
    scopes.scope_of.insert(expr, scope);
    match &body.exprs[expr] {
        ExprData::Block { stmts, tail } => {
            let mut scope = scope;
            for stmt in stmts {
                match stmt {
                    Stmt::Let { pat, init, .. } => {
                        // The initializer sees the scope *before* the
                        // pattern's bindings; shadowing is just a fresh
                        // child scope per `let`, entered with every binding
                        // the pattern introduces (one for a bare name, any
                        // number for a destructuring pattern).
                        if let Some(init) = init {
                            compute_expr_scopes(body, scopes, *init, scope);
                        }
                        scope = scopes.scopes.alloc(ScopeData {
                            parent: Some(scope),
                            entries: body.pat_scope_entries(*pat),
                        });
                    }
                    Stmt::Assign { target, value } => {
                        compute_expr_scopes(body, scopes, *target, scope);
                        compute_expr_scopes(body, scopes, *value, scope);
                    }
                    Stmt::Expr(e) => compute_expr_scopes(body, scopes, *e, scope),
                }
            }
            if let Some(tail) = tail {
                compute_expr_scopes(body, scopes, *tail, scope);
            }
        }
        // Transparent: no scope of its own, just the parent's.
        ExprData::ConstBlock { body: b } => {
            compute_expr_scopes(body, scopes, *b, scope);
        }
        ExprData::FnLiteral {
            params, body: b, ..
        } => {
            let scope = scopes.scopes.alloc(ScopeData {
                parent: Some(scope),
                entries: params
                    .iter()
                    .flat_map(|p| body.pat_scope_entries(p.pat))
                    .collect(),
            });
            compute_expr_scopes(body, scopes, *b, scope);
        }
        ExprData::Call { callee, args, .. } => {
            compute_expr_scopes(body, scopes, *callee, scope);
            for &arg in args {
                compute_expr_scopes(body, scopes, arg, scope);
            }
        }
        ExprData::Bin { lhs, rhs, .. } => {
            compute_expr_scopes(body, scopes, *lhs, scope);
            compute_expr_scopes(body, scopes, *rhs, scope);
        }
        ExprData::Neg { operand } => {
            compute_expr_scopes(body, scopes, *operand, scope);
        }
        ExprData::If {
            condition,
            then_branch,
            else_branch,
        } => {
            compute_expr_scopes(body, scopes, *condition, scope);
            compute_expr_scopes(body, scopes, *then_branch, scope);
            if let Some(else_branch) = else_branch {
                compute_expr_scopes(body, scopes, *else_branch, scope);
            }
        }
        ExprData::RecordLit { fields } => {
            for field in fields {
                compute_expr_scopes(body, scopes, field.value, scope);
            }
        }
        // The field name is a projection, not a scoped reference; the
        // receiver and any turbofish const-arg values (refused, but still
        // typed) are ordinary scoped expressions.
        ExprData::Field { receiver, .. } => {
            compute_expr_scopes(body, scopes, *receiver, scope);
            for value in body.exprs[expr].const_arg_values() {
                compute_expr_scopes(body, scopes, value, scope);
            }
        }
        ExprData::ArrayLit { elements } => {
            for &element in elements {
                compute_expr_scopes(body, scopes, element, scope);
            }
        }
        ExprData::ArrayRepeat { element, count } => {
            compute_expr_scopes(body, scopes, *element, scope);
            compute_expr_scopes(body, scopes, *count, scope);
        }
        ExprData::Index { base, index } => {
            compute_expr_scopes(body, scopes, *base, scope);
            compute_expr_scopes(body, scopes, *index, scope);
        }
        ExprData::AddrOf { place, .. } | ExprData::Borrow { place, .. } => {
            compute_expr_scopes(body, scopes, *place, scope);
        }
        ExprData::Deref { receiver } => {
            compute_expr_scopes(body, scopes, *receiver, scope);
        }
        // Transparent, like a `const` block: a pure checker region.
        ExprData::Unsafe { body: b } => {
            compute_expr_scopes(body, scopes, *b, scope);
        }
        // The variant name is resolved against the enum during inference,
        // not lexically; only the base is a scoped reference — plus any
        // turbofish const-arg values, which are ordinary scoped
        // expressions (same as a `GenericApp`'s). A SECOND segment's own
        // arguments are semantically reserved but lexically ordinary:
        // their names resolve here like anyone else's, so the reservation
        // is the only thing standing between them and running.
        ExprData::VariantPath { base, .. } => {
            compute_expr_scopes(body, scopes, *base, scope);
            for value in body.exprs[expr].const_arg_values() {
                compute_expr_scopes(body, scopes, value, scope);
            }
        }
        // The base is a scoped reference like a variant path's; type args
        // are not expressions, const-arg *values* are ordinary scoped
        // expressions.
        ExprData::GenericApp { base, .. } => {
            compute_expr_scopes(body, scopes, *base, scope);
            for value in body.exprs[expr].const_arg_values() {
                compute_expr_scopes(body, scopes, value, scope);
            }
        }
        ExprData::Match { scrutinee, arms } => {
            compute_expr_scopes(body, scopes, *scrutinee, scope);
            for arm in arms {
                // Each arm's body sees its own pattern's bindings — a fresh
                // child scope per arm, like a fn literal's params. A bare
                // binding always binds the whole scrutinee (never
                // reinterpreted as a variant), so its entry is just an
                // ordinary local.
                let arm_scope = scopes.scopes.alloc(ScopeData {
                    parent: Some(scope),
                    entries: body.pat_scope_entries(arm.pat),
                });
                compute_expr_scopes(body, scopes, arm.body, arm_scope);
            }
        }
        // A loop introduces no bindings of its own; its body is a block,
        // which scopes itself.
        ExprData::Loop { body: b } => {
            compute_expr_scopes(body, scopes, *b, scope);
        }
        ExprData::Break { value } | ExprData::Return { value } => {
            if let Some(value) = value {
                compute_expr_scopes(body, scopes, *value, scope);
            }
        }
        // An elided variant names nothing scopes can resolve: its one
        // segment is the VARIANT, resolved type-directed during
        // inference, exactly like a variant path's second segment.
        // An `extern` item declares no names of its own either: its
        // signature is a fn type, and there is no body.
        ExprData::Missing
        | ExprData::Literal(_)
        | ExprData::NameRef(_)
        | ExprData::ExternItem
        | ExprData::ElidedVariant { .. }
        | ExprData::Continue => {}
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Resolution {
    Local(BindingId),
    /// A `const` parameter of the enclosing item's generic binder
    /// (`fn::<const N: usize>` — `N` reads as a value of its declared type
    /// inside the body). Deliberately NOT a [`Resolution::Local`]: const
    /// params have no [`BindingId`] (they are binder facts from the item
    /// tree, not body bindings), so none of the locals machinery — value
    /// slots, `mut`, scopes arena — applies to them; carrying the binder
    /// index instead keeps every consumer honest about that. Locals shadow
    /// const params; const params shadow items and builtins (the binder
    /// sits lexically between the body and the file).
    ConstParam(u32),
    Item(ItemLoc),
    /// A `type` item. Kept apart from [`Resolution::Item`] so every consumer
    /// is forced to decide what a *type* means for it: a value use is an
    /// error, a call is a construction, a type position is a name hit.
    TypeItem(ItemLoc),
    /// A `trait` item. Its own variant for the same reason as
    /// [`Resolution::TypeItem`]: a trait is neither a value nor a type —
    /// the legal positions are bounds, impl heads and the base of a
    /// qualified member call (`Display::fmt(...)`).
    TraitItem(ItemLoc),
    /// The name is defined by more than one item. Resolves to the first
    /// definition so navigation has a target, but no use can be given a
    /// meaning: inference types these as `{error}`, and the extra
    /// definitions carry the diagnostic.
    Ambiguous(ItemLoc),
    Builtin(Builtin),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Builtin {
    Print,
    Panic,
    /// `index_out_of_bounds(len, index)` — panics with the out-of-bounds
    /// message, numbers included (`panic` takes only a `str`). Resolves
    /// only in the prelude.
    IndexOutOfBounds,
    /// `alloc_array::<T>(n)` — one fresh heap allocation of `n`
    /// uninitialized elements. SAFE (allocating cannot UB); returns the
    /// result-shaped [`ALLOC_RESULT_NAME`] enum (`Ok(T.&raw)` /
    /// `Err`) — the interpreter never produces `Err` (it cannot
    /// meaningfully OOM), but the signature is stable for the codegen era.
    /// Refused in const contexts (heap values wait for an interning
    /// design).
    AllocArray,
    /// `dealloc_array::<T>(p, n)` — exact-match free. UNSAFE. `p` must be
    /// the head of a live heap allocation and `n` its alloc-time count;
    /// anything else is detected UB. Refused in const contexts.
    DeallocArray,
    /// `add(p, i)` — pointer to element `i` past `p`, within the same
    /// allocation. UNSAFE: it carries a real precondition — advancing a
    /// pointer that does not address an array element with `i > 0` is
    /// detected UB at the call. Generic in the pointee
    /// (`fn::<T>(T.&raw, usize) -> T.&raw`); [`Builtin::Offset`] is the
    /// signed sibling, mirroring Rust's `add`/`offset` split.
    Add,
    /// `offset(p, i)` — the signed sibling of [`Builtin::Add`]: element
    /// arithmetic in both directions, `i: isize`. UNSAFE like `add`, with
    /// one extra precondition: a result index below the allocation's start
    /// (index < 0) is detected UB at the call (the abstract machine cannot
    /// represent it — the same class as `add`'s non-array-element rule).
    /// Everything else mirrors `add`.
    Offset,
    /// `copy(src, dst, n)` — element-count bulk copy, memmove semantics
    /// (overlap is DEFINED). UNSAFE (writes through a raw pointer).
    /// Copying an uninitialized element propagates the marker silently —
    /// only reading one *as a value* traps.
    Copy,
    /// `dangling::<T>()` — a `T.&raw` that was never valid (one
    /// reserved never-live allocation per machine). SAFE; any deref is
    /// detected UB.
    Dangling,
    /// `size_of::<T>()` — the bytes of a value of the `ordered`
    /// type `T` on the build target (T25). It measures only where called,
    /// and the call is a constant.
    SizeOf,
    /// `align_of::<T>()` — the alignment of the `ordered` type `T`.
    AlignOf,
    /// `offset_of::<T, "field">()` — where `field` starts in the
    /// `ordered` struct `T`, the name a string literal.
    OffsetOf,
    /// `read_line()` — `print`'s input twin, a layer-1 platform hook
    /// (P01, P04). SAFE, monomorphic, nullary: returns the compiler-provided
    /// [`READ_LINE_RESULT_NAME`] enum (`Line(str)` / `End`), exactly the
    /// way `alloc_array` returns [`ALLOC_RESULT_NAME`]. Refused in const
    /// contexts like `print` (const evaluation cannot have side effects).
    ReadLine,
    /// `s.next_char(i)` — index-threading codepoint access on `str`. The
    /// one builtin reached as a MEMBER rather than a name: a free
    /// `next_char(s, i)` would burn a top-level name for an operation that
    /// only ever applies to one type, and the dot is where the reader
    /// already looks for "what can this value do".
    ///
    /// SAFE and PURE: decoding a `str` observes nothing outside its own
    /// arguments, so a `const` context takes it, like the pointer builtins
    /// and unlike `print`/`read_line`, which have effects to refuse.
    ///
    /// Not in [`Builtin::by_name`] on purpose: the name is reachable only
    /// through the dot on a `str` receiver, so nothing is taken out of the
    /// value namespace and a user's own `next_char` is an ordinary,
    /// unshadowed item. Inference re-opens it as a member candidate only
    /// after user trait impls have had their turn, so a `next_char` written
    /// in an `impl ... for str` still wins — the `print` shadowing rule,
    /// applied to a member.
    NextChar,
    /// `str_from_utf8(p, len)` — the CHECKED bless: `len` bytes at `p`
    /// validated as UTF-8, answering the compiler-provided
    /// [`UTF8_RESULT_NAME`] enum (`Ok(str)` / `Err`).
    ///
    /// UNSAFE, and the marker is about the POINTER, not the text: that `p`
    /// addresses `len` readable bytes is the caller's claim and nothing
    /// checks it. "Checked" names the other half — whether those bytes
    /// spell a string is answered, not assumed.
    ///
    /// PURE, and therefore const-legal: reading bytes and deciding whether
    /// they are UTF-8 observes nothing outside its own arguments.
    StrFromUtf8,
    /// `str_from_utf8_unchecked(p, len)` — the CLAIMED bless: `len` bytes
    /// at `p`, taken as a `str` with no validation.
    ///
    /// UNSAFE twice over — the pointer claim of [`Builtin::StrFromUtf8`],
    /// plus the text claim it drops. Handing it bytes that are not UTF-8
    /// is undefined behavior, and the interpreter DETECTS it: a `str` whose
    /// contents are not a string would be a value the type system's own
    /// invariant says cannot exist, so producing one silently is exactly
    /// the class of bug this machine exists to catch.
    StrFromUtf8Unchecked,
    /// `s.len()` — the BYTE length of a `str`. A member, like
    /// [`Builtin::NextChar`], and for the same reason: it is a question
    /// about a value, so the dot is where a reader already looks for it.
    ///
    /// SAFE and PURE, so const-legal. Bytes and not characters, because
    /// bytes are what every other `str` operation counts — `next_char`
    /// threads a byte index, both blesses take a byte length, and a
    /// character count that agreed with none of them would be a trap
    /// wearing the shorter name.
    StrLen,
    /// `str_bytes(s, dst)` — the bless read backwards: `s.len()` bytes of
    /// `s`, written to `dst`.
    ///
    /// UNSAFE, and the marker is about the DESTINATION, exactly as
    /// [`Builtin::StrFromUtf8`]'s is about the source: that `dst` addresses
    /// `s.len()` WRITABLE bytes is the caller's claim and nothing checks
    /// it.
    ///
    /// PURE in the sense const contexts care about (it writes only through
    /// a pointer whose target already exists), so it is const-legal on
    /// `copy`'s reasoning rather than `next_char`'s.
    StrBytes,
    /// `x.into::<T>()`: the integer or `char` `x` as a `T` that holds every
    /// value of its type ([`crate::Scalar::converts_losslessly_to`]); any
    /// other target is a check error pointing at [`Builtin::TryInto`].
    /// SAFE and PURE, so const-legal.
    Into,
    /// `x.try_into::<T>()`: `x` as a `T`, or why `T` cannot hold it, as
    /// [`conversion_result`]. Every pair of integer types and `char`
    /// converts this way. SAFE and PURE.
    TryInto,
    /// `p.expose()`: `p`'s address, as a `usize`. Exposes `p`'s allocation,
    /// so [`Builtin::FromAddr`] may turn the address back into a pointer.
    /// A member of every `T.&raw`. SAFE: reading an address breaks nothing.
    /// Refused in const contexts ([`ConstLegality::Address`]).
    Expose,
    /// `from_addr::<T>(a)`: the pointer at `a`. UNSAFE: valid only into a
    /// still-exposed allocation, with no more permission than a pointer
    /// exposed there had.
    FromAddr,
    /// `q.with_addr(p)`: `p`'s address with `q`'s provenance. UNSAFE: `p`
    /// must point into `q`'s allocation.
    WithAddr,
    /// `p.cast::<U>()`: `p` as a pointer to a `U`, with `p`'s address,
    /// provenance and reach. SAFE: making a pointer breaks nothing. A
    /// pointer to an array cast to its element type points at element 0
    /// and still reaches the whole array, which is how a walk with `add`
    /// starts.
    Cast,
}

/// The prelude's `Result::<T, E>` enum.
pub const RESULT_NAME: &str = "Result";

/// The prelude's empty struct `x.try_into()` answers in `Err`.
pub const OUT_OF_RANGE_NAME: &str = "OutOfRange";

/// What const evaluation does with a call of a builtin, and when it
/// refuses, WHY ([`Builtin::const_legality`]).
///
/// The reason is part of the property rather than something a caller
/// re-derives from the variant: the two refusals mean different things and
/// have different futures — a host effect is refused forever (const
/// evaluation cannot have one), while the heap fence is a fence, which the
/// interning design (C06) is expected to lift. A caller that had to guess
/// would have to carry its own list of which builtins are heap-shaped,
/// which is exactly the second table this property exists to abolish.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConstLegality {
    /// No side effect and no host dependence: callable during const
    /// evaluation.
    Legal,
    /// Refused: an effect the compiler cannot perform on the program's
    /// behalf — `print` and `read_line` reach the host.
    HostEffect,
    /// Refused by the eager const fence (C04): const-built heap values
    /// wait for the interning design (C06), and refusing at the call keeps
    /// the later relaxation a grant, not a retraction.
    HeapFence,
    /// Refused: an address exists only once the program runs, so a const
    /// context can neither read one (`expose`) nor follow one
    /// (`from_addr`).
    Address,
}

impl Builtin {
    pub fn by_name(name: &str) -> Option<Builtin> {
        match name {
            "print" => Some(Builtin::Print),
            "panic" => Some(Builtin::Panic),
            "index_out_of_bounds" => Some(Builtin::IndexOutOfBounds),
            "alloc_array" => Some(Builtin::AllocArray),
            "dealloc_array" => Some(Builtin::DeallocArray),
            "add" => Some(Builtin::Add),
            "offset" => Some(Builtin::Offset),
            "copy" => Some(Builtin::Copy),
            "dangling" => Some(Builtin::Dangling),
            "size_of" => Some(Builtin::SizeOf),
            "align_of" => Some(Builtin::AlignOf),
            "offset_of" => Some(Builtin::OffsetOf),
            "read_line" => Some(Builtin::ReadLine),
            "str_from_utf8" => Some(Builtin::StrFromUtf8),
            "str_from_utf8_unchecked" => Some(Builtin::StrFromUtf8Unchecked),
            "str_bytes" => Some(Builtin::StrBytes),
            "from_addr" => Some(Builtin::FromAddr),
            // `len` is deliberately absent for `next_char`'s reason: it is
            // a MEMBER of `str`, so the name stays out of the value
            // namespace entirely.
            // `next_char` is deliberately absent: it is a MEMBER of `str`,
            // not a top-level name (see `Builtin::NextChar`).
            _ => None,
        }
    }

    /// Every builtin MEMBER a receiver of type `recv` carries — the
    /// member-side twin of [`Builtin::by_name`], and the single source of
    /// truth both resolution ([`Builtin::member_by_name`]) and the editor's
    /// dot-completions read, so neither can list a member the other
    /// doesn't.
    pub fn members_of(recv: &crate::Ty) -> &'static [Builtin] {
        match recv {
            crate::Ty::Str => &[Builtin::NextChar, Builtin::StrLen],
            crate::Ty::Int(_) | crate::Ty::Char => &[Builtin::Into, Builtin::TryInto],
            crate::Ty::RawPtr { .. } => &[Builtin::Expose, Builtin::WithAddr, Builtin::Cast],
            _ => &[],
        }
    }

    /// Why const evaluation refuses a call of this builtin, as the message
    /// both the checker and the machine show; `None` when it is legal.
    pub fn const_refusal(self) -> Option<String> {
        let name = self.name();
        match self.const_legality() {
            ConstLegality::Legal => None,
            ConstLegality::HostEffect => Some(crate::diag::side_effect_call_in_const(name)),
            ConstLegality::HeapFence => Some(crate::diag::heap_call_in_const(name)),
            ConstLegality::Address => Some(crate::diag::address_call_in_const(name)),
        }
    }

    /// The builtin member `name` names on a receiver of type `recv`, if
    /// any.
    pub fn member_by_name(recv: &crate::Ty, name: &str) -> Option<Builtin> {
        Builtin::members_of(recv)
            .iter()
            .copied()
            .find(|builtin| builtin.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Builtin::Print => "print",
            Builtin::Panic => "panic",
            Builtin::IndexOutOfBounds => "index_out_of_bounds",
            Builtin::AllocArray => "alloc_array",
            Builtin::DeallocArray => "dealloc_array",
            Builtin::Add => "add",
            Builtin::Offset => "offset",
            Builtin::Copy => "copy",
            Builtin::Dangling => "dangling",
            Builtin::SizeOf => "size_of",
            Builtin::AlignOf => "align_of",
            Builtin::OffsetOf => "offset_of",
            Builtin::ReadLine => "read_line",
            Builtin::NextChar => "next_char",
            Builtin::StrFromUtf8 => "str_from_utf8",
            Builtin::StrFromUtf8Unchecked => "str_from_utf8_unchecked",
            Builtin::StrLen => "len",
            Builtin::StrBytes => "str_bytes",
            Builtin::Into => "into",
            Builtin::TryInto => "try_into",
            Builtin::Expose => "expose",
            Builtin::FromAddr => "from_addr",
            Builtin::WithAddr => "with_addr",
            Builtin::Cast => "cast",
        }
    }

    /// Whether calling this builtin requires an enclosing
    /// `unsafe { ... }` block — exactly the operations that carry a
    /// precondition whose violation is UB even without a visible deref;
    /// each arm below says which precondition and why.
    ///
    /// Exhaustive on purpose, like [`Builtin::const_legality`]: safety is
    /// a decision about a new builtin, not a default it inherits by being
    /// left off a list.
    pub fn requires_unsafe(self) -> bool {
        match self {
            // Freeing invalidates every pointer into the allocation,
            // `copy` writes through a raw pointer, and `add`/`offset` on a
            // pointer that does not address an array element is detected
            // UB at the call.
            Builtin::DeallocArray | Builtin::Copy | Builtin::Add | Builtin::Offset => true,
            // Both blesses read a RANGE through a raw pointer on the
            // caller's word that it is readable, and the unchecked one
            // additionally claims the bytes spell a string.
            Builtin::StrFromUtf8 | Builtin::StrFromUtf8Unchecked => true,
            // Writes a RANGE through a raw pointer on the caller's word
            // that it is writable — `copy`'s destination half, with the
            // length coming from the text instead of an argument.
            Builtin::StrBytes => true,
            // A pointer from an address is valid only into an exposed
            // allocation, and `with_addr` claims its argument lies in the
            // receiver's allocation.
            Builtin::FromAddr | Builtin::WithAddr => true,
            // Nothing to vouch for. The effects (`print`, `panic`,
            // `read_line`) have no precondition, allocating cannot UB, a
            // `dangling` pointer is hazardous only at a deref — which
            // carries its own marker — and the two `str` MEMBERS read what
            // the receiver already holds.
            Builtin::Print
            | Builtin::Panic
            | Builtin::IndexOutOfBounds
            | Builtin::AllocArray
            | Builtin::ReadLine
            | Builtin::Dangling
            | Builtin::SizeOf
            | Builtin::AlignOf
            | Builtin::OffsetOf
            | Builtin::NextChar
            | Builtin::StrLen
            | Builtin::Into
            | Builtin::TryInto
            | Builtin::Expose
            | Builtin::Cast => false,
        }
    }

    /// Whether this builtin may be CALLED during const evaluation, and
    /// when not, WHY — no side effect and no host dependence means what a
    /// const context computes is what every run would have computed.
    ///
    /// The reason travels with the verdict because the two refusals are
    /// different judgements with different futures (see
    /// [`ConstLegality`]), and because a caller that renders them must not
    /// have to re-derive which builtin is which.
    ///
    /// Orthogonal to [`Builtin::requires_unsafe`] — unsafe operations are
    /// legal in const evaluation (every would-be UB there is a
    /// deterministic detected trap), so `copy` and the blesses are
    /// const-legal despite their markers.
    ///
    /// The one home for the question: both ways a builtin is reached — by
    /// NAME and through the DOT as a member — ask it here, and the
    /// exhaustive match means a new variant cannot reach either checker
    /// without an answer.
    pub fn const_legality(self) -> ConstLegality {
        match self {
            // Pure: `panic` is the one side effect a const context allows,
            // pointer arithmetic and `dangling` only compute addresses,
            // and the `str` operations read and decode bytes — none of
            // them observes anything outside its own arguments.
            Builtin::Panic
            | Builtin::IndexOutOfBounds
            | Builtin::Add
            | Builtin::Offset
            | Builtin::Dangling
            | Builtin::SizeOf
            | Builtin::AlignOf
            | Builtin::OffsetOf
            | Builtin::NextChar
            | Builtin::StrLen
            | Builtin::StrFromUtf8
            | Builtin::StrFromUtf8Unchecked
            | Builtin::Into
            | Builtin::TryInto
            | Builtin::WithAddr
            | Builtin::Cast => ConstLegality::Legal,
            // They WRITE, but only through a pointer whose target already
            // exists in const memory: nothing outside the evaluation can
            // see it, and the escape rule in `eval` guards the results.
            Builtin::Copy | Builtin::StrBytes => ConstLegality::Legal,
            Builtin::Print | Builtin::ReadLine => ConstLegality::HostEffect,
            Builtin::AllocArray | Builtin::DeallocArray => ConstLegality::HeapFence,
            Builtin::Expose | Builtin::FromAddr => ConstLegality::Address,
        }
    }
}

/// The [`ItemLoc`] of the compiler-provided declaration `name`, in the
/// prelude file. Enums, generic builtin functions and the items of
/// [`base_db::PRELUDE_SOURCE`] share this namespace; none shares a name
/// with another.
pub fn prelude_loc(db: &dyn Db, name: &str) -> ItemLoc {
    ItemLoc::top_level(base_db::prelude_file(db), std::sync::Arc::from(name), 0)
}

/// The prelude function `a[i]` calls: `index` for a read or a `.&`
/// borrow, `index_mut` when the element is written or borrowed `.&mut`.
pub fn prelude_index_loc(db: &dyn Db, mutable: bool) -> ItemLoc {
    prelude_loc(db, if mutable { "index_mut" } else { "index" })
}

/// Prelude items no file sees: lowering calls them by location
/// ([`prelude_check_index_loc`]), and their names stay the user's.
const PRELUDE_LOWERING_ONLY: &[&str] = &["check_index"];

/// The prelude's `check_index`: the bounds check `a[i].&raw` makes without
/// borrowing the array.
pub fn prelude_check_index_loc(db: &dyn Db) -> ItemLoc {
    prelude_loc(db, "check_index")
}

/// Whether `a[i]` in `file` is a call of [`prelude_index_loc`]: everywhere
/// but in the prelude itself, where `[i]` is the element step `index` and
/// `index_mut` are written with.
pub fn index_is_a_call(db: &dyn Db, file: SourceFile) -> bool {
    file != base_db::prelude_file(db)
}

/// The result-shaped return of `alloc_array` (and the library convention
/// for fallible allocators built over it): a compiler-provided generic enum
/// `AllocResult::<T> = enum { Ok(T.&raw), Err }`.
pub const ALLOC_RESULT_NAME: &str = "AllocResult";

/// The result-shaped return of `read_line` (P04): a compiler-provided
/// NON-generic enum `ReadLineResult = enum { Line(str), End }` — a line is
/// always `str`, so there is no `T` to carry. `Line` holds the line with
/// its terminator stripped; a blank line is `::Line("")`, never `::End`.
/// The idiom it exists for:
///
/// ```text
/// loop {
///     match read_line() {
///         ::Line(s) => { print(s); },
///         ::End => break,
///     }
/// }
/// ```
pub const READ_LINE_RESULT_NAME: &str = "ReadLineResult";

/// What `str.next_char(i)` answers (T16): a compiler-provided non-generic
/// enum `NextChar = enum { Char(char, usize), End }`, one more row of
/// [`synthetic_decls`].
///
/// The payload is TWO POSITIONAL fields, not a record: `char` is the scalar
/// value starting at `i`, `usize` is the byte index of the NEXT boundary —
/// the index to thread into the following call. Positional because that is
/// what pattern binding is (flat, positional, one binder per payload), so
/// the working idiom reads with no field access and no intermediate value:
///
/// ```text
/// loop {
///     match line.next_char(i) {
///         ::Char(c, next) => { /* use c */ i = next; },
///         ::End => break,
///     }
/// }
/// ```
///
/// `End` means `i` is at or past the end of the string — genuinely no
/// character here, the same "the input is over" reading `ReadLineResult`'s
/// `End` has. An `i` in the MIDDLE of a codepoint is not this case: it is a
/// program that lost track of its own index, and it traps.
pub const NEXT_CHAR_NAME: &str = "NextChar";

/// What `str_from_utf8(p, len)` answers (T17): a compiler-provided
/// non-generic enum `Utf8Result = enum { Ok(str), Err }`, one more row of
/// [`synthetic_decls`].
///
/// `Err` carries no payload, deliberately matching `AllocResult::Err`: which
/// byte broke the encoding is real information and a real *addition*, but a
/// payload cannot be taken away once every match arm has learned to bind it.
pub const UTF8_RESULT_NAME: &str = "Utf8Result";

/// A declaration the compiler provides without source: the result enum some
/// builtin returns. It lives in the prelude file ([`prelude_loc`]), so every
/// file names the same declaration. Its identity is an ordinary [`ItemLoc`],
/// which keeps every downstream consumer (patterns, match lowering,
/// construction, the runtime tag) on the ordinary nominal-enum machinery.
pub struct SyntheticDecl {
    /// Its file-scope name. A file's own declaration of the name shadows
    /// it, the `print` precedent, and is never reported as a duplicate.
    pub name: &'static str,
    /// Its type parameters ([`ALLOC_RESULT_NAME`] has one,
    /// [`READ_LINE_RESULT_NAME`] none).
    pub generics: Vec<GenericParamData>,
    /// Its variants, IN SOURCE ORDER, each with its POSITIONAL payload — a
    /// variant's INDEX is its identity at the type, value and runtime-tag
    /// level, so nothing here is sorted and no reader may re-derive the
    /// order. The declaration is stated here and nowhere else, so nothing
    /// downstream needs a special case.
    pub variants: Vec<(String, Vec<TypeRef>)>,
}

impl SyntheticDecl {
    /// The INDEX and payload shape of this declaration's variant `name` —
    /// the one place a variant's runtime tag comes from.
    ///
    /// The interpreter's `builtin_variant` needs both to build a tagged
    /// value (this row's order IS the tag `SwitchVariant` dispatches on),
    /// and reading them off the row is what keeps a reordered table from
    /// silently misrouting values: the row moves, the tag moves with it.
    pub fn variant(&self, name: &str) -> Option<(u32, &[TypeRef])> {
        self.variants
            .iter()
            .position(|(variant, _)| variant == name)
            .map(|index| (index as u32, self.variants[index].1.as_slice()))
    }
}

/// Every compiler-provided declaration, stated once. The FIVE sites that
/// must know about them — [`type_scope`], [`file_scope`],
/// [`crate::item_data`], [`crate::type_decl`] and the interpreter's
/// `builtin_variant` (the first cross-crate reader of a row's variant
/// order) — each handle "a synthetic declaration", so another one is a row
/// here rather than another special case in each of them.
///
/// THE PRELUDE MUST CANNOT WRITE YET. These are ordinary Must
/// declarations in every respect except where they come from — nothing here
/// is a compiler concept, it is source the language has no place to put.
/// When modules and cross-file resolution land, the prelude becomes a Must
/// file and this table DELETES ITSELF; every concept invented here has to be
/// unwound then, so the table stays deliberately concept-poor (a name, a
/// binder, variants — the item tree's own types, no mirror of them).
///
/// SHADOWABLE, and KIND-BLIND about it: a file that declares the name as a
/// TYPE sees its own everywhere (the `print` precedent). A file that
/// declares it as a VALUE (`static NextChar = 'x';`) takes the name just as
/// completely — both registrations ask only whether the name is declared, so
/// the builtin type is simply not there and an annotation naming it is an
/// ordinary "`NextChar` is not a type". Pinned by
/// `a_value_item_taking_a_builtin_enum_name_takes_the_type_with_it`.
pub fn synthetic_decls() -> &'static [SyntheticDecl] {
    static DECLS: std::sync::LazyLock<Vec<SyntheticDecl>> = std::sync::LazyLock::new(|| {
        vec![
            // `AllocResult::<T> = enum { Ok(T.&raw), Err }` — the one
            // generic row. `AllocResult::<T>` only ever holds a POINTER to a
            // `T` (`Ok(T.&raw)`), never a `T`, so a linear `T` costs
            // it nothing — and a data-side parameter asks for no
            // capability anyway (T22).
            SyntheticDecl {
                name: ALLOC_RESULT_NAME,
                generics: vec![type_param("T")],
                variants: vec![
                    ("Ok".to_owned(), vec![raw_ptr("T")]),
                    ("Err".to_owned(), Vec::new()),
                ],
            },
            // `ReadLineResult = enum { Line(str), End }` — non-generic: a
            // line is always `str`, so there is no `T` to carry.
            SyntheticDecl {
                name: READ_LINE_RESULT_NAME,
                generics: Vec::new(),
                variants: vec![
                    ("Line".to_owned(), vec![path("str")]),
                    ("End".to_owned(), Vec::new()),
                ],
            },
            // `NextChar = enum { Char(char, usize), End }` — the second
            // payload is the byte index of the next boundary: the value
            // threaded into the following call.
            SyntheticDecl {
                name: NEXT_CHAR_NAME,
                generics: Vec::new(),
                variants: vec![
                    ("Char".to_owned(), vec![path("char"), path("usize")]),
                    ("End".to_owned(), Vec::new()),
                ],
            },
            // `Utf8Result = enum { Ok(str), Err }` — `Ok` carries the
            // blessed view; `Err` carries nothing, matching
            // `AllocResult::Err`.
            SyntheticDecl {
                name: UTF8_RESULT_NAME,
                generics: Vec::new(),
                variants: vec![
                    ("Ok".to_owned(), vec![path("str")]),
                    ("Err".to_owned(), Vec::new()),
                ],
            },
        ]
    });
    &DECLS
}

/// `T` — a named type, the payload spelling every row but `AllocResult`'s
/// `Ok` uses.
fn path(name: &str) -> TypeRef {
    TypeRef::Path(name.to_owned())
}

/// `T.&raw` — a raw pointer to a named type.
fn raw_ptr(name: &str) -> TypeRef {
    TypeRef::RawPtr {
        inner: Box::new(path(name)),
    }
}

/// A rigid, unbounded TYPE parameter — the only binder shape any row needs
/// so far; a bounded parameter (or a const or region one) would be its own
/// helper beside this, spelled where the reader is already looking.
fn type_param(name: &str) -> GenericParamData {
    GenericParamData {
        name: name.to_owned(),
        kind: GenericParamKind::Type,
        bounds: Vec::new(),
        outlives: Vec::new(),
        forget: false,
        fn_bound: None,
    }
}

/// The compiler-provided declaration named `name`, if there is one.
pub fn synthetic_decl_named(name: &str) -> Option<&'static SyntheticDecl> {
    synthetic_decls().iter().find(|decl| decl.name == name)
}

/// The [`ItemLoc`] of the synthetic declaration `name`, in the prelude file.
///
/// `name` must BE a row's: a reserved-disambiguator location for a name no
/// table row declares is a stale id nothing will ever answer for — a typo,
/// not a case to handle.
pub fn synthetic_decl_loc(db: &dyn Db, name: &str) -> ItemLoc {
    debug_assert!(
        synthetic_decl_named(name).is_some(),
        "`{name}` is not a compiler-provided declaration (see `synthetic_decls`)"
    );
    prelude_loc(db, name)
}

/// The [`ItemLoc`] of the compiler-provided [`ALLOC_RESULT_NAME`] enum.
pub fn alloc_result_loc(db: &dyn Db) -> ItemLoc {
    synthetic_decl_loc(db, ALLOC_RESULT_NAME)
}

/// The [`ItemLoc`] of the compiler-provided [`READ_LINE_RESULT_NAME`] enum.
pub fn read_line_result_loc(db: &dyn Db) -> ItemLoc {
    synthetic_decl_loc(db, READ_LINE_RESULT_NAME)
}

/// The [`ItemLoc`] of the prelude's [`RESULT_NAME`] enum.
pub fn result_loc(db: &dyn Db) -> ItemLoc {
    prelude_loc(db, RESULT_NAME)
}

/// The prelude's [`OUT_OF_RANGE_NAME`] struct.
pub fn out_of_range(db: &dyn Db) -> NamedTy {
    NamedTy {
        decl: prelude_loc(db, OUT_OF_RANGE_NAME),
        args: Vec::new(),
    }
}

/// What `x.try_into::<to>()` answers: `Result::<to, OutOfRange>`.
pub fn conversion_result(db: &dyn Db, to: Ty) -> NamedTy {
    NamedTy {
        decl: result_loc(db),
        args: vec![
            GenericArg::Ty(to),
            GenericArg::Ty(Ty::Named(out_of_range(db))),
        ],
    }
}

/// The [`ItemLoc`] of the compiler-provided [`NEXT_CHAR_NAME`] enum.
pub fn next_char_loc(db: &dyn Db) -> ItemLoc {
    synthetic_decl_loc(db, NEXT_CHAR_NAME)
}

/// The [`ItemLoc`] of the compiler-provided [`UTF8_RESULT_NAME`] enum.
pub fn utf8_result_loc(db: &dyn Db) -> ItemLoc {
    synthetic_decl_loc(db, UTF8_RESULT_NAME)
}

/// Top-level names of a file, its own items and then its imports,
/// *including* what's wrong with them: the scope is what sees a name come
/// from more than one place, so it records the clash. Diagnostics travel
/// with the analysis that discovers them; the aggregator only attaches
/// ranges. Range-free, so body edits backdate it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileScope {
    entries: FxHashMap<String, ScopeEntry>,
    /// Every name the file has from more than one place.
    pub clashes: Vec<NameClash>,
}

/// A name the file declares or imports more than once: every place it
/// comes from, items in source order and then imports. None wins, so each
/// carries the error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameClash {
    pub name: String,
    pub origins: Vec<NameOrigin>,
}

/// A place a file's name comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameOrigin {
    Item(ItemLoc),
    /// The import at this index in [`crate::library::Imports::names`].
    Import(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ScopeEntry {
    loc: ItemLoc,
    kind: ItemKind,
    ambiguous: bool,
    /// The import that brought the name in, if one did.
    import: Option<usize>,
}

impl ScopeEntry {
    /// The same name from one more place: the entry is ambiguous. It still
    /// carries one place, so the resolution has a location, and a type's
    /// when one of the places is a type, so [`type_scope`] sees the name as
    /// an ambiguous type.
    fn merge(&mut self, other: ScopeEntry) {
        if !matches!(self.kind, ItemKind::Type) && matches!(other.kind, ItemKind::Type) {
            *self = other;
        }
        self.ambiguous = true;
    }
}

impl FileScope {
    pub fn resolve(&self, name: &str) -> Option<Resolution> {
        let entry = self.entries.get(name)?;
        Some(if entry.ambiguous {
            Resolution::Ambiguous(entry.loc.clone())
        } else {
            match entry.kind {
                ItemKind::Value(_) | ItemKind::Member => Resolution::Item(entry.loc.clone()),
                ItemKind::Type => Resolution::TypeItem(entry.loc.clone()),
                ItemKind::Trait => Resolution::TraitItem(entry.loc.clone()),
            }
        })
    }

    /// Every unambiguous name this file declares, each with its resolution —
    /// completions' candidate source (used instead of [`Self::resolve`] when
    /// the caller wants *all* names, not one). An ambiguous name is skipped:
    /// no single resolution names a symbol worth offering, and its
    /// definitions already carry the diagnostic.
    pub fn iter(&self) -> impl Iterator<Item = (&str, Resolution)> {
        self.entries.iter().filter_map(|(name, entry)| {
            if entry.ambiguous {
                return None;
            }
            let resolution = match entry.kind {
                ItemKind::Value(_) | ItemKind::Member => Resolution::Item(entry.loc.clone()),
                ItemKind::Type => Resolution::TypeItem(entry.loc.clone()),
                ItemKind::Trait => Resolution::TraitItem(entry.loc.clone()),
            };
            Some((name.as_str(), resolution))
        })
    }
}

/// The type-item names of a file — the slice of [`FileScope`] that type
/// *annotation* lowering depends on. Its own query so that adding or
/// removing a **value** item leaves this value unchanged and inference of
/// annotated items backdates behind it (the item-insertion firewall test
/// pins this); depending on the full [`file_scope`] from `lower_type_ref`
/// would re-run every annotated item's inference on any item insertion.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TypeScope {
    entries: FxHashMap<String, TypeScopeEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TypeScopeEntry {
    loc: ItemLoc,
    /// Whether the name is declared more than once file-wide (by items of
    /// *any* kind): an ambiguous name names no type, and a value item
    /// stealing a type's name must flip this value (so dependents re-run).
    ambiguous: bool,
}

impl TypeScope {
    pub fn resolve(&self, name: &str) -> Option<Resolution> {
        let entry = self.entries.get(name)?;
        Some(if entry.ambiguous {
            Resolution::Ambiguous(entry.loc.clone())
        } else {
            Resolution::TypeItem(entry.loc.clone())
        })
    }

    /// Every unambiguous type name this file declares — completions' type-
    /// position candidate source. Same ambiguity handling as
    /// [`FileScope::iter`].
    pub fn iter(&self) -> impl Iterator<Item = (&str, &ItemLoc)> {
        self.entries
            .iter()
            .filter_map(|(name, entry)| (!entry.ambiguous).then_some((name.as_str(), &entry.loc)))
    }
}

/// The slice of [`file_scope`] that names types, the compiler-provided
/// ones included. A name the file has from more than one place is in it,
/// ambiguous, when one of those places is a type.
#[salsa::tracked(returns(ref))]
pub fn type_scope(db: &dyn Db, file: SourceFile) -> TypeScope {
    let entries = (file_scope(db, file).entries.iter())
        .filter(|(_, entry)| matches!(entry.kind, ItemKind::Type))
        .map(|(name, entry)| {
            let entry = TypeScopeEntry {
                loc: entry.loc.clone(),
                ambiguous: entry.ambiguous,
            };
            (name.clone(), entry)
        })
        .collect();
    TypeScope { entries }
}

/// Every top-level item of `library` with its location and item-tree entry,
/// in [`crate::library::library_item_ids`] order.
pub(crate) fn library_items<'db>(
    db: &'db dyn Db,
    library: LibraryId<'db>,
) -> Vec<(ItemLoc, &'db crate::item_tree::ItemData)> {
    library
        .files(db)
        .into_iter()
        .flat_map(|file| {
            let ids = crate::file_item_ids(db, file).iter();
            ids.zip(item_tree(db, file).items.iter())
                .map(|(&id, data)| (crate::item_loc(db, id), data))
        })
        .collect()
}

/// Items are visible everywhere in their file, including their own bodies
/// — mutual recursion needs no special casing — and so are the items the
/// file imports.
#[salsa::tracked(returns(ref))]
pub fn file_scope(db: &dyn Db, file: SourceFile) -> FileScope {
    let tree = item_tree(db, file);
    let mut scope = FileScope::default();
    // Disambiguators count occurrences the same way `file_item_ids` does,
    // so an `ItemLoc` here and the interned `ItemId` agree on identity.
    let mut seen: FxHashMap<&str, u32> = FxHashMap::default();
    let mut sources: Vec<(&str, NameOrigin, ScopeEntry)> = Vec::new();
    for data in tree.items.iter() {
        let disambiguator = {
            let counter = seen.entry(data.name.as_str()).or_insert(0);
            let current = *counter;
            *counter += 1;
            current
        };
        if data.name.is_empty() {
            continue;
        }
        let loc = ItemLoc::top_level(
            file,
            std::sync::Arc::from(data.name.as_str()),
            disambiguator,
        );
        let entry = ScopeEntry {
            loc: loc.clone(),
            kind: data.kind,
            ambiguous: false,
            import: None,
        };
        sources.push((&data.name, NameOrigin::Item(loc), entry));
    }
    for (index, import) in file_imports(db, file).names.iter().enumerate() {
        let (loc, kind) = match &import.target {
            ImportTarget::Item { loc, kind } => (loc.clone(), *kind),
            ImportTarget::Ambiguous { items, .. } => {
                let entry = |(loc, kind): &(ItemLoc, ItemKind)| ScopeEntry {
                    loc: loc.clone(),
                    kind: *kind,
                    ambiguous: false,
                    import: Some(index),
                };
                // The module declares the name more than once: the import
                // names nothing, and the name is ambiguous here too.
                let mut merged = entry(&items[0]);
                for item in &items[1..] {
                    merged.merge(entry(item));
                }
                sources.push((&import.name, NameOrigin::Import(index), merged));
                continue;
            }
            ImportTarget::NoItem { .. } | ImportTarget::NoPath => continue,
        };
        let entry = ScopeEntry {
            loc,
            kind,
            ambiguous: false,
            import: Some(index),
        };
        sources.push((&import.name, NameOrigin::Import(index), entry));
    }
    let mut count: FxHashMap<&str, u32> = FxHashMap::default();
    for (name, _, _) in &sources {
        *count.entry(name).or_insert(0) += 1;
    }
    // A name from more than one place is ambiguous (see `ScopeEntry::merge`).
    let mut clash_of: FxHashMap<&str, usize> = FxHashMap::default();
    for (name, origin, entry) in sources {
        if count[name] > 1 {
            let clash = *clash_of.entry(name).or_insert_with(|| {
                scope.clashes.push(NameClash {
                    name: name.to_owned(),
                    origins: Vec::new(),
                });
                scope.clashes.len() - 1
            });
            scope.clashes[clash].origins.push(origin);
        }
        match scope.entries.entry(name.to_owned()) {
            std::collections::hash_map::Entry::Occupied(mut existing) => {
                existing.get_mut().merge(entry);
            }
            std::collections::hash_map::Entry::Vacant(vacant) => {
                vacant.insert(entry);
            }
        }
    }
    // The compiler-provided declarations, visible everywhere like the
    // builtin value names: a name the file has itself shadows one (the
    // `print` precedent), and none is ever a duplicate.
    for decl in synthetic_decls() {
        if scope.entries.contains_key(decl.name) {
            continue;
        }
        scope.entries.insert(
            decl.name.to_owned(),
            ScopeEntry {
                loc: synthetic_decl_loc(db, decl.name),
                kind: ItemKind::Type,
                ambiguous: false,
                import: None,
            },
        );
    }
    // The prelude's own items, visible everywhere on the same terms,
    // except those only lowering calls.
    let prelude = base_db::prelude_file(db);
    if file != prelude {
        for (name, entry) in &file_scope(db, prelude).entries {
            if !scope.entries.contains_key(name) && !PRELUDE_LOWERING_ONLY.contains(&name.as_str())
            {
                scope.entries.insert(name.clone(), entry.clone());
            }
        }
    }
    scope
}

/// Resolution of every `NameRef` expression in `item`'s body. A `NameRef`
/// absent from the map is unresolved.
#[salsa::tracked(returns(ref))]
pub fn resolutions<'db>(db: &'db dyn Db, item: ItemId<'db>) -> ArenaMap<ExprId, Resolution> {
    let body = body(db, item);
    let scopes = expr_scopes(db, item);
    let file_scope = file_scope(db, item.file(db));
    let in_prelude = item.file(db) == base_db::prelude_file(db);
    // The item's own generic binder: const params are value names for the
    // whole body (the body IS the binder's literal for a generic item), a
    // scope layer between the locals and the file. A name duplicated
    // within ONE binder is diagnosed at its second occurrence (see
    // `file_diagnostics`'s duplicate-generic-parameter pass), so this
    // fallback lookup only ever has to pick one, total-lowering-style;
    // last declaration wins the same way local shadowing does.
    let generics = &crate::item_data(db, item)
        .as_ref()
        .map(|data| data.generics.clone())
        .unwrap_or_default();
    let const_param = |name: &str| {
        generics
            .iter()
            .enumerate()
            .rev()
            .find(|(_, param)| {
                matches!(param.kind, crate::item_tree::GenericParamKind::Const(_))
                    && param.name == name
                    && !param.name.is_empty()
            })
            .map(|(index, _)| Resolution::ConstParam(index as u32))
    };
    // Inside a MEMBER's body, `Self` in expression position names the
    // owning type (so `Self(struct { ... })` constructs it) — a scope
    // layer between the locals and the file, like the binder's const
    // params.
    let self_owner = crate::member_owner(db, item).map(|owner| crate::item_loc(db, owner));
    let mut map = ArenaMap::default();
    for (expr, data) in body.exprs.iter() {
        let ExprData::NameRef(name) = data else {
            continue;
        };
        let local = scopes
            .scope_of(expr)
            .and_then(|scope| scopes.resolve_in_scope(scope, name));
        let resolution = local.map(Resolution::Local).or_else(|| {
            const_param(name).or_else(|| {
                if name == "Self"
                    && let Some(owner) = &self_owner
                {
                    return Some(Resolution::TypeItem(owner.clone()));
                }
                file_scope.resolve(name).or_else(|| {
                    Builtin::by_name(name)
                        .filter(|builtin| *builtin != Builtin::IndexOutOfBounds || in_prelude)
                        .map(Resolution::Builtin)
                })
            })
        });
        if let Some(resolution) = resolution {
            map.insert(expr, resolution);
        }
    }
    map
}
