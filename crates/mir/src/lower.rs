//! HIR → MIR lowering. Total: it never bails and never panics on broken
//! input — erroneous expressions become [`TerminatorKind::Trap`]s, and
//! lowering carries on so the whole function is always present in the CFG.
//! A trap for an error diagnostic carries that diagnostic's message; the
//! `trap_guard` test checks that every error has one.

use base_db::Db;
use hir::body::{BinOp, Body, ExprData, LiteralData, MatchArm, PatData, Stmt};
use hir::infer::{InferenceDiagnostic, InferenceResult};
use hir::{BindingId, ExprId, ItemId, ItemLoc, PatId, PlaceChain, PlaceRoot, Resolution, Ty};
use la_arena::{Arena, ArenaMap};
use rustc_hash::FxHashMap;

use crate::{
    AggregateKind, BlockData, BlockId, BodyId, CastStep, Const, DeferredBorrow, ExternFn,
    LocalData, LocalId, MirBody, MirDiagnostic, MirLowered, Operand, Place, Scope, Statement,
    StatementKind, Terminator, TerminatorKind, ValueExpr,
};

/// The backstop trap of a `match` with an arm refused on a broken type:
/// the type's own diagnostic sits elsewhere.
const REFUSED_ARM: &str = "this `match` cannot run: one of its patterns has a broken type";

pub(crate) fn lower_item(db: &dyn Db, item: ItemId<'_>) -> MirLowered {
    let body = hir::body::body(db, item);
    let infer = hir::infer::infer(db, item);
    let own_generics = hir::item_data(db, item)
        .as_ref()
        .map(|it| it.generics.as_slice())
        .unwrap_or(&[]);
    let mut ctx = LowerCtx {
        db,
        item,
        loc: hir::item_loc(db, item),
        body,
        infer,
        findings: hir::body_findings(db, item),
        range_traps: hir::range_traps(db, item),
        layout_traps: layout::range_traps(db, item),
        resolutions: hir::resolutions(db, item),
        own_generics,
        bodies: Arena::default(),
        const_blocks: Vec::new(),
        const_args: Vec::new(),
        diagnostics: Vec::new(),
        value_traps: FxHashMap::default(),
        call_traps: FxHashMap::default(),
        const_call_traps: FxHashMap::default(),
        assign_traps: FxHashMap::default(),
        unsafe_traps: FxHashMap::default(),
        nonexhaustive_traps: FxHashMap::default(),
        entry_traps: FxHashMap::default(),
        stmt_traps: FxHashMap::default(),
        arm_traps: FxHashMap::default(),
        initializer_context: true,
        dict_locals: Vec::new(),
    };
    ctx.seed_traps();
    let root = body.root.map(|root| {
        let ty = ctx.ty(root);
        ctx.lower_fn(&[], root, ty)
    });
    MirLowered {
        bodies: ctx.bodies,
        root,
        const_blocks: ctx.const_blocks,
        const_args: ctx.const_args,
        diagnostics: ctx.diagnostics,
    }
}

struct LowerCtx<'db> {
    db: &'db dyn Db,
    item: ItemId<'db>,
    /// The lowered item's own identity — the `item` half a forwarded
    /// const param (`ConstArgValue::Param`) must match to resolve against
    /// the executing frame's instance.
    loc: ItemLoc,
    body: &'db Body,
    infer: &'db InferenceResult,
    findings: hir::BodyFindings<'db>,
    range_traps: &'db [(hir::TrapSite, String)],
    /// The traps of layout errors (the `layout` crate's), placed the same way.
    layout_traps: &'db [(hir::TrapSite, String)],
    resolutions: &'db ArenaMap<ExprId, Resolution>,
    /// The item's own generic binder — the index space
    /// [`Resolution::ConstParam`] refers into, converted to the dense
    /// const-only indexing [`Const::ConstParam`] uses (see
    /// [`LowerCtx::const_param_index`]).
    own_generics: &'db [hir::item_tree::GenericParamData],
    bodies: Arena<MirBody>,
    const_blocks: Vec<(ExprId, BodyId)>,
    /// Turbofish const-argument bodies, in lowering order — see
    /// [`MirLowered::const_args`].
    const_args: Vec<(ExprId, BodyId)>,
    diagnostics: Vec<MirDiagnostic>,
    /// Expressions whose *value* the context can't accept (type mismatches):
    /// lowered normally for the CFG, then trapped before the value flows on.
    value_traps: FxHashMap<ExprId, Vec<String>>,
    /// Call expressions whose call *operation* is broken (wrong arity,
    /// callee not callable): callee and arguments lower, the call itself
    /// becomes a trap.
    call_traps: FxHashMap<ExprId, Vec<String>>,
    /// Call expressions const-check rejected: illegal in a const context,
    /// fine as runtime code. How they trap depends on where they lower —
    /// see the `ExprData::Call` arm.
    const_call_traps: FxHashMap<ExprId, Vec<String>>,
    /// Assignment *targets* inference rejected (immutable binding, item,
    /// builtin), keyed by the target expression: the write must not happen,
    /// so `lower_assign_target` traps instead of storing. The target is
    /// never lowered as a read, so unlike `value_traps` these only fire
    /// there.
    assign_traps: FxHashMap<ExprId, Vec<String>>,
    /// Raw-pointer derefs outside any `unsafe { ... }` block, keyed by the
    /// deref expression: the operation must not execute at all (a read
    /// traps instead of loading, a write traps instead of storing), with
    /// exactly the squiggle's message.
    unsafe_traps: FxHashMap<ExprId, Vec<String>>,
    /// Non-exhaustive `match` expressions, keyed by the match: the value
    /// only fails to exist when the *uncovered* case actually shows up, so
    /// this is not a value trap — it becomes the switch's otherwise-arm
    /// trap (or the whole lowering, when no arm can run), firing with
    /// exactly the squiggle's message.
    nonexhaustive_traps: FxHashMap<ExprId, String>,
    /// Expressions that must not start at all: control reaching one traps
    /// before any of it is evaluated.
    entry_traps: FxHashMap<ExprId, Vec<String>>,
    /// Statements that must not start, keyed by (block, statement index);
    /// the index one past the last statement is the block's tail.
    stmt_traps: FxHashMap<(ExprId, usize), Vec<String>>,
    /// Messages to trap with on taking a match arm, before it binds; keyed
    /// by the arm's pattern.
    arm_traps: FxHashMap<PatId, Vec<String>>,
    /// True while lowering the item initializer's own const context: the
    /// root body outside any `fn` literal and outside any `const` block.
    /// That is the one const context with a runtime escape (the runner's
    /// synthetic entry), so its const violations get conditional
    /// [`TerminatorKind::ConstTrap`]s instead of unconditional traps.
    initializer_context: bool,
    /// The hidden dictionary parameters of the item's ROOT fn literal,
    /// when its binder carries bounds: one entry per canonical slot
    /// ([`hir::bound_slots`]), each with one local per trait requirement.
    /// Bound-directed calls read these; recursion/forwarding copies them
    /// onward.
    dict_locals: Vec<(hir::BoundSlot, Vec<LocalId>)>,
}

/// A call operand's `.&mut` mint, held back until every operand of the
/// call has run (G24).
struct PendingMint {
    dest: LocalId,
    held: Held,
    origin: ExprId,
}

/// What a held mint makes at the call.
enum Held {
    /// A value lowered where the operand is written (a reborrow).
    Value(ValueExpr),
    /// `flavor`'s address of `root` extended by `steps`. An element step
    /// is its `index_mut` call, made at the mint, so an `a[i]` operand does
    /// not borrow `a` before the later operands run.
    Place {
        root: Place,
        steps: Vec<PlaceStep>,
        flavor: PtrFlavor,
    },
}

/// One step of a place, its index value already evaluated; an element
/// step's call is made when the steps are applied.
enum PlaceStep {
    Proj(crate::ProjElem),
    Index(ElementStep),
}

/// An element step `a[i]` outside the prelude, its array's length
/// resolved.
struct ElementStep {
    link: ExprId,
    array: Ty,
    elem: Ty,
    len: Const,
    index: Operand,
}

/// Where a borrow walk puts its mint: pushed where it is reached, or held
/// for the caller to push at the call.
enum MintAt<'a> {
    Now,
    Call(&'a mut Option<PendingMint>),
}

impl MintAt<'_> {
    /// Only a `.&mut` waits for the call (G24); anything else is minted
    /// where it is written.
    fn only_if_mutable(self, mutable: bool) -> Self {
        if mutable { self } else { MintAt::Now }
    }

    fn mint(self, b: &mut BodyBuilder, dest: LocalId, value: ValueExpr, origin: ExprId) {
        match self {
            MintAt::Now => b.push_assign(dest, value, origin),
            MintAt::Call(slot) => {
                *slot = Some(PendingMint {
                    dest,
                    held: Held::Value(value),
                    origin,
                })
            }
        }
    }
}

impl LowerCtx<'_> {
    fn seed_traps(&mut self) {
        let hir::BodyFindings {
            inference,
            const_check,
            unsafe_check,
            outlives,
            linear,
            conversions,
        } = self.findings;
        let mut pat_traps = Vec::new();
        let mut pat_errors = Vec::new();
        for diag in inference {
            // A pattern's error: where it traps depends on whose pattern it
            // is (below).
            if let Some(pat) = diag.pat()
                && diag.severity() == hir::Severity::Error
            {
                pat_errors.push((pat, diag.expr(), diag.message()));
                continue;
            }
            match diag {
                InferenceDiagnostic::TypeMismatch { expr, .. }
                | InferenceDiagnostic::AllBranchesMismatch { expr, .. } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                InferenceDiagnostic::ArgCountMismatch { expr, .. } => {
                    push_trap(&mut self.call_traps, *expr, diag.message());
                }
                // Reported on the callee; the unexecutable operation is the
                // call around it.
                InferenceDiagnostic::NotCallable { expr: callee, .. } => {
                    if let Some(call) = self.call_for_callee(*callee) {
                        push_trap(&mut self.call_traps, call, diag.message());
                    }
                }
                InferenceDiagnostic::IfBranchMismatch { else_expr, .. } => {
                    push_trap(&mut self.value_traps, *else_expr, diag.message());
                }
                // The mention's value cannot be produced: undecided, or
                // decided as a type this use doesn't have.
                InferenceDiagnostic::NeedsAnnotation { expr, .. }
                | InferenceDiagnostic::OutvotedUse { expr, .. } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // Reported on the assignment's target; the operation that
                // must not execute is the write — `lower_assign_target`
                // looks these up by target instead of the read path's
                // `value_traps` (the target is never lowered as a read).
                InferenceDiagnostic::AssignToImmutable { target, .. }
                | InferenceDiagnostic::AssignToItem { target, .. }
                | InferenceDiagnostic::AssignToBuiltin { target, .. } => {
                    push_trap(&mut self.assign_traps, *target, diag.message());
                }
                // A literal that doesn't have the record type it must have,
                // or a field value with nowhere to go: the value must not
                // flow on. `RecordLitExtraField` squiggles the field name,
                // but the diagnostic's `expr` is the field's value — a value
                // trap there is the direct reconciliation.
                InferenceDiagnostic::RecordLitMissingFields { expr, .. }
                | InferenceDiagnostic::RecordLitExtraField { expr, .. } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // Both are reported at (or inside) the field-access
                // expression, which is exactly the value that cannot be
                // produced — the reconciliation is direct.
                InferenceDiagnostic::NoSuchField { expr, .. }
                | InferenceDiagnostic::FieldOnUnknownType { expr, .. } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // A bare type name read as a value: the name itself is the
                // value that cannot be produced. So is `other` in an
                // undecided record field (`x: other`) that reads as a value.
                InferenceDiagnostic::TypeNotValue { expr, .. }
                | InferenceDiagnostic::FieldColonValue { expr } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // `x: Type` with no value: there is nothing to evaluate, so
                // the field traps before the type name is read.
                InferenceDiagnostic::FieldTypeNoValue { expr } => {
                    push_trap(&mut self.entry_traps, *expr, diag.message());
                }
                // A construction call with the wrong arity: like
                // `ArgCountMismatch`, the call operation itself is broken.
                InferenceDiagnostic::TypeCtorArgCount { expr, .. } => {
                    push_trap(&mut self.call_traps, *expr, diag.message());
                }
                // A `::` path that names no variant (or no enum at all, or
                // a FIELD — the wrong namespace): the path itself is the
                // value that cannot be produced.
                InferenceDiagnostic::NoSuchVariant { expr, .. }
                // An elided variant with no enum in view: the sigil itself
                // is the value that cannot be produced.
                | InferenceDiagnostic::ElidedVariantNoEnum { expr, .. }
                | InferenceDiagnostic::NoVariantsOnStruct { expr, .. }
                | InferenceDiagnostic::QualifiedPathIsField { expr, .. }
                | InferenceDiagnostic::VariantPathOnValue { expr, .. } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // `Shape(...)` on an enum: the call operation is broken
                // (an enum constructs through its variants).
                InferenceDiagnostic::EnumCtorIsVariant { expr, .. } => {
                    push_trap(&mut self.call_traps, *expr, diag.message());
                }
                // Deferred like any other error, but only on the executions
                // that reach the uncovered case: the otherwise arm traps.
                InferenceDiagnostic::NonExhaustiveMatch { expr, .. } => {
                    self.nonexhaustive_traps.insert(*expr, diag.message());
                }
                // Warnings: an unreachable arm is dead (lowers as an
                // unreachable block), and a bind shadowing a variant name is
                // well-typed — neither traps.
                InferenceDiagnostic::UnreachableArm { .. }
                | InferenceDiagnostic::BindShadowsVariant { .. } => {}
                // Pattern errors (`pat_errors`, above).
                InferenceDiagnostic::NonEnumScrutineeVariantPat { .. }
                | InferenceDiagnostic::PatNoSuchVariant { .. }
                | InferenceDiagnostic::PatWrongEnum { .. }
                | InferenceDiagnostic::PatLiteralTypeMismatch { .. }
                | InferenceDiagnostic::PatArity { .. }
                | InferenceDiagnostic::PatPathError { .. }
                | InferenceDiagnostic::VariantPatUnknownScrutinee { .. }
                | InferenceDiagnostic::PatIntLiteralTooLarge { .. } => {}
                // A `break`/`continue` with no loop to go to, or a
                // `return` with no body to leave (or one reserved inside a
                // `const` block): there is no edge to emit, so the
                // expression itself is the operation that cannot execute —
                // a value trap right there. `lower_expr_inner`'s `Return`
                // arm checks for the trap BEFORE terminating, so it lands
                // in the block that reaches the `return` instead of the
                // dead block after it.
                InferenceDiagnostic::BreakOutsideLoop { expr }
                | InferenceDiagnostic::ContinueOutsideLoop { expr }
                | InferenceDiagnostic::ReturnOutsideFn { expr }
                | InferenceDiagnostic::ReturnInConstBlock { expr } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // Pattern errors (`pat_errors`, above).
                InferenceDiagnostic::PatUnknownField { .. }
                | InferenceDiagnostic::PatMissingFields { .. }
                | InferenceDiagnostic::PatBindingNeedsAnnotation { .. }
                | InferenceDiagnostic::PatNotRecord { .. }
                | InferenceDiagnostic::PatNotArray { .. }
                | InferenceDiagnostic::PatArrayLength { .. }
                | InferenceDiagnostic::PatUnknownType { .. }
                | InferenceDiagnostic::PatNamedTypeMismatch { .. }
                | InferenceDiagnostic::RefutablePattern { .. } => {}
                // A broken generic mention: the mention's value cannot be
                // produced — a value trap right there (checked before the
                // `GenericApp` arm would lower an instantiation).
                InferenceDiagnostic::GenericArgCount { expr, .. }
                | InferenceDiagnostic::NotGeneric { expr, .. }
                | InferenceDiagnostic::ConstArgHole { expr }
                | InferenceDiagnostic::UnexpectedRegionArg { expr, .. }
                | InferenceDiagnostic::RegionArgAtMention { expr, .. }
                | InferenceDiagnostic::GenericArgKindMismatch { expr, .. }
                | InferenceDiagnostic::MissingConstArgs { expr, .. }
                | InferenceDiagnostic::CannotInferGenericParam { expr, .. }
                | InferenceDiagnostic::FnConstArg { expr }
                | InferenceDiagnostic::TypeConstArgUnsupported { expr, .. } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // Reported on the assignment's target, like the arms above.
                InferenceDiagnostic::AssignToConstParam { target, .. } => {
                    push_trap(&mut self.assign_traps, *target, diag.message());
                }
                // A deref of a non-pointer: the deref's value cannot be
                // produced.
                InferenceDiagnostic::DerefNonPointer { expr, .. } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // Indexing a non-array, or a compile-time-known index past
                // a compile-time-known length: the element's value cannot
                // be produced (the OOB trap carries exactly the text the
                // runtime bounds check would have used).
                InferenceDiagnostic::IndexNonArray { expr, .. }
                | InferenceDiagnostic::IndexOutOfBounds { expr, .. } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // An empty array with an unknowable element type: the
                // value has no type to be produced at.
                InferenceDiagnostic::EmptyArrayNeedsAnnotation { expr } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // A layout question with no answer: the mention has no
                // value to call.
                InferenceDiagnostic::LayoutQuery { expr, .. } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // A literal with no width (no defining use) or one that
                // doesn't fit its resolved width: the value cannot be
                // produced — a value trap right on the literal. A pattern
                // literal's is a pattern error (above).
                InferenceDiagnostic::CannotInferNumberType { expr, .. }
                | InferenceDiagnostic::IntLiteralOutOfRange { expr, .. } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // An array value in a const-arg position: like `FnConstArg`
                // above, the mention's value refuses.
                InferenceDiagnostic::ArrayConstArg { expr } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // A broken address-of: keyed on the WHOLE `.&raw` expression
                // (the squiggle may sit on the root name inside it, but the
                // value that cannot be produced is the pointer).
                InferenceDiagnostic::AddrOfNonPlace { expr, .. } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // The safe-borrow twins, keyed the same way: the value that
                // cannot be produced is the borrow.
                InferenceDiagnostic::DotThroughBorrow { expr, .. }
                // A conversion target that is not a scalar: keyed on the
                // callee, which the call's lowering looks up.
                | InferenceDiagnostic::ConversionTargetNotScalar { expr, .. }
                | InferenceDiagnostic::BorrowNonPlace { expr, .. }
                | InferenceDiagnostic::MoveOutOfBorrow { expr, .. } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                InferenceDiagnostic::BorrowMutImmutable { borrow, .. }
                | InferenceDiagnostic::BorrowMutItem { borrow, .. }
                | InferenceDiagnostic::BorrowMutThroughShared { borrow, .. }
                | InferenceDiagnostic::BorrowThroughRawPointer { borrow, .. } => {
                    push_trap(&mut self.value_traps, *borrow, diag.message());
                }
                // Writes through pointers the checker rejected: keyed on
                // the governing deref (the target itself for `p.* = v;`,
                // the chain's outermost deref for `p.*.x = v;`), like the
                // other assign traps.
                InferenceDiagnostic::AssignThroughShared { target, .. } => {
                    push_trap(&mut self.assign_traps, *target, diag.message());
                }
                // A broken dot-call: the call operation itself cannot
                // execute (arguments still evaluate for effects).
                InferenceDiagnostic::NoSuchMember { expr, .. }
                | InferenceDiagnostic::NotDotCallable { expr, .. }
                // The two receiver-shape refusals are the same kind of
                // broken dot-call: the member exists, this receiver cannot
                // reach it, so the CALL is what must not execute.
                | InferenceDiagnostic::MemberWantsBorrowReceiver { expr, .. }
                | InferenceDiagnostic::MemberWantsExclusiveReceiver { expr, .. }
                | InferenceDiagnostic::FieldNotCallable { expr, .. } => {
                    push_trap(&mut self.call_traps, *expr, diag.message());
                }
                // A member reached without a call: the value cannot be
                // produced.
                InferenceDiagnostic::MemberNotCalled { expr, .. } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // Generic arguments written on a member or a variant —
                // reserved (a member's own consts), miscounted, or
                // misplaced (a variant's belong to the enum). The list is
                // written on the path, but a member's entry points key the
                // report on the CALL (that is the range the squiggle
                // covers), so the trap has to be keyed the same way it is
                // reported: a call whose path was refused must not execute
                // — otherwise the callee runs and reports something else
                // (a reserved const parameter read in the impl's body).
                InferenceDiagnostic::MemberOwnConstArgs { expr, .. }
                | InferenceDiagnostic::MemberGenericArgCount { expr, .. }
                | InferenceDiagnostic::VariantOwnGenericArgs { expr, .. } => {
                    if matches!(self.body.exprs[*expr], ExprData::Call { .. }) {
                        push_trap(&mut self.call_traps, *expr, diag.message());
                    } else {
                        push_trap(&mut self.value_traps, *expr, diag.message());
                    }
                }
                // A bare trait name (or a member value with no implementer
                // named, one that would capture a dictionary, an associated
                // type, a bounded generic used as a value, a named generic
                // argument): the value cannot be produced.
                InferenceDiagnostic::TraitNotValue { expr, .. }
                | InferenceDiagnostic::QualifiedTraitMemberValue { expr, .. }
                | InferenceDiagnostic::BoundMemberValue { expr, .. }
                | InferenceDiagnostic::AssocTypeReserved { expr, .. }
                | InferenceDiagnostic::NamedGenericArg { expr, .. }
                | InferenceDiagnostic::QualifiedTraitMemberOnType { expr, .. }
                | InferenceDiagnostic::TraitHasNoMember { expr, .. }
                | InferenceDiagnostic::BoundFnValue { expr, .. } => {
                    push_trap(&mut self.value_traps, *expr, diag.message());
                }
                // A use of a reserved generic trait: the referenced value/
                // call cannot be produced (same call-vs-value split as the
                // bound failures below).
                // Bound-resolution failures: reported on the CALL for the
                // dot-form/qualified sites (the call operation is what
                // cannot execute) and on the MENTION for path calls (its
                // value refuses before the call).
                //
                // The `forget` bound joins them: it is a bound failure at
                // an instantiation edge like any other, and the value the
                // mention would produce is the thing it refuses.
                InferenceDiagnostic::UnsatisfiedBound { expr, .. }
                | InferenceDiagnostic::ForgetBoundUnsatisfied { expr, .. }
                | InferenceDiagnostic::NoTraitImpl { expr, .. }
                | InferenceDiagnostic::MemberCallAmbiguity { expr, .. }
                | InferenceDiagnostic::NestedBoundUse { expr }
                | InferenceDiagnostic::GenericTraitReserved { expr, .. }
                | InferenceDiagnostic::CannotInferSelf { expr, .. } => {
                    if matches!(self.body.exprs[*expr], ExprData::Call { .. }) {
                        push_trap(&mut self.call_traps, *expr, diag.message());
                    } else {
                        push_trap(&mut self.value_traps, *expr, diag.message());
                    }
                }
            }
        }
        // A refused `into`: keyed on the callee, which the call's lowering
        // looks up.
        for diag in conversions {
            push_trap(&mut self.value_traps, diag.expr(), diag.message());
        }
        for diag in unsafe_check {
            match diag {
                // Deref findings land on the deref expression itself — the
                // operation (read or write) that must not run outside
                // `unsafe`.
                hir::UnsafeCheckDiagnostic::DerefOutsideUnsafe { .. } => {
                    push_trap(&mut self.unsafe_traps, diag.expr(), diag.message());
                }
                // Unsafe-builtin findings land on the call — the call is
                // the operation that must not execute, so it traps like
                // any broken call (arguments still evaluated for effects).
                hir::UnsafeCheckDiagnostic::BuiltinCallOutsideUnsafe { call, .. }
                // An `extern`-item call lands the same way, for the same
                // reason: the call is the operation that must not run.
                | hir::UnsafeCheckDiagnostic::ExternCallOutsideUnsafe { call, .. }
                // And so does a call through a VALUE of `unsafe fn` type,
                // which is the same operation reached one indirection
                // later. Taking the value is free and lowers normally —
                // only the call refuses.
                | hir::UnsafeCheckDiagnostic::UnsafeFnValueCallOutsideUnsafe { call } => {
                    push_trap(&mut self.call_traps, *call, diag.message());
                }
            }
        }
        // Const-check diagnostics are reported on the *callee* (the
        // squiggle sits there), but the operation that must not execute is
        // the call around it — same reconciliation as `NotCallable` above.
        for diag in const_check {
            if let Some(call) = self.call_for_callee(diag.expr()) {
                push_trap(&mut self.const_call_traps, call, diag.message());
            }
        }
        // A broken pattern in a match arm: the arm still lowers, nothing
        // dispatches to it, and the match's value is refused. Any other
        // pattern is a `let`'s or a parameter's: its destructure must not
        // run.
        // TODO(#255): trap only the values that reach the arm.
        let mut arm_of_pat = None; // built on the first error that needs it
        if !pat_errors.is_empty() {
            let arm_of_pat = arm_of_pat.get_or_insert_with(|| arm_owners(self.body));
            for (pat, match_expr, message) in pat_errors {
                if arm_of_pat.contains_key(&pat) {
                    push_trap(&mut self.value_traps, match_expr, message);
                } else {
                    pat_traps.push((pat, message));
                }
            }
        }
        // A borrow forced past what its signature or storage allows: the
        // value must not flow on.
        for diag in outlives {
            push_trap(&mut self.value_traps, diag.expr(), diag.message());
        }
        for diag in linear {
            use hir::linear_check::LinearDiagnostic as L;
            let message = diag.render(self.db, self.item);
            match diag {
                // The write would lose the value the place holds: it must
                // not happen.
                L::AssignOverPlace { target } => {
                    push_trap(&mut self.assign_traps, *target, message);
                }
                // Reported where the obligation breaks: the read that
                // duplicates, the value dropped or held where nothing can
                // consume it. Control does not pass. (What breaks on a
                // path, `crate::moves` finds on this MIR and traps itself.)
                L::Discarded { expr }
                | L::BorrowedTemporary { expr }
                | L::CopiedOut { expr }
                | L::Repeated { expr }
                | L::ItemHoldsLinear { expr }
                | L::ConstBlockHoldsLinear { expr } => {
                    push_trap(&mut self.value_traps, *expr, message);
                }
                // A pattern that skips a linear field or swallows a linear
                // scrutinee traps where the pattern runs.
                L::RestSkipsLinear { pat, .. } | L::WildcardSkipsLinear { pat, .. } => {
                    pat_traps.push((*pat, message));
                }
            }
        }
        if !pat_traps.is_empty() {
            // Where a pattern's error traps: a parameter's on entry to its
            // `fn`, before the destructure; one nested in a match arm on
            // taking the arm, before it binds; a `let`'s at its site.
            let fn_of_param = param_pats(self.body);
            let arm_of_pat = arm_of_pat.get_or_insert_with(|| arm_owners(self.body));
            let mut let_traps = Vec::new();
            for (pat, message) in pat_traps {
                if let Some(&body) = fn_of_param.get(&pat) {
                    push_trap(&mut self.entry_traps, body, message);
                } else if let Some(&arm) = arm_of_pat.get(&pat).filter(|&&arm| arm != pat) {
                    push_trap(&mut self.arm_traps, arm, message);
                } else {
                    let_traps.push((pat, message));
                }
            }
            for (site, message) in hir::trap_sites_for_pats(self.db, self.item, let_traps) {
                self.plant(site, message);
            }
        }
        for (site, message) in self.range_traps.iter().chain(self.layout_traps) {
            self.plant(*site, message.clone());
        }
    }

    /// Record a trap at a site found from a source position. An earlier
    /// trap on the same site wins.
    fn plant(&mut self, site: hir::TrapSite, message: String) {
        match site {
            hir::TrapSite::Expr(expr) => {
                push_trap(&mut self.entry_traps, expr, message);
            }
            hir::TrapSite::Stmt { block, index } => {
                push_trap(&mut self.stmt_traps, (block, index), message);
            }
        }
    }

    /// The call expression whose callee is `callee`, if any — const-check
    /// and `NotCallable` diagnostics are reported on the callee, but the
    /// trap belongs on the call: that's the operation that actually fails
    /// to execute.
    fn call_for_callee(&self, callee: ExprId) -> Option<ExprId> {
        self.body.exprs.iter().find_map(|(id, data)| match data {
            ExprData::Call { callee: c, .. } if *c == callee => Some(id),
            _ => None,
        })
    }

    /// The type MIR sees for an expression — REGION-ERASED.
    ///
    /// This is the region boundary of the whole compiler, and it is one
    /// function on purpose. Below it nothing can observe a region: MIR
    /// snapshots, `Instance` keys, the backend's mono keys and every
    /// `hir::Ty` hashed into them are all downstream of this call, so a
    /// borrow of `@a` and a borrow of `@b` are the same type to all of
    /// them. That is what makes borrow check a DECL-level query — one
    /// check per body, never one per instantiation — and what keeps the
    /// specialization law true by construction rather than by review.
    fn ty(&self, expr: ExprId) -> Ty {
        self.infer
            .type_of_expr
            .get(expr)
            .map(Ty::erase_regions)
            .unwrap_or(Ty::Error)
    }

    /// The positional index of `name` in `receiver`'s record type — the
    /// name→index resolution both field reads and field-assign places use.
    /// A named receiver projects through its declared shape: erased at
    /// runtime, the value is the underlying record and the index comes from
    /// the declaration's sorted field order (the same canonical order
    /// `Ty::Record` uses). `None` when the receiver isn't a (known) record
    /// or the field doesn't exist — always already diagnosed upstream.
    fn field_index(&self, receiver: ExprId, name: &str) -> Option<u32> {
        let receiver_record = match self.ty(receiver) {
            Ty::Record(rec) => Some(Ty::Record(rec)),
            // Substituted for honesty, though the *index* is
            // arg-independent (names sort the same under any substitution).
            Ty::Named(named) => hir::type_underlying_for(self.db, &named),
            _ => None,
        };
        match receiver_record {
            Some(Ty::Record(rec)) => rec
                .fields
                .iter()
                .position(|(n, _)| n == name)
                .map(|index| index as u32),
            _ => None,
        }
    }

    fn lower_fn(&mut self, params: &[hir::body::Param], body_expr: ExprId, ret_ty: Ty) -> BodyId {
        self.lower_fn_inner(params, body_expr, ret_ty, false)
    }

    /// [`Self::lower_fn`], optionally appending the hidden dictionary
    /// parameters of the item's binder bounds (the erased
    /// dictionary-passing lowering: one parameter per bound slot per
    /// trait requirement, strictly after the written parameters — call
    /// sites append the matching operands in the same canonical order).
    fn lower_fn_inner(
        &mut self,
        params: &[hir::body::Param],
        body_expr: ExprId,
        ret_ty: Ty,
        with_dicts: bool,
    ) -> BodyId {
        let mut b = BodyBuilder::new(ret_ty, body_expr);
        // An error in a parameter pattern traps before anything destructures;
        // the body after it is dead.
        if !params.is_empty()
            && !self.entry_traps.is_empty()
            && let Some(messages) = self.entry_traps.remove(&body_expr)
        {
            self.trap(&mut b, body_expr, messages);
        }
        for param in params {
            let local = self.alloc_pat_slot_local(&mut b, param.pat, body_expr);
            b.params.push(local);
        }
        if with_dicts {
            let file = self.loc.file;
            let slots = hir::bound_slots(self.db, file, self.own_generics);
            for slot in slots {
                let requirements = hir::trait_requirements(self.db, slot.trait_.to_id(self.db));
                let param_data = self.own_generics.get(slot.param_index as usize);
                let mut locals = Vec::with_capacity(requirements.len());
                for req in requirements {
                    // The local's type: the requirement's scheme at the
                    // bound rigid param (display-only; the interpreter
                    // never consults it).
                    let self_ty = param_data
                        .map(|param| {
                            Ty::Param(hir::ty::ParamTy {
                                item: self.loc.clone(),
                                index: slot.param_index,
                                name: std::sync::Arc::from(param.name.as_str()),
                            })
                        })
                        .unwrap_or(Ty::Error);
                    let ty = hir::traits::lower_requirement_sig(
                        self.db,
                        &slot.trait_,
                        req,
                        &slot.trait_,
                        self_ty,
                    )
                    .unwrap_or(Ty::Error);
                    let local = b.temp(ty);
                    b.params.push(local);
                    locals.push(local);
                }
                self.dict_locals.push((slot, locals));
            }
        }
        let op = self.lower_expr(&mut b, body_expr);
        let ret = b.ret;
        b.push_assign(ret, ValueExpr::Use(op), body_expr);
        b.terminate(TerminatorKind::Return, body_expr);
        self.bodies.alloc(MirBody {
            locals: b.locals,
            blocks: b.blocks,
            params: b.params,
            entry: b.entry,
            deferred_borrows: b.deferred_borrows,
            index_steps: b.index_steps,
        })
    }

    /// Lower an expression, MATERIALIZING any reborrow the checker
    /// inserted at it.
    ///
    /// An implicit reborrow that produces no MIR operation is invisible to
    /// the interpreter's aliasing tree: the child node never exists, so
    /// there is no parent/child relation to violate and a write through the
    /// parent while the child is live goes undetected. M07 says
    /// degradation is not spelled `v.*.&` "because the explicit form
    /// produces exactly the same child node" — which is a statement about
    /// the IR, and it has to be made true rather than assumed.
    ///
    /// Only a PLACE-shaped source is reborrowed. A freshly-formed borrow
    /// (`x.&mut` passed straight into a call) is already its own node;
    /// wrapping it again would mint a redundant child and change what the
    /// tree reports. What needs the reborrow is a NAMED holder — `m` in
    /// `bump(m)` — which is exactly the case the affinity correction is
    /// about.
    fn lower_expr(&mut self, b: &mut BodyBuilder, expr: ExprId) -> Operand {
        let op = self.lower_expr_traps(b, expr, MintAt::Now);
        self.materialize_reborrow(b, expr, op, MintAt::Now)
    }

    /// The reborrow the checker inserted at `expr` (G14), minted per `at`;
    /// `op` unchanged when there is none.
    fn materialize_reborrow(
        &mut self,
        b: &mut BodyBuilder,
        expr: ExprId,
        op: Operand,
        at: MintAt<'_>,
    ) -> Operand {
        let Some(&mutable) = self.infer.reborrows.get(expr) else {
            return op;
        };
        if !self.is_place_expr(expr) {
            return op;
        }
        let at = at.only_if_mutable(mutable);
        // G14's auto-ref exception, materialized: a safe borrow of `x.*`,
        // never of `x` itself, and never raw. A held mint reads its holder
        // here, in source order, into a place temp the loan pass pins until
        // the call (M22).
        let local = match at {
            MintAt::Now => self.operand_local(b, op, expr),
            MintAt::Call(_) => {
                let temp = b.temp(self.ty(expr));
                b.push_assign(temp, ValueExpr::Use(op), expr);
                temp
            }
        };
        let dest = b.temp(self.ty(expr));
        at.mint(
            b,
            dest,
            ValueExpr::Borrow {
                mutable,
                place: Place {
                    local,
                    projection: vec![crate::ProjElem::Deref],
                },
            },
            expr,
        );
        Operand::Copy(dest.into())
    }

    /// Whether this expression names a PLACE that holds a borrow — a
    /// variable, a field or element of one, or a deref chain. A call
    /// result, a literal or a freshly-formed borrow is not one.
    fn is_place_expr(&self, expr: ExprId) -> bool {
        let (root, kind) = self.body.place_root(expr);
        match kind {
            PlaceRoot::Name(_) => {
                matches!(self.resolutions.get(root), Some(Resolution::Local(_)))
            }
            PlaceRoot::Deref { .. } => true,
            PlaceRoot::Temporary(_) | PlaceRoot::Missing | PlaceRoot::Value => false,
        }
    }

    /// `expr` behind its traps. `at` places the mint of a written borrow.
    fn lower_expr_traps(&mut self, b: &mut BodyBuilder, expr: ExprId, at: MintAt<'_>) -> Operand {
        // Refused before it starts; the expression lowers after the trap,
        // so the CFG keeps it. A body with no errors skips the lookup.
        if !self.entry_traps.is_empty()
            && let Some(messages) = self.entry_traps.get(&expr).cloned()
        {
            self.trap(b, expr, messages);
        }
        let op = if self.lower_refused(b, expr) {
            Operand::Const(Const::Unit)
        } else {
            self.lower_expr_inner(b, expr, at)
        };
        // A value the context can't accept: it was evaluated (the CFG keeps
        // everything), now refuse to let it flow onward.
        if let Some(messages) = self.value_traps.get(&expr).cloned() {
            return self.trap(b, expr, messages);
        }
        op
    }

    fn lower_expr_inner(&mut self, b: &mut BodyBuilder, expr: ExprId, at: MintAt<'_>) -> Operand {
        let body = self.body;
        match &body.exprs[expr] {
            // Justified by the parse errors of the broken source.
            ExprData::Missing => self.trap(b, expr, "syntax error: missing expression".to_owned()),
            // The literal's width comes from inference. Anything else — an
            // unresolved number (no defining use), a mismatch recovery, an
            // out-of-range literal — carries a value trap already; the
            // placeholder is never observed.
            ExprData::Literal(LiteralData::Int(Some(value))) => match self.ty(expr) {
                // Out-of-range for the kind is unrepresentable (`IntValue::new`
                // returns `None`); such a literal already carries a value trap
                // (`IntLiteralOutOfRange`), so this placeholder is never
                // observed.
                Ty::Int(kind) => hir::IntValue::from_literal(kind, *value, false)
                    .map(|iv| Operand::Const(Const::Int(iv)))
                    .unwrap_or(Operand::Const(Const::Unit)),
                _ => Operand::Const(Const::Unit),
            },
            // Justified by the equally-worded literal diagnostic.
            ExprData::Literal(LiteralData::Int(None)) => {
                self.trap(b, expr, hir::diag::INT_LITERAL_TOO_LARGE.to_owned())
            }
            ExprData::Literal(LiteralData::Str(s)) => Operand::Const(Const::Str(s.clone())),
            ExprData::Literal(LiteralData::Bool(v)) => Operand::Const(Const::Bool(*v)),
            ExprData::Literal(LiteralData::Unit) => Operand::Const(Const::Unit),
            // No width to resolve and no range to check: a character
            // literal that lowers at all already names its value (a
            // malformed one lowers as `Missing`, upstream in hir).
            ExprData::Literal(LiteralData::Char(c)) => Operand::Const(Const::Char(*c)),
            ExprData::NameRef(name) => self.lower_name_ref(b, expr, name),
            // A turbofish mention. Type arguments need nothing at runtime
            // (TR06: rigid params never affect lowering), so a mention with
            // no const args is exactly the base item's own value; const
            // args lower to compile-time bodies of their own (they are
            // const contexts wherever the mention sits — same machinery as
            // `const` blocks) and an [`ValueExpr::Instantiate`] attaches
            // their values to the fn value.
            ExprData::GenericApp { base, .. } => {
                let name = match &body.exprs[*base] {
                    ExprData::NameRef(name) => name.as_str(),
                    _ => "",
                };
                match self.resolutions.get(*base) {
                    Some(Resolution::Item(loc)) => {
                        let loc = loc.clone();
                        // Recorded only when the arity matched and every
                        // const position got a value (broken mentions have
                        // value traps and never reach here).
                        let recorded = self.infer.const_args_of_expr.get(expr).cloned();
                        match recorded {
                            Some(args) if !args.is_empty() => {
                                let sig = hir::signature(self.db, loc.to_id(self.db));
                                if sig.contains_error() {
                                    // A broken scheme (fully-annotated rule
                                    // violated): the definition carries the
                                    // diagnostic; the mention's value
                                    // refuses like `lower_name_ref`'s
                                    // broken-annotation arm.
                                    return self.trap(
                                        b,
                                        expr,
                                        format!(
                                            "cannot use `{name}`: \
                                             its type annotation has errors"
                                        ),
                                    );
                                }
                                let const_args = args
                                    .iter()
                                    .map(|&(_, value)| {
                                        let body_id = self.lower_const_arg(value);
                                        Operand::Const(Const::ConstBlock(body_id))
                                    })
                                    .collect();
                                let dest = b.temp(self.ty(expr));
                                b.push_assign(
                                    dest,
                                    ValueExpr::Instantiate {
                                        item: loc,
                                        const_args,
                                    },
                                    expr,
                                );
                                Operand::Copy(dest.into())
                            }
                            // No const params: the instance's value IS the
                            // item's value (type args are type-level only),
                            // so the mention lowers exactly like a bare one.
                            _ => self.lower_name_ref(b, *base, name),
                        }
                    }
                    // Undiagnosed non-generic bases don't reach here (a
                    // clean mention resolves to a generic item or carries a
                    // `NotGeneric`-family value trap); kept total by
                    // lowering the base name as if the turbofish weren't
                    // there.
                    _ => self.lower_name_ref(b, *base, name),
                }
            }
            ExprData::Call { callee, args, .. } => {
                // `size_of::<T>()` and its siblings: a constant of the
                // build target, which the `layout` crate answers (T25).
                // Asked here so a question with no answer traps at the
                // call; the answer itself is asked again by whoever runs
                // the code, on its own target (X19).
                if self.is_layout_builtin(*callee) {
                    let asked = self.infer.layout_of_call.get(expr).cloned();
                    // Not asked: the mention or its field argument is in
                    // error, and lowering them traps with that error.
                    if asked.is_none() {
                        if self.value_traps.contains_key(callee) {
                            self.lower_expr(b, *callee);
                        } else {
                            self.refused_mention_args(b, *callee);
                        }
                    }
                    for &arg in args {
                        self.lower_expr(b, arg);
                    }
                    // A wrong argument count still traps with its error.
                    if let Some(messages) = self.call_refusal(b, expr) {
                        return self.trap(b, expr, messages);
                    }
                    let Some((question, ty)) = asked else {
                        b.terminate(TerminatorKind::Unreachable, expr);
                        b.current = b.new_block();
                        return Operand::Const(Const::Int(hir::IntValue::Usize(0)));
                    };
                    let ask = crate::LayoutAsk { question, ty };
                    return match ask.answer(self.db, layout::BUILD_DATA_MODEL) {
                        Ok(_) => Operand::Const(Const::Layout(std::sync::Arc::new(ask))),
                        Err(message) => {
                            let diag = MirDiagnostic::Layout {
                                expr: *callee,
                                message,
                            };
                            let message = diag.message();
                            self.diagnostics.push(diag);
                            self.trap(b, expr, message)
                        }
                    };
                }
                let shape = call_operands(body, self.infer, expr);
                // A construction call `Foo(arg)`. Erasure decision: nominal
                // types exist only in the static type system — a `Foo` *is*
                // its underlying record at runtime (`Value::Record`, no
                // tag), matching the language's types-don't-exist-at-runtime
                // stance. So the constructor lowers to nothing at all: the
                // argument's operand simply flows through. Equality between
                // two `Foo`s is therefore structural under the hood, and the
                // type system alone guarantees a `Foo` never meets a bare
                // record in a comparison. The callee is not lowered — a type
                // name has no value (reading one traps, see
                // `lower_name_ref`); as a construction head it is legal and
                // erased. A turbofished head (`Pair::<usize>(...)`) is the
                // same construction: the generic args are type-level only,
                // so the erasure story is identical.
                let ctor_head = match &body.exprs[*callee] {
                    ExprData::GenericApp { base, .. } => {
                        matches!(self.resolutions.get(*base), Some(Resolution::TypeItem(_)))
                    }
                    _ => matches!(self.resolutions.get(*callee), Some(Resolution::TypeItem(_))),
                };
                if ctor_head {
                    // A broken turbofish (arity, kinds, an unrepresentable
                    // const arg) was diagnosed — and value-trapped — on the
                    // CALLEE mention; the construction refuses with that
                    // exact message (args still evaluated for effects).
                    if let Some(messages) = self.value_traps.get(callee).cloned() {
                        self.refused_mention_args(b, *callee);
                        for &arg in args {
                            self.lower_expr(b, arg);
                        }
                        return self.trap(b, expr, messages);
                    }
                    let mut arg_ops = self.lower_call_operands(b, shape.operands());
                    // Wrong arity, or an enum type constructed directly
                    // (`EnumCtorIsVariant`): inference seeded a call trap;
                    // the arguments were still evaluated for their
                    // effects, like any broken call.
                    if let Some(messages) = self.call_traps.get(&expr).cloned() {
                        return self.trap(b, expr, messages);
                    }
                    return arg_ops.pop().unwrap_or(Operand::Const(Const::Unit));
                }
                // A directly-called variant constructor with payloads
                // (`Shape::Circle(3)`): no function value, no call — the
                // arguments assemble straight into the enum aggregate. The
                // callee path itself is not lowered (its first-class
                // lowering would synthesize a constructor body nothing here
                // needs).
                if matches!(
                    &body.exprs[*callee],
                    ExprData::VariantPath { .. } | ExprData::ElidedVariant { .. }
                ) && let Some(variant) = self.infer.variant_of_expr.get(*callee).cloned()
                    && matches!(self.ty(*callee), Ty::Fn(_))
                {
                    let arg_ops = self.lower_call_operands(b, shape.operands());
                    // Wrong arity: plain `ArgCountMismatch`, seeded as a
                    // call trap like any broken call.
                    if let Some(messages) = self.call_traps.get(&expr).cloned() {
                        return self.trap(b, expr, messages);
                    }
                    let dest = b.temp(self.ty(expr));
                    b.push_assign(dest, variant_aggregate(&variant, arg_ops), expr);
                    return Operand::Copy(dest.into());
                }
                // A BOUND-DIRECTED member call (`x.fmt(w)` on a rigid
                // `T: Display`, or a qualified call whose Self is a
                // bounded rigid param): an indirect call through the
                // enclosing body's hidden dictionary parameter — the
                // erased dictionary-passing lowering.
                if let Some(bound_call) = self.infer.bound_member_of_expr.get(expr).cloned() {
                    let arg_ops = self.lower_call_operands(b, shape.operands());
                    return self.lower_resolved_member_call(
                        b,
                        expr,
                        *callee,
                        arg_ops,
                        |this, _| {
                            this.bound_member_callee(&bound_call).ok_or_else(|| {
                                "cannot resolve the bound member here (broken bounds)".to_owned()
                            })
                        },
                    );
                }
                // A qualified short-form call (`Display::fmt(w, x)`) whose
                // Self resolved concretely: a direct call of the impl's
                // member with the arguments exactly as written (no
                // receiver is appended — Self is an ordinary parameter of
                // the requirement's signature).
                if let Some(member) = self.infer.qualified_member_of_expr.get(expr).cloned() {
                    let arg_ops = self.lower_call_operands(b, shape.operands());
                    return self.lower_resolved_member_call(b, expr, *callee, arg_ops, |_, _| {
                        Ok(Operand::Const(Const::Item(member)))
                    });
                }
                // A dot-call resolved to a BUILTIN member
                // (`line.next_char(i)`): a direct call of the builtin's
                // value, the receiver first, as a builtin member is spelled
                // to the dot-callable shape (TR01).
                if let Some(builtin) = self.infer.builtin_member_of_expr.get(expr).copied() {
                    let arg_ops = self.lower_call_operands(b, shape.operands());
                    if matches!(builtin, hir::Builtin::Into | hir::Builtin::TryInto) {
                        return self.lower_conversion(b, expr, *callee, arg_ops);
                    }
                    if builtin == hir::Builtin::Cast {
                        return self.lower_cast(b, expr, *callee, arg_ops);
                    }
                    return self.lower_resolved_member_call(b, expr, *callee, arg_ops, |_, _| {
                        Ok(Operand::Const(Const::Builtin(builtin)))
                    });
                }
                // A dot-call resolved to an inherent (or trait-impl)
                // member (TR01): a direct call of the member fn. Receiver
                // first (its borrow minted at the call, G24); the member's
                // own dictionary operands follow the written arguments. The
                // callee field expression is never lowered as a value.
                if let Some(member) = self.infer.member_of_expr.get(expr).cloned() {
                    let receiver = shape
                        .receiver
                        .expect("a member call's shape carries its receiver");
                    let arg_ops = self.lower_call_operands(b, shape.operands());
                    let callee_expr = *callee;
                    return self.lower_resolved_member_call(
                        b,
                        expr,
                        callee_expr,
                        arg_ops,
                        |this, b| {
                            Ok(this.member_callee_operand(b, expr, callee_expr, &member, receiver))
                        },
                    );
                }
                let callee_op = self.lower_expr(b, *callee);
                let mut arg_ops = self.lower_call_operands(b, shape.operands());
                // A call const-check rejected. Inside a `const fn` body or
                // a `const` block the code is a const context under every
                // execution, so the call is replaced by an unconditional
                // trap, like the broken calls below. At initializer level
                // the trap is conditional: forcing an item is always a
                // const context (the trap fires there), but the runner's
                // synthetic entry evaluates its initializer as run-mode
                // code at const depth 0 — the one execution where the call
                // may proceed.
                if let Some(messages) = self.call_refusal(b, expr) {
                    return self.trap(b, expr, messages);
                }
                // A direct call of a bounded generic fn: the mention's
                // dictionary operands append after the written arguments
                // (the hidden parameters the callee's root literal
                // declared, in the same canonical order).
                match self.dict_operands(*callee) {
                    Ok(ops) => arg_ops.extend(ops),
                    Err(message) => return self.trap(b, expr, message),
                }
                // Divergence comes from the *callee's* signature, not the
                // call expression's type: inference recovers a mismatch with
                // the expected type ("trust the annotation"), so e.g.
                // `static f: ! = g();` types the call as `!` even though `g`
                // returns — emitting `target: None` from that would make a
                // returning call an internal error at runtime. The value
                // trap planted after the call handles the mismatch.
                let diverges = matches!(
                    self.ty(*callee),
                    Ty::Fn(f) if f.ret == Ty::Never
                );
                let dest = b.temp(self.ty(expr));
                let next = b.new_block();
                b.terminate(
                    TerminatorKind::Call {
                        callee: callee_op,
                        args: arg_ops,
                        dest,
                        target: (!diverges).then_some(next),
                    },
                    expr,
                );
                b.current = next;
                Operand::Copy(dest.into())
            }
            ExprData::Bin { op, lhs, rhs } => {
                let l = self.lower_expr(b, *lhs);
                let r = self.lower_expr(b, *rhs);
                // No operator token: broken source with its own parse error.
                let Some(op) = op else {
                    return self.trap(b, expr, "syntax error: missing operator".to_owned());
                };
                let dest = b.temp(self.ty(expr));
                b.push_assign(dest, ValueExpr::BinaryOp(*op, l, r), expr);
                Operand::Copy(dest.into())
            }
            // `-x`. A literal directly underneath folds into the constant
            // (the range check already judged the SIGNED value: `-128`
            // fits `i8` even though `+128` would not, so the positive
            // magnitude must never materialize).
            ExprData::Neg { operand } => {
                let operand = *operand;
                if let ExprData::Literal(LiteralData::Int(Some(value))) = &body.exprs[operand] {
                    // The literal's own trap (out of range, no defining
                    // use) fires here — the operand is not lowered
                    // separately.
                    if let Some(messages) = self.value_traps.get(&operand).cloned() {
                        return self.trap(b, operand, messages);
                    }
                    return match self.ty(expr) {
                        // The range check already judged the SIGNED value, so
                        // the negated result fits by construction; an
                        // unrepresentable leftover is value-trapped upstream
                        // and the placeholder never observed.
                        Ty::Int(kind) => hir::IntValue::from_literal(kind, *value, true)
                            .map(|iv| Operand::Const(Const::Int(iv)))
                            .unwrap_or(Operand::Const(Const::Unit)),
                        // Diagnosed and trapped by the wrapper.
                        _ => Operand::Const(Const::Unit),
                    };
                }
                let op = self.lower_expr(b, operand);
                match self.ty(expr) {
                    Ty::Int(_) => {
                        let dest = b.temp(self.ty(expr));
                        b.push_assign(dest, ValueExpr::UnaryNeg(op), expr);
                        Operand::Copy(dest.into())
                    }
                    // Not an integer (diagnosed upstream): never observed.
                    _ => Operand::Const(Const::Unit),
                }
            }
            ExprData::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let discr = self.lower_expr(b, *condition);
                let dest = b.temp(self.ty(expr));
                let then_block = b.new_block();
                let else_block = b.new_block();
                b.terminate(
                    TerminatorKind::SwitchBool {
                        discr,
                        then_block,
                        else_block,
                    },
                    expr,
                );

                b.current = then_block;
                let then_op = self.lower_expr(b, *then_branch);
                b.push_assign(dest, ValueExpr::Use(then_op), *then_branch);
                let join = b.new_block();
                b.terminate(TerminatorKind::Goto { target: join }, expr);

                b.current = else_block;
                match else_branch {
                    Some(els) => {
                        let else_op = self.lower_expr(b, *els);
                        b.push_assign(dest, ValueExpr::Use(else_op), *els);
                    }
                    // No `else`: the false edge produces `()`.
                    None => b.push_assign(dest, ValueExpr::Use(Operand::Const(Const::Unit)), expr),
                }
                b.terminate(TerminatorKind::Goto { target: join }, expr);
                b.current = join;
                Operand::Copy(dest.into())
            }
            // A nested block opens a storage scope; the body's own block
            // is the frame and opens none: its exit is `Return`, which
            // `mir::loans` treats as the storage end of every local.
            ExprData::Block { stmts, tail } => {
                let nested = expr != b.body_expr;
                if nested {
                    b.scopes.push((Scope::Block, Vec::new()));
                }
                for (index, stmt) in stmts.iter().enumerate() {
                    let span = match stmt {
                        // A deferred `let mut x;` has no value to blame;
                        // its block stands in.
                        Stmt::Let { init, .. } => init.unwrap_or(expr),
                        Stmt::Assign { target, .. } => *target,
                        Stmt::Expr(e) => *e,
                    };
                    self.stmt_trap(b, expr, index, span);
                    match stmt {
                        Stmt::Let { pat, init, .. } => {
                            // A deferred `let mut x;` declares its local
                            // and writes nothing: a read of the unassigned
                            // slot traps (M21).
                            let Some(init) = *init else {
                                if let PatData::Bind(binding) = &self.body.pats[*pat] {
                                    self.alloc_binding_local(b, *binding);
                                }
                                continue;
                            };
                            let init_op = self.lower_expr(b, init);
                            match &self.body.pats[*pat] {
                                // The common case, unchanged: one local,
                                // one assignment.
                                PatData::Bind(binding) => {
                                    let local = self.alloc_binding_local(b, *binding);
                                    b.push_assign(local, ValueExpr::Use(init_op), init);
                                }
                                // `_`: evaluated for effects only, nothing
                                // to bind.
                                PatData::Wildcard | PatData::Missing => {}
                                // A destructuring pattern: stash the
                                // initializer's value in a synthetic local,
                                // then destructure out of it — the reads
                                // need an addressable operand to project
                                // from.
                                PatData::Record { .. }
                                | PatData::Newtype { .. }
                                | PatData::Array { .. }
                                | PatData::Variant { .. }
                                | PatData::Char(_)
                                | PatData::Int { .. } => {
                                    let local = self.operand_local(b, init_op, init);
                                    let val = PatVal::Owned(Box::new(ValueExpr::Use(
                                        Operand::Copy(local.into()),
                                    )));
                                    self.bind_pat(b, *pat, val, init);
                                }
                            }
                        }
                        Stmt::Assign { target, value } => {
                            let value_op = self.lower_expr(b, *value);
                            self.lower_assign_target(b, *target, *value, value_op);
                        }
                        Stmt::Expr(e) => {
                            // Lowered for its effects; the value is dropped.
                            self.lower_expr(b, *e);
                        }
                    }
                }
                self.stmt_trap(b, expr, stmts.len(), tail.unwrap_or(expr));
                let value = match tail {
                    Some(tail) => self.lower_expr(b, *tail),
                    None => Operand::Const(Const::Unit),
                };
                if nested {
                    b.close_scope(expr);
                }
                value
            }
            // A compile-time unit of its own: the inner block lowers to a
            // separate zero-parameter body (like a `fn` literal's), and the
            // operand references it — the machine forces that body at
            // compile time and memoizes the value per run. Not initializer
            // context inside: a `const` block is a const context under
            // every execution, so const violations in it trap
            // unconditionally.
            ExprData::ConstBlock { body: inner } => {
                let saved = std::mem::replace(&mut self.initializer_context, false);
                let body_id = self.lower_fn(&[], *inner, self.ty(expr));
                self.initializer_context = saved;
                self.const_blocks.push((expr, body_id));
                Operand::Const(Const::ConstBlock(body_id))
            }
            // A record literal lowers to an `Aggregate`. Field initializers
            // are lowered in *source* order (so calls, mutation, etc. happen
            // in the order the program writes them), collected by name, then
            // reassembled into the operand list in the type's canonical
            // (sorted) order — the same order `Ty::Record` uses, which is
            // what `ValueExpr::Field`'s index refers to. A field the literal
            // doesn't actually supply (missing-field diagnostic, already a
            // pending value trap) or one the type doesn't want (extra-field
            // diagnostic, likewise) gets a harmless placeholder: the whole
            // expression is about to be trapped by the `lower_expr` wrapper,
            // so the aggregate itself is never observed.
            ExprData::RecordLit { fields } => {
                let mut by_name: Vec<(String, Operand)> = Vec::new();
                for field in fields {
                    let op = self.lower_expr(b, field.value);
                    if !by_name.iter().any(|(n, _)| n == &field.name) {
                        by_name.push((field.name.clone(), op));
                    }
                }
                let field_names: Vec<String> = match self.ty(expr) {
                    Ty::Record(rec) => rec.fields.iter().map(|(name, _)| name.clone()).collect(),
                    // The literal didn't conclude a record type (a plain
                    // type mismatch elsewhere already traps this value) —
                    // any deterministic order keeps lowering total.
                    _ => {
                        let mut names: Vec<String> =
                            by_name.iter().map(|(name, _)| name.clone()).collect();
                        names.sort();
                        names
                    }
                };
                let ops = field_names
                    .iter()
                    .map(|name| {
                        by_name
                            .iter()
                            .find(|(n, _)| n == name)
                            .map(|(_, op)| op.clone())
                            .unwrap_or(Operand::Const(Const::Unit))
                    })
                    .collect();
                let dest = b.temp(self.ty(expr));
                b.push_assign(
                    dest,
                    ValueExpr::Aggregate {
                        kind: AggregateKind::Record(field_names),
                        ops,
                    },
                    expr,
                );
                Operand::Copy(dest.into())
            }
            // `receiver.field` lowers to a positional projection: the
            // receiver's record type is already resolved by inference, so
            // the field name becomes an index into its sorted field list.
            ExprData::Field { receiver, name, .. } => {
                // No field name at all (`a.`): the parse error covers it,
                // same invented-but-generic wording as a missing operand.
                if name.is_empty() {
                    return self.trap(b, expr, "syntax error: missing field name".to_owned());
                }
                // A place-shaped chain (`p.x`, `b.*.x`, `p.a.b`) reads
                // through ONE projection — see `lower_place_read`.
                if let Some(op) = self.lower_place_read(b, expr) {
                    return op;
                }
                // A turbofish here is refused, but its const arguments are
                // code: each error inside has its trap.
                self.lower_link_args(b, [expr]);
                let base = self.lower_expr(b, *receiver);
                match self.field_index(*receiver, name) {
                    Some(index) => {
                        let dest = b.temp(self.ty(expr));
                        b.push_assign(dest, ValueExpr::Field { base, index }, expr);
                        Operand::Copy(dest.into())
                    }
                    // No such field, or not a (known) record at all:
                    // `NoSuchField`/`FieldOnUnknownType` already seeded a
                    // value trap, or the receiver diverges or was itself
                    // already trapped — either way this operand is never
                    // observed.
                    None => Operand::Const(Const::Unit),
                }
            }
            // `[e1, e2, e3]`: elements evaluate in source order (their
            // effects follow the written program), then assemble.
            ExprData::ArrayLit { elements } => {
                let ops: Vec<Operand> = elements
                    .iter()
                    .map(|&element| self.lower_expr(b, element))
                    .collect();
                let dest = b.temp(self.ty(expr));
                b.push_assign(
                    dest,
                    ValueExpr::Aggregate {
                        kind: AggregateKind::Array,
                        ops,
                    },
                    expr,
                );
                Operand::Copy(dest.into())
            }
            // `[e; N]`: the element evaluates once, the count operand is a
            // compile-time value by checking (a broken count is a pending
            // value trap on the count expression and fires during its
            // lowering here).
            ExprData::ArrayRepeat { element, count } => {
                let elem = self.lower_expr(b, *element);
                let count = self.lower_expr(b, *count);
                let dest = b.temp(self.ty(expr));
                b.push_assign(dest, ValueExpr::Repeat { elem, count }, expr);
                Operand::Copy(dest.into())
            }
            // `a[i]`: base and index evaluate, then the element is read
            // through the prelude's `index` (see `Self::index_call`). A
            // diagnosed base (not an array / unknown type) or a
            // compile-time OOB is a pending value trap on this expression;
            // the placeholder is never observed.
            //
            // A place-shaped chain (`a[i]`, `b.*[i]`, `m[0][1]`) reads
            // through ONE projection — see `lower_place_read`.
            ExprData::Index { base, index } => {
                if let Some(op) = self.lower_place_read(b, expr) {
                    return op;
                }
                let base_op = self.lower_expr(b, *base);
                let index_op = self.lower_expr(b, *index);
                // A diagnosed read (compile-time OOB, non-array base,
                // unknown type): the wrapper's value trap is the whole
                // story — the read itself must not execute, or a
                // compile-time-known OOB would fire the machine's runtime
                // bounds check (same text, but a *dynamic* error the
                // const-eval diagnostics would report a second time)
                // instead of the planted trap.
                if self.value_traps.contains_key(&expr) {
                    return Operand::Const(Const::Unit);
                }
                match self.ty(*base) {
                    // A value with no place of its own (a call's result, a
                    // literal, an item's value) is stored in a temp the
                    // prelude's `index` can borrow.
                    array @ Ty::Array { .. } if hir::index_is_a_call(self.db, self.loc.file) => {
                        let temp = b.temp(array.clone());
                        b.push_assign(temp, ValueExpr::Use(base_op), *base);
                        let base = PlaceBase::Place(temp.into());
                        let Some(step) = self.element_step(expr, array, index_op) else {
                            return Operand::Const(Const::Unit);
                        };
                        let place = self.index_call(b, step, base, false);
                        let dest = b.temp(self.ty(expr));
                        b.push_assign(dest, ValueExpr::Use(Operand::Copy(place)), expr);
                        Operand::Copy(dest.into())
                    }
                    Ty::Array { .. } => {
                        let dest = b.temp(self.ty(expr));
                        b.push_assign(
                            dest,
                            ValueExpr::Index {
                                base: base_op,
                                index: index_op,
                            },
                            expr,
                        );
                        Operand::Copy(dest.into())
                    }
                    _ => Operand::Const(Const::Unit),
                }
            }
            // `Shape::Circle` as a value (not a direct call — those are
            // intercepted in the `Call` arm). Payload-less: the enum
            // value itself, a tag with no payload. With payloads: a
            // first-class constructor function, synthesized as a tiny MIR
            // body (params → enum aggregate) so calling it through a
            // variable runs like any function value.
            // `::None` / `::Some` — the elided sigil. Inference resolved
            // it against the expected type and recorded exactly the
            // `variant_of_expr` a qualified path records, so the value is
            // built the identical way; an unresolved one is a pending
            // value trap (`ElidedVariantNoEnum`).
            ExprData::ElidedVariant { .. } => match self.infer.variant_of_expr.get(expr).cloned() {
                Some(variant) => self.variant_value_operand(b, expr, &variant),
                None => Operand::Const(Const::Unit),
            },
            ExprData::VariantPath { base, .. } => {
                // A qualified MEMBER reference (`Point::len`,
                // `Display::<Self = Foo>::fmt`): the member item's fn value.
                // A direct call of one is then an ordinary call — nothing
                // here is receiver-shaped.
                if let Some(value) = self.infer.member_value_of_expr.get(expr).cloned() {
                    return self.member_value_operand(b, expr, expr, &value.member, &value.args);
                }
                match self.infer.variant_of_expr.get(expr).cloned() {
                    Some(variant) => self.variant_value_operand(b, expr, &variant),
                    // No resolved variant. The diagnosed cases
                    // (`NoSuchVariant`, `NoVariantsOnStruct`,
                    // `VariantPathOnValue`) are pending value traps — the
                    // `lower_expr` wrapper replaces this placeholder. The
                    // silent cases trap here with their upstream
                    // diagnostic's message, mirroring `lower_name_ref`.
                    None => {
                        let name = match &body.exprs[*base] {
                            ExprData::NameRef(name) => name.clone(),
                            _ => String::new(),
                        };
                        match self.resolutions.get(*base) {
                            // Justified by the duplicate-definition
                            // diagnostics on the base name.
                            Some(Resolution::Ambiguous(_)) => {
                                self.trap(b, expr, hir::diag::defined_multiple_times(&name))
                            }
                            // An unresolved TRAIT-member reference: the
                            // CALL around it carries the precise
                            // diagnostic (`CannotInferSelf`, `NoTraitImpl`,
                            // ...) — this callee placeholder must not claim
                            // the trait's declaration is broken (it isn't).
                            Some(Resolution::TraitItem(_)) => self.trap(
                                b,
                                expr,
                                format!(
                                    "cannot resolve this member of `{name}` here \
                                     (see the reported errors)"
                                ),
                            ),
                            // A broken `type` declaration: its own
                            // diagnostics sit at the declaration site
                            // (same reconciliation as a broken annotation
                            // in `lower_name_ref`).
                            Some(_) => self.trap(
                                b,
                                expr,
                                format!(
                                    "cannot use a variant of `{name}`: \
                                     its declaration has errors"
                                ),
                            ),
                            // Justified by the unresolved-name diagnostic.
                            None => self.trap(b, expr, hir::diag::unresolved_name(&name)),
                        }
                    }
                }
            }
            // `place.&raw`. The diagnosed case (not a place) is a
            // pending value trap on this expression — the placeholder is
            // never observed. The clean cases resolve the place like a
            // field-assign target does: root local (or a temp holding a
            // `const` use's copy, or a `static`'s one allocation) plus the
            // chain's field indices.
            ExprData::AddrOf { place } => {
                self.lower_addr_of_flavored(b, expr, *place, PtrFlavor::Raw, MintAt::Now)
            }
            // A SAFE borrow lowers exactly like its raw sibling — same
            // place walk, same addressable marking, same resulting
            // `(alloc, path)` value. The region is already gone (see
            // `Self::ty`), and at runtime a borrow and a raw pointer to
            // the same place are the same machine word; what separates
            // them is `ValueExpr::Borrow`'s tag minting — the loan the
            // checker (`crate::loans`) tracks, and the node the
            // interpreter's aliasing tree creates.
            ExprData::Borrow { mutable, place } => self.lower_addr_of_flavored(
                b,
                expr,
                *place,
                PtrFlavor::Borrow { mutable: *mutable },
                at,
            ),
            // `p.*` — a read through the pointer: a place-based load,
            // `Copy` of the pointer local's place extended with a `Deref`
            // step (materialized into a temp right here, so the read
            // happens at this statement, in source order). Outside `unsafe`
            // the operation must not run at all: the trap replaces the load
            // (the receiver still evaluates for its effects), carrying the
            // squiggle's exact message.
            ExprData::Deref { receiver } => {
                let op = self.lower_expr(b, *receiver);
                if let Some(messages) = self.unsafe_traps.get(&expr).cloned() {
                    return self.trap(b, expr, messages);
                }
                match self.ty(*receiver) {
                    // Both pointer flavors read the same way — one
                    // `ProjElem::Deref`. What differs is who checked the
                    // read: `unsafe` for a raw pointer, the borrow checker
                    // (and, until it is complete, the interpreter's
                    // aliasing tree) for a safe one.
                    Ty::RawPtr { .. } | Ty::Borrow { .. } => {
                        let root = self.operand_local(b, op, *receiver);
                        let dest = b.temp(self.ty(expr));
                        b.push_assign(
                            dest,
                            ValueExpr::Use(Operand::Copy(Place {
                                local: root,
                                projection: vec![crate::ProjElem::Deref],
                            })),
                            expr,
                        );
                        Operand::Copy(dest.into())
                    }
                    // Not a pointer (`DerefNonPointer`/`FieldOnUnknownType`
                    // seeded a value trap, or the receiver diverges/was
                    // trapped): never observed.
                    _ => Operand::Const(Const::Unit),
                }
            }
            // A pure checker region: nothing to lower — the body is the
            // same runtime code (unlike a `const` block, which is a
            // compile-time body of its own).
            ExprData::Unsafe { body: inner } => self.lower_expr(b, *inner),
            // An `extern` item is exactly a signature, so there is nothing to
            // lower. Its link is what a backend imports and what the
            // interpreter asks its host for.
            ExprData::ExternItem => {
                let sig = match self.ty(expr) {
                    Ty::Fn(f) => f.clone(),
                    // Broken source; the declaration carries its own error.
                    _ => std::sync::Arc::new(hir::FnTy {
                        params: Vec::new(),
                        ret: Ty::Error,
                        safety: hir::Safety::Unsafe,
                    }),
                };
                // A provider naming no link is an error, and the item traps
                // with it.
                match hir::links::extern_link_resolution(self.db, self.item) {
                    Some(Ok(link)) => Operand::Const(Const::ExternFn(ExternFn {
                        decl: self.loc.clone(),
                        link: std::sync::Arc::new(link.clone()),
                        sig,
                    })),
                    Some(Err(problem)) => self.trap(b, expr, problem.message.clone()),
                    None => {
                        let message =
                            "internal error: an `extern` body on an item that is not `extern`";
                        self.trap(b, expr, message.to_owned())
                    }
                }
            }
            ExprData::FnLiteral {
                params,
                body: fn_body,
                ..
            } => {
                let ret_ty = match self.ty(expr) {
                    Ty::Fn(f) => f.ret.clone(),
                    _ => Ty::Error,
                };
                // A fn body is never the initializer's own const context: a
                // plain body is runtime code (no const flags outside its
                // `const` blocks), a `const fn` body is a const context
                // under every execution. The ITEM's fn literal (the root)
                // additionally declares the hidden dictionary parameters
                // of its binder's bounds.
                let with_dicts = Some(expr) == self.body.root
                    && hir::dict_param_count(self.db, self.loc.file, self.own_generics) > 0;
                let saved = std::mem::replace(&mut self.initializer_context, false);
                let body_id = self.lower_fn_inner(params, *fn_body, ret_ty, with_dicts);
                self.initializer_context = saved;
                Operand::Const(Const::Fn(body_id))
            }
            ExprData::Match { scrutinee, arms } => self.lower_match(b, expr, *scrutinee, arms),
            // The first cyclic CFGs: a header block the body re-enters (the
            // back edge), an exit block the `break` edges target. The
            // loop's value lives in a dedicated result local — every break
            // stores into it (unit for a bare `break;`) before jumping to
            // the exit. A loop with no breaks never targets the exit: like
            // the continuation after a diverging call, it stays a
            // predecessor-less block so the CFG remains total.
            ExprData::Loop { body: loop_body } => {
                let dest = b.temp(self.ty(expr));
                let header = b.new_block();
                let exit = b.new_block();
                b.terminate(TerminatorKind::Goto { target: header }, expr);
                b.current = header;
                b.loop_frames.push(LoopFrame {
                    header,
                    exit,
                    result: dest,
                    scope_depth: b.scopes.len(),
                });
                // The body's value is discarded: running off its end is the
                // back edge to the header.
                self.lower_expr(b, *loop_body);
                b.terminate(TerminatorKind::Goto { target: header }, expr);
                b.loop_frames.pop();
                b.current = exit;
                Operand::Copy(dest.into())
            }
            ExprData::Break { value } => {
                let op = match value {
                    Some(value) => self.lower_expr(b, *value),
                    // A bare `break;` carries `()` as the loop's value.
                    None => Operand::Const(Const::Unit),
                };
                // A refused exit (no loop to leave) must not leave: the
                // `lower_expr` wrapper plants the trap here.
                match b.loop_frames.last().copied() {
                    Some(frame) if !self.value_traps.contains_key(&expr) => {
                        b.push_assign(frame.result, ValueExpr::Use(op), expr);
                        // Leaving the loop ends the storage of every
                        // scope opened inside it.
                        b.push_storage_dead_from(frame.scope_depth, expr);
                        b.terminate(TerminatorKind::Goto { target: frame.exit }, expr);
                        // Code after a break is unreachable; keep lowering
                        // it into a predecessor-less block (CFG stays
                        // total), like after a diverging call.
                        b.current = b.new_block();
                        Operand::Const(Const::Unit)
                    }
                    // The placeholder is never observed.
                    _ => Operand::Const(Const::Unit),
                }
            }
            // The function-exit path, reached early: assign the return
            // place and terminate with `Return` — literally what
            // `lower_fn_inner` does with the body's tail value, so no new
            // machinery is involved. Which body that is comes out
            // structurally: `b` is one MIR body's builder and `fn`
            // literals build their own, so a `return` can only ever reach
            // the innermost of them. (A `const` block also builds its own
            // body, but a `return` inside one is refused before it gets
            // here — the pending value trap below.)
            ExprData::Return { value } => {
                let op = match value {
                    Some(value) => self.lower_expr(b, *value),
                    // A bare `return;` returns `()`.
                    None => Operand::Const(Const::Unit),
                };
                // Refused (`return` outside any fn, or reserved inside a
                // `const` block): the exit edge must NOT be emitted —
                // terminating here would push the `lower_expr` wrapper's
                // trap into the unreachable block after it, so the
                // execution that reaches this `return` would leave
                // normally instead of trapping. Fall through with the
                // operand evaluated (effects survive) and let the wrapper
                // plant the trap right here.
                if self.value_traps.contains_key(&expr) {
                    return Operand::Const(Const::Unit);
                }
                let ret = b.ret;
                b.push_assign(ret, ValueExpr::Use(op), expr);
                b.terminate(TerminatorKind::Return, expr);
                // Code after a `return` is unreachable; keep lowering it
                // into a predecessor-less block (CFG stays total), like
                // after a `break` or a diverging call.
                b.current = b.new_block();
                Operand::Const(Const::Unit)
            }
            ExprData::Continue => match b.loop_frames.last().copied() {
                Some(frame) if !self.value_traps.contains_key(&expr) => {
                    // The next iteration gets fresh storage.
                    b.push_storage_dead_from(frame.scope_depth, expr);
                    b.terminate(
                        TerminatorKind::Goto {
                            target: frame.header,
                        },
                        expr,
                    );
                    b.current = b.new_block();
                    Operand::Const(Const::Unit)
                }
                // Refused (no loop, or a trap on it): it does not leave, and
                // the wrapper plants the trap here.
                _ => Operand::Const(Const::Unit),
            },
        }
    }

    /// Lower a `match` as a decision tree: each test reads one part of the
    /// scrutinee and narrows the arms that can match, until one arm matches
    /// everything left. Every arm lowers, reached or not, and binds from
    /// the scrutinee in its own block.
    fn lower_match(
        &mut self,
        b: &mut BodyBuilder,
        expr: ExprId,
        scrutinee: ExprId,
        arms: &[MatchArm],
    ) -> Operand {
        let scrut_op = self.lower_expr(b, scrutinee);
        // Pin the scrutinee in a temp: the tests read it and every arm
        // re-reads it. Through a borrow the temp holds the POINTER, and
        // every read below goes through its deref.
        let scrut_local = self.operand_local(b, scrut_op, scrutinee);
        let scrut = PatVal::Owned(Box::new(ValueExpr::Use(Operand::Copy(scrut_local.into()))));
        let scrut_ty = self.ty(scrutinee);

        let dest = b.temp(self.ty(expr));
        let arm_blocks: Vec<BlockId> = arms.iter().map(|_| b.new_block()).collect();
        let rows: Vec<MatchRow> = arms
            .iter()
            .enumerate()
            .filter(|(_, arm)| {
                self.infer.refused_arms.is_empty() || !self.infer.refused_arms.contains(&arm.pat)
            })
            .map(|(arm, a)| MatchRow {
                pats: vec![Some(a.pat)],
                arm,
            })
            .collect();
        let refused = rows.len() < arms.len();
        let cols = vec![MatchCol {
            val: scrut.clone(),
            ty: scrut_ty,
            origin: scrutinee,
        }];
        let mut tree = MatchTree {
            expr,
            arm_blocks: &arm_blocks,
            fail: None,
        };
        self.lower_match_tree(b, rows, cols, &mut tree);
        let fail = tree.fail;
        let join = b.new_block();
        for (arm, &block) in arms.iter().zip(&arm_blocks) {
            b.current = block;
            self.lower_arm(b, arm, &scrut, dest, join, expr);
        }
        if let Some(fail) = fail {
            b.current = fail;
            // The tables are empty for correct code: skip the lookups.
            let message = if self.nonexhaustive_traps.is_empty() {
                None
            } else {
                self.nonexhaustive_traps.get(&expr).cloned()
            };
            match message {
                Some(message) => b.terminate(
                    TerminatorKind::Trap {
                        message,
                        dest,
                        target: join,
                    },
                    expr,
                ),
                // A broken-pattern match: the pending value trap (planted
                // by the `lower_expr` wrapper) is the whole story.
                None if !self.value_traps.is_empty() && self.value_traps.contains_key(&expr) => {
                    b.push_assign(dest, ValueExpr::Use(Operand::Const(Const::Unit)), expr);
                    b.terminate(TerminatorKind::Goto { target: join }, expr);
                }
                // An arm refused on a broken type (whose own diagnostic
                // sits elsewhere) is not dispatched to: a value it would
                // have matched stops here.
                None if refused => b.terminate(
                    TerminatorKind::Trap {
                        message: REFUSED_ARM.to_owned(),
                        dest,
                        target: join,
                    },
                    expr,
                ),
                // Inference found the arms exhaustive: no value gets here
                // (a variant whose payload has no values among them). Should
                // the two checks ever disagree, `Unreachable` stops the run
                // as an internal error, never as undefined behavior.
                None => b.terminate(TerminatorKind::Unreachable, expr),
            }
        }
        b.current = join;
        Operand::Copy(dest.into())
    }

    /// Emit the tests that pick an arm for `rows` (patterns over `cols`)
    /// from the current block on, ending in a jump to an arm or to the
    /// tree's fail block.
    fn lower_match_tree(
        &mut self,
        b: &mut BodyBuilder,
        rows: Vec<MatchRow>,
        cols: Vec<MatchCol>,
        tree: &mut MatchTree<'_>,
    ) {
        let target = match rows.first() {
            None => tree.fail(b),
            Some(_) if let Some(arm) = self.leaf(&rows) => tree.arm_blocks[arm],
            Some(first) => {
                let column = first.pats.iter().position(|&pat| self.tests(pat));
                let column = column.expect("a row that is no leaf tests a column");
                return self.lower_match_test(b, rows, cols, column, tree);
            }
        };
        b.terminate(TerminatorKind::Goto { target }, tree.expr);
    }

    /// The block that handles `rows`: the fail block when there are none,
    /// the first row's arm when that row tests nothing more, else a new
    /// block holding the tests.
    fn match_target(
        &mut self,
        b: &mut BodyBuilder,
        rows: Vec<MatchRow>,
        cols: Vec<MatchCol>,
        tree: &mut MatchTree<'_>,
    ) -> BlockId {
        match rows.first() {
            None => tree.fail(b),
            Some(_) if let Some(arm) = self.leaf(&rows) => tree.arm_blocks[arm],
            Some(_) => {
                let block = b.new_block();
                let resume = std::mem::replace(&mut b.current, block);
                self.lower_match_tree(b, rows, cols, tree);
                b.current = resume;
                block
            }
        }
    }

    /// The arm of the first row, when that row tests nothing more: every
    /// value left reaches it.
    fn leaf(&self, rows: &[MatchRow]) -> Option<usize> {
        let first = rows.first()?;
        (!first.pats.iter().any(|&pat| self.tests(pat))).then_some(first.arm)
    }

    /// Test column `column`, which the first row's pattern looks inside.
    fn lower_match_test(
        &mut self,
        b: &mut BodyBuilder,
        rows: Vec<MatchRow>,
        cols: Vec<MatchCol>,
        column: usize,
        tree: &mut MatchTree<'_>,
    ) {
        let col = cols[column].clone();
        let (open, shape) = self.open_pat_val(b, col.val, &col.ty, col.origin, true);
        let variants = match &shape {
            Ty::Named(named) => hir::enum_variants(self.db, named.decl.to_id(self.db)).as_ref(),
            _ => None,
        };
        match &shape {
            Ty::Named(named) if let Some(variants) = variants => {
                let count = variants.len();
                let mut heads: Vec<u32> = Vec::new();
                for row in &rows {
                    if let Some(pat) = row.pats[column]
                        && let Some(variant) = self.infer.variant_of_pat.get(pat)
                        && !heads.contains(&variant.index)
                    {
                        heads.push(variant.index);
                    }
                }
                let discr = Self::read_open(&open);
                let mut switch_arms = Vec::new();
                for &index in &heads {
                    let (rows, cols) =
                        self.specialize(&rows, &cols, column, (&open, &shape), Some(index));
                    let target = self.match_target(b, rows, cols, tree);
                    switch_arms.push((index, target));
                }
                let (rest, rest_cols) = self.default_rows(&rows, &cols, column);
                let otherwise = if heads.len() == count && rest.is_empty() {
                    tree.fail(b)
                } else {
                    self.match_target(b, rest, rest_cols, tree)
                };
                b.terminate(
                    TerminatorKind::SwitchVariant {
                        discr,
                        decl: named.decl.clone(),
                        arms: switch_arms,
                        otherwise,
                    },
                    open.origin(tree.expr),
                );
            }
            Ty::Char | Ty::Int(_) => {
                let mut heads: Vec<Const> = Vec::new();
                for row in &rows {
                    if let Some(pat) = row.pats[column]
                        && self.tests(Some(pat))
                    {
                        let value = self.literal_const(pat);
                        if !heads.contains(&value) {
                            heads.push(value);
                        }
                    }
                }
                // Literal parts dispatch by TESTING, not by table lookup:
                // a scalar's arms are not dense at any width, so a switch
                // would be a table of holes. One `==` per value, in arm
                // order, each falling through to the next.
                let (rest, rest_cols) = self.default_rows(&rows, &cols, column);
                // A value whose test would land on the same arm as no test
                // at all (an arm after a `_`) needs none.
                let otherwise = self.leaf(&rest);
                let tests: Vec<_> = heads
                    .into_iter()
                    .map(|value| {
                        let spec = self.specialize_literal(&rows, &cols, column, &value);
                        (value, spec)
                    })
                    .filter(|(_, (spec, _))| otherwise.is_none() || self.leaf(spec) != otherwise)
                    .collect();
                let discr = Self::read_open(&open);
                let origin = open.origin(tree.expr);
                if tests.is_empty() {
                    return self.lower_match_tree(b, rest, rest_cols, tree);
                }
                let count = tests.len();
                let mut rest = Some((rest, rest_cols));
                for (i, (value, (spec, spec_cols))) in tests.into_iter().enumerate() {
                    let then_block = self.match_target(b, spec, spec_cols, tree);
                    let test = b.temp(Ty::Bool);
                    b.push_assign(
                        test,
                        ValueExpr::BinaryOp(BinOp::Eq, discr.clone(), Operand::Const(value)),
                        origin,
                    );
                    let else_block = if i + 1 == count {
                        let (rest, rest_cols) = rest.take().expect("one last test");
                        self.match_target(b, rest, rest_cols, tree)
                    } else {
                        b.new_block()
                    };
                    b.terminate(
                        TerminatorKind::SwitchBool {
                            discr: Operand::Copy(test.into()),
                            then_block,
                            else_block,
                        },
                        tree.expr,
                    );
                    b.current = else_block;
                }
            }
            // One shape only: nothing to test, just look inside.
            _ => {
                let (rows, cols) = self.specialize(&rows, &cols, column, (&open, &shape), None);
                self.lower_match_tree(b, rows, cols, tree);
            }
        }
    }

    /// The rows that match a value whose part at `column` has the shape
    /// `variant` names (`None`: its only shape), that part's sub-patterns
    /// spliced in its place.
    fn specialize(
        &self,
        rows: &[MatchRow],
        cols: &[MatchCol],
        column: usize,
        (open, shape): (&OpenVal, &Ty),
        variant: Option<u32>,
    ) -> (Vec<MatchRow>, Vec<MatchCol>) {
        let origin = cols[column].origin;
        let parts = self.pat_parts(open, shape, variant, origin);
        let arity = parts.len();
        let rows = rows
            .iter()
            .filter_map(|row| {
                let subs: Vec<Option<PatId>> = match row.pats[column] {
                    Some(pat) if self.tests(Some(pat)) => {
                        if let PatData::Variant { .. } = self.body.pats[pat]
                            && Some(self.infer.variant_of_pat.get(pat)?.index) != variant
                        {
                            return None;
                        }
                        match &self.body.pats[pat] {
                            PatData::Record { .. } => (self.infer.record_pat_slots.get(pat))
                                .expect("a record pattern in a dispatched arm was checked against a record")
                                .clone(),
                            _ => self.body.children(pat).map(Some).collect(),
                        }
                    }
                    _ => vec![None; arity],
                };
                let mut pats = row.pats.clone();
                pats.splice(column..=column, subs);
                Some(MatchRow { pats, arm: row.arm })
            })
            .collect();
        let mut cols = cols.to_vec();
        cols.splice(column..=column, parts);
        (rows, cols)
    }

    /// The rows whose pattern at `column` matches anything, the column
    /// dropped.
    fn default_rows(
        &self,
        rows: &[MatchRow],
        cols: &[MatchCol],
        column: usize,
    ) -> (Vec<MatchRow>, Vec<MatchCol>) {
        let rows = rows
            .iter()
            .filter(|row| !self.tests(row.pats[column]))
            .map(|row| {
                let mut pats = row.pats.clone();
                pats.remove(column);
                MatchRow { pats, arm: row.arm }
            })
            .collect();
        let mut cols = cols.to_vec();
        cols.remove(column);
        (rows, cols)
    }

    /// The rows that match a scalar part equal to `value`, the part
    /// dropped.
    fn specialize_literal(
        &self,
        rows: &[MatchRow],
        cols: &[MatchCol],
        column: usize,
        value: &Const,
    ) -> (Vec<MatchRow>, Vec<MatchCol>) {
        let rows = rows
            .iter()
            .filter(|row| match row.pats[column] {
                Some(pat) if self.tests(Some(pat)) => self.literal_const(pat) == *value,
                _ => true,
            })
            .map(|row| {
                let mut pats = row.pats.clone();
                pats.remove(column);
                MatchRow { pats, arm: row.arm }
            })
            .collect();
        let mut cols = cols.to_vec();
        cols.remove(column);
        (rows, cols)
    }

    /// Whether `pat` looks inside the value it meets: everything but `_`
    /// and a binder.
    // TODO(#255): build the tree over hir's deconstructed rows.
    fn tests(&self, pat: Option<PatId>) -> bool {
        pat.is_some_and(|pat| {
            !matches!(
                self.body.pats[pat],
                PatData::Missing | PatData::Wildcard | PatData::Bind(_)
            )
        })
    }

    /// The constant a literal pattern tests for: for an integer, the width
    /// comes from the value it meets. Inference refuses an arm whose
    /// literal is no valid constant, so a dispatched arm always has one.
    fn literal_const(&self, pat: PatId) -> Const {
        let mut ty = self.infer.type_of_pat.get(pat);
        while let Some(Ty::Borrow { referent, .. }) = ty {
            ty = Some(referent);
        }
        let value = match (&self.body.pats[pat], ty) {
            (PatData::Char(c), Some(Ty::Char)) => Some(Const::Char(*c)),
            (PatData::Int { value, negative }, Some(&Ty::Int(kind))) => value
                .and_then(|value| hir::IntValue::from_literal(kind, value, *negative))
                .map(Const::Int),
            _ => None,
        };
        value.expect("a literal pattern in a dispatched arm has a valid constant")
    }

    /// Lower one arm of the `match` described by `head` into the current
    /// block: the binders and the body share a storage scope, the value
    /// goes to `dest`, then the edge to `join`.
    fn lower_arm(
        &mut self,
        b: &mut BodyBuilder,
        arm: &MatchArm,
        scrut: &PatVal,
        dest: LocalId,
        join: BlockId,
        expr: ExprId,
    ) {
        b.scopes.push((Scope::Arm, Vec::new()));
        if !self.arm_traps.is_empty()
            && let Some(messages) = self.arm_traps.get(&arm.pat).cloned()
        {
            self.trap(b, arm.body, messages);
        }
        self.bind_pat(b, arm.pat, scrut.clone(), arm.body);
        let value = self.lower_expr(b, arm.body);
        b.close_scope(arm.body);
        b.push_assign(dest, ValueExpr::Use(value), arm.body);
        b.terminate(TerminatorKind::Goto { target: join }, expr);
    }

    /// `val`, of type `ty`, opened for a pattern that looks inside it:
    /// through every borrow (M13), to the value behind them. Returns the
    /// opened value and its type.
    fn open_pat_val(
        &mut self,
        b: &mut BodyBuilder,
        val: PatVal,
        ty: &Ty,
        origin: ExprId,
        test_only: bool,
    ) -> (OpenVal, Ty) {
        let (mut open, mut shape) = match val {
            // A part of a borrowed value is typed as a borrow of the part,
            // but its place holds the part itself.
            PatVal::Borrowed {
                place,
                mutable,
                origin,
                owner,
            } => {
                let held = match ty {
                    Ty::Borrow { referent, .. } => referent.as_ref().clone(),
                    other => other.clone(),
                };
                let place = self.short_place(b, place, mutable, &held, origin);
                (
                    OpenVal::Borrowed {
                        place,
                        mutable,
                        origin,
                        owner,
                    },
                    held,
                )
            }
            PatVal::Owned(value) => {
                let op = self.owned_operand(b, *value, ty, origin, test_only);
                (OpenVal::Owned(op), ty.clone())
            }
        };
        while let Ty::Borrow {
            mutable, referent, ..
        } = &shape
        {
            // A pointer held here: follow it.
            let op = Self::read_open(&open);
            let local = match op {
                Operand::Copy(place) if place.projection.is_empty() => place.local,
                op => {
                    let temp = b.temp(shape.erase_regions());
                    b.push_assign(temp, ValueExpr::Use(op), origin);
                    temp
                }
            };
            let outer = match &open {
                OpenVal::Borrowed { mutable, .. } => *mutable,
                OpenVal::Owned(_) => true,
            };
            open = OpenVal::Borrowed {
                place: Place {
                    local,
                    projection: vec![crate::ProjElem::Deref],
                },
                mutable: *mutable && outer,
                origin,
                owner: None,
            };
            shape = referent.as_ref().clone();
        }
        (open, shape)
    }

    /// An owned value as an operand, read into a temp of type `ty` when it
    /// is a part of another value; a [`LocalData::test_only`] one when the
    /// decision tree reads it only to test it.
    fn owned_operand(
        &mut self,
        b: &mut BodyBuilder,
        value: ValueExpr,
        ty: &Ty,
        origin: ExprId,
        test_only: bool,
    ) -> Operand {
        match value {
            ValueExpr::Use(op) => op,
            value => {
                let temp = b.temp(ty.erase_regions());
                b.locals[temp].test_only = test_only;
                b.push_assign(temp, value, origin);
                Operand::Copy(temp.into())
            }
        }
    }

    /// `place`, holding a `held`, rooted at a pointer's deref with no
    /// projection after it: the backends read through a pointer only so,
    /// and never project into an enum's payload from a place. A deeper
    /// place is borrowed into a pointer of its own first.
    fn short_place(
        &mut self,
        b: &mut BodyBuilder,
        place: Place,
        mutable: bool,
        held: &Ty,
        origin: ExprId,
    ) -> Place {
        if place.projection.len() <= 1 {
            return place;
        }
        let pointer = b.temp(Ty::borrow(
            mutable,
            hir::Region::Erased,
            held.erase_regions(),
        ));
        b.locals[pointer].points_into = Some(place.clone());
        b.push_assign(pointer, ValueExpr::Borrow { mutable, place }, origin);
        Place {
            local: pointer,
            projection: vec![crate::ProjElem::Deref],
        }
    }

    /// The opened value itself, as an operand for a test. Through a borrow
    /// it is a READ THROUGH THE BORROW, so the interpreter's aliasing tree
    /// sees the access and a scrutinee that was invalidated is caught at
    /// the test, before any arm runs.
    fn read_open(open: &OpenVal) -> Operand {
        match open {
            OpenVal::Owned(op) => op.clone(),
            OpenVal::Borrowed { place, .. } => Operand::Copy(place.clone()),
        }
    }

    /// The parts of an opened value of type `shape` that its pattern's
    /// sub-patterns meet: the payloads of `variant`, an array's elements,
    /// a newtype's underlying value.
    fn pat_parts(
        &self,
        open: &OpenVal,
        shape: &Ty,
        variant: Option<u32>,
        origin: ExprId,
    ) -> Vec<MatchCol> {
        enum Step {
            Field(u32),
            Index(usize),
            Same,
        }
        // The struct `shape` is the record of, if any; its fields'
        // `shared mut` flags come from it.
        let owner = match open {
            OpenVal::Borrowed { owner, .. } => owner.as_ref(),
            OpenVal::Owned(_) => None,
        };
        let parts: Vec<(Step, Ty)> = match (shape, variant) {
            (Ty::Named(hir::NamedTy { decl, args, .. }), Some(index)) => {
                hir::variant_payload_tys(self.db, decl, args, index)
                    .into_iter()
                    .enumerate()
                    .map(|(i, ty)| (Step::Field(i as u32), ty))
                    .collect()
            }
            (Ty::Record(rec), None) => (rec.fields.iter().enumerate())
                .map(|(i, (_, ty))| (Step::Field(i as u32), ty.clone()))
                .collect(),
            (
                Ty::Array {
                    elem,
                    len: hir::ConstArgValue::Int(n),
                },
                None,
            ) => (0..*n as usize)
                .map(|i| (Step::Index(i), elem.as_ref().clone()))
                .collect(),
            (Ty::Named(named), None) => {
                let underlying = hir::type_underlying_for(self.db, named).unwrap_or(Ty::Error);
                vec![(Step::Same, underlying)]
            }
            _ => Vec::new(),
        };
        parts
            .into_iter()
            .map(|(step, ty)| match open {
                OpenVal::Owned(op) => {
                    let value = match step {
                        Step::Field(index) => ValueExpr::Field {
                            base: op.clone(),
                            index,
                        },
                        Step::Index(index) => ValueExpr::Index {
                            base: op.clone(),
                            index: Operand::Const(usize_const(index)),
                        },
                        Step::Same => ValueExpr::Use(op.clone()),
                    };
                    MatchCol {
                        val: PatVal::Owned(Box::new(value)),
                        ty,
                        origin,
                    }
                }
                OpenVal::Borrowed {
                    place,
                    mutable,
                    origin,
                    ..
                } => {
                    let mut place = place.clone();
                    let mut next_owner = None;
                    match step {
                        Step::Field(index) => place.projection.push(crate::ProjElem::Field {
                            index,
                            shared_mut: owner.is_some_and(|named| {
                                hir::is_shared_mut_field(self.db, named, index)
                            }),
                        }),
                        Step::Index(index) => place
                            .projection
                            .push(crate::ProjElem::Index(Operand::Const(usize_const(index)))),
                        Step::Same => {
                            if let Ty::Named(named) = shape {
                                next_owner = Some(named.clone());
                            }
                        }
                    }
                    MatchCol {
                        val: PatVal::Borrowed {
                            place,
                            mutable: *mutable,
                            origin: *origin,
                            owner: next_owner,
                        },
                        ty: Ty::borrow(*mutable, hir::Region::Erased, ty),
                        origin: *origin,
                    }
                }
            })
            .collect()
    }

    /// Bind every name `pat` introduces from `val`, the value it meets. A
    /// binder takes an owned value as is, and a borrowed one as a borrow
    /// of its place. Nothing is tested: a `match` tested before it got here,
    /// and a `let`/parameter pattern that could fail to match traps before
    /// its `let` or `fn` starts.
    fn bind_pat(&mut self, b: &mut BodyBuilder, pat: PatId, val: PatVal, origin: ExprId) {
        let data = self.body.pats[pat].clone();
        if let PatData::Bind(binding) = data {
            let local = self.alloc_binding_local(b, binding);
            let value = Self::bind_value(val);
            b.push_assign(local, value, origin);
            return;
        }
        // Nothing to bind, nothing to read.
        if !self.body.pat_binds(pat) {
            return;
        }
        let ty = (self.infer.type_of_pat.get(pat).cloned()).unwrap_or(Ty::Error);
        let (open, shape) = self.open_pat_val(b, val, &ty, origin, false);
        if let PatData::Record { fields, .. } = &data {
            let slots = self.infer.record_pat_slots.get(pat).cloned();
            let parts = match &slots {
                Some(_) => self.pat_parts(&open, &shape, None, origin),
                None => Vec::new(),
            };
            for (slot, part) in slots.iter().flatten().zip(&parts) {
                if let Some(sub) = slot {
                    self.bind_pat(b, *sub, part.val.clone(), origin);
                }
            }
            // A field the type lacks, or a pattern inference refused
            // (already diagnosed): a placeholder keeps each local
            // initialized and lowering total.
            for f in fields {
                if !slots.iter().flatten().any(|slot| *slot == Some(f.pat)) {
                    self.bind_placeholders(b, f.pat, origin);
                }
            }
            return;
        }
        let variant = match &data {
            PatData::Variant { .. } => match self.infer.variant_of_pat.get(pat) {
                Some(variant) => Some(variant.index),
                None => return self.bind_placeholders(b, pat, origin),
            },
            _ => None,
        };
        let parts = self.pat_parts(&open, &shape, variant, origin);
        let subs: Vec<PatId> = self.body.children(pat).collect();
        for (index, &sub) in subs.iter().enumerate() {
            match parts.get(index) {
                Some(part) => self.bind_pat(b, sub, part.val.clone(), origin),
                // A shape error (already trapped): a placeholder keeps each
                // local initialized and lowering total.
                None => self.bind_placeholders(b, sub, origin),
            }
        }
    }

    /// Initialize every binder of `pat` with a placeholder: its shape is
    /// an error already trapped on, and lowering stays total.
    fn bind_placeholders(&mut self, b: &mut BodyBuilder, pat: PatId, origin: ExprId) {
        for binding in self.body.pat_bindings(pat) {
            let local = self.alloc_binding_local(b, binding);
            b.push_assign(local, ValueExpr::Use(Operand::Const(Const::Unit)), origin);
        }
    }

    /// What a binder meeting `val` is assigned.
    fn bind_value(val: PatVal) -> ValueExpr {
        match val {
            PatVal::Owned(value) => *value,
            PatVal::Borrowed { place, mutable, .. } => ValueExpr::Borrow { mutable, place },
        }
    }

    /// Allocate (and register) the MIR local for a user binding — `let`s
    /// and pattern bindings share the shape.
    fn alloc_binding_local(&mut self, b: &mut BodyBuilder, binding: BindingId) -> LocalId {
        let data = &self.body.bindings[binding];
        let local = b.alloc_local(LocalData {
            ty: self
                .infer
                .type_of_binding
                .get(binding)
                .cloned()
                .unwrap_or(Ty::Error),
            name: data.written_name().map(str::to_owned),
            binding: Some(binding),
            addressable: false,
            read_only: (!data.mutable).then_some(crate::ReadOnly::Binding),
            test_only: false,
            points_into: None,
        });
        b.local_for_binding.insert(binding, local);
        b.declare(local);
        local
    }

    /// Allocate the MIR local(s) for one `let`/parameter pattern's value —
    /// a parameter's counterpart of a `let`'s [`Stmt::Let`] lowering (see
    /// `ExprData::Block`'s arm above). A bare name is exactly the ordinary
    /// single local, no extra indirection; any other pattern
    /// additionally allocates one synthetic "whole value" local (this is
    /// the parameter's own slot — what callers' arguments line up against)
    /// and destructures every binding it introduces out of it.
    fn alloc_pat_slot_local(&mut self, b: &mut BodyBuilder, pat: PatId, origin: ExprId) -> LocalId {
        match &self.body.pats[pat] {
            PatData::Bind(binding) => self.alloc_binding_local(b, *binding),
            PatData::Record { .. }
            | PatData::Newtype { .. }
            | PatData::Array { .. }
            | PatData::Variant { .. }
            | PatData::Char(_)
            | PatData::Int { .. } => {
                let ty = self
                    .infer
                    .type_of_pat
                    .get(pat)
                    .cloned()
                    .unwrap_or(Ty::Error);
                let local = b.alloc_local(LocalData {
                    ty,
                    name: None,
                    binding: None,
                    addressable: false,
                    read_only: None,
                    test_only: false,
                    points_into: None,
                });
                let val = PatVal::Owned(Box::new(ValueExpr::Use(Operand::Copy(local.into()))));
                self.bind_pat(b, pat, val, origin);
                local
            }
            // `_` binds nothing but needs a slot so callers' argument lists
            // line up positionally.
            PatData::Wildcard | PatData::Missing => {
                let ty = self
                    .infer
                    .type_of_pat
                    .get(pat)
                    .cloned()
                    .unwrap_or(Ty::Error);
                b.alloc_local(LocalData {
                    ty,
                    name: None,
                    binding: None,
                    addressable: false,
                    read_only: None,
                    test_only: false,
                    points_into: None,
                })
            }
        }
    }

    fn lower_name_ref(&mut self, b: &mut BodyBuilder, expr: ExprId, name: &str) -> Operand {
        match self.resolutions.get(expr) {
            Some(Resolution::Local(_)) => match self.lower_place_read(b, expr) {
                Some(op) => op,
                // A local of an enclosing function: a capture. The MIR
                // diagnostic *is* the upstream diagnostic the trap borrows.
                None => {
                    let diag = MirDiagnostic::UnsupportedCapture {
                        expr,
                        name: name.to_owned(),
                    };
                    let message = diag.message();
                    self.diagnostics.push(diag);
                    self.trap(b, expr, message)
                }
            },
            Some(Resolution::Item(loc)) => {
                let target = loc.to_id(self.db);
                let sig = hir::signature(self.db, target);
                if sig.contains_error() {
                    // The use-site needs-annotation diagnostic is this
                    // mention's value trap, planted by the `lower_expr`
                    // wrapper; the placeholder is never observed. A
                    // written-but-broken annotation is justified by its
                    // def-site diagnostics.
                    if hir::ty::signature_needs_annotation(self.db, target) {
                        return Operand::Const(Const::Unit);
                    }
                    let message = format!("cannot use `{name}`: its type annotation has errors");
                    return self.trap(b, expr, message);
                }
                Operand::Const(Const::Item(loc.clone()))
            }
            // A const param's value materializes per instantiation: the
            // operand resolves against the executing frame's instance
            // (`FnValue.const_args`) — TR06's substitution model. Lowering
            // converts the binder index to the dense const-only index the
            // operand uses.
            Some(Resolution::ConstParam(index)) => {
                Operand::Const(Const::ConstParam(self.const_param_index(*index)))
            }
            // A type has no value to read. Construction heads never get
            // here (the `Call` arm intercepts them); every other read is
            // justified by the type-not-a-value diagnostic, whose message
            // this trap re-renders (kept total even if the seeding ever
            // drifts).
            Some(Resolution::TypeItem(_)) => {
                let message = InferenceDiagnostic::TypeNotValue {
                    expr,
                    name: name.to_owned(),
                }
                .message();
                self.trap(b, expr, message)
            }
            // Same for a trait name (traits are not values either).
            Some(Resolution::TraitItem(_)) => {
                let message = InferenceDiagnostic::TraitNotValue {
                    expr,
                    name: name.to_owned(),
                }
                .message();
                self.trap(b, expr, message)
            }
            // Justified by the duplicate-definition diagnostics.
            Some(Resolution::Ambiguous(_)) => {
                self.trap(b, expr, hir::diag::defined_multiple_times(name))
            }
            Some(Resolution::Builtin(builtin)) => Operand::Const(Const::Builtin(*builtin)),
            // Justified by the unresolved-name diagnostic.
            None => self.trap(b, expr, hir::diag::unresolved_name(name)),
        }
    }

    /// Lower an assignment's LHS: writes `value_op` into the target's place
    /// instead of reading it. The only real writes are to a `mut` local
    /// that already has a slot in this body — the same local a `let`
    /// allocated, so the assignment reuses it rather than minting a new
    /// one — and through a chain of field projections rooted at one (see
    /// [`Self::lower_field_assign_target`]). Every other case traps instead
    /// of silently dropping the RHS's effects, always with the message of a
    /// diagnostic already reported on the target: inference's assignment
    /// enforcement (immutable binding, item, builtin), the capture
    /// diagnostic (same as the read path), name resolution
    /// (unresolved/ambiguous), a parse error (missing target), or syntax
    /// validation (a non-place target).
    fn lower_assign_target(
        &mut self,
        b: &mut BodyBuilder,
        target: ExprId,
        value: ExprId,
        value_op: Operand,
    ) {
        // Place-chain targets — field/element chains, and stores through a
        // raw pointer (`p.* = v;`, `p.*.x = v;`, `p.*[i] = v;`): one walk
        // handles them all, a rejected target included.
        if let ExprData::Field { .. } | ExprData::Index { .. } | ExprData::Deref { .. } =
            &self.body.exprs[target]
        {
            self.lower_field_assign_target(b, target, value, value_op);
            return;
        }
        // A target inference rejected: trap with the squiggle's exact text.
        if let Some(messages) = self.assign_traps.get(&target).cloned() {
            self.trap(b, target, messages);
            return;
        }
        if let ExprData::NameRef(name) = &self.body.exprs[target] {
            match self.resolutions.get(target) {
                Some(Resolution::Local(binding)) => match b.local_for_binding.get(binding) {
                    Some(&local) => {
                        b.push_assign(local, ValueExpr::Use(value_op), value);
                    }
                    // A local of an enclosing function: the same unsupported
                    // capture the read path (`lower_name_ref`) reports.
                    None => {
                        let diag = MirDiagnostic::UnsupportedCapture {
                            expr: target,
                            name: name.clone(),
                        };
                        let message = diag.message();
                        self.diagnostics.push(diag);
                        self.trap(b, target, message);
                    }
                },
                // Item and builtin targets were seeded into `assign_traps`
                // above (inference always reports them), so these arms are
                // unreachable in practice — kept total by re-rendering the
                // same diagnostics' messages rather than inventing text
                // (mirrors `lower_name_ref`'s `NeedsAnnotation` handling).
                Some(Resolution::Item(loc)) => {
                    let constness = hir::item_data(self.db, loc.to_id(self.db))
                        .as_ref()
                        .and_then(|it| it.kind.constness())
                        .unwrap_or(hir::Constness::Static);
                    let message = InferenceDiagnostic::AssignToItem {
                        target,
                        item: loc.clone(),
                        constness,
                    }
                    .message();
                    self.trap(b, target, message);
                }
                // A const param target was seeded into `assign_traps` too
                // (inference always reports it); kept total the same way.
                Some(Resolution::ConstParam(_)) => {
                    let message = InferenceDiagnostic::AssignToConstParam {
                        target,
                        name: name.clone(),
                    }
                    .message();
                    self.trap(b, target, message);
                }
                // Assigning to a type name: the target read already carries
                // the type-not-a-value diagnostic; trap with its message.
                Some(Resolution::TypeItem(_)) => {
                    let message = InferenceDiagnostic::TypeNotValue {
                        expr: target,
                        name: name.clone(),
                    }
                    .message();
                    self.trap(b, target, message);
                }
                Some(Resolution::TraitItem(_)) => {
                    let message = InferenceDiagnostic::TraitNotValue {
                        expr: target,
                        name: name.clone(),
                    }
                    .message();
                    self.trap(b, target, message);
                }
                Some(Resolution::Builtin(builtin)) => {
                    let message = InferenceDiagnostic::AssignToBuiltin {
                        target,
                        builtin: *builtin,
                    }
                    .message();
                    self.trap(b, target, message);
                }
                // Justified by the duplicate-definition diagnostics.
                Some(Resolution::Ambiguous(_)) => {
                    self.trap(b, target, hir::diag::defined_multiple_times(name));
                }
                // Justified by the unresolved-name diagnostic.
                None => {
                    self.trap(b, target, hir::diag::unresolved_name(name));
                }
            }
            return;
        }
        match &self.body.exprs[target] {
            // Justified by the parse errors of the broken source (same
            // wording as the read path's `ExprData::Missing` arm).
            ExprData::Missing => {
                self.trap(b, target, "syntax error: missing expression".to_owned());
            }
            // Any other non-place target: validation already squiggled it
            // with exactly this text (a shared constant, so the two can't
            // drift).
            _ => {
                self.trap(b, target, syntax::CAN_ONLY_ASSIGN_TO_A_VARIABLE.to_owned());
            }
        }
    }

    /// Lower a place-chain assignment target (`p.x = e;`, `p.a.b = e;`,
    /// `a[i] = e;`, `m[0][1].x = e;`): the write goes through a [`Place`]
    /// projection — the root binding's local plus the chain's field
    /// indices (resolved through the receiver types exactly like
    /// [`Self::field_index`] read projections) and element indices (kept
    /// as operands; the machine bounds-checks them at the write). The
    /// target is never lowered as a read, so the traps inference/validation
    /// reported on it are reconciled here, mirroring the plain-name path:
    /// the root's assignment enforcement first (immutable root — the
    /// headline diagnostic — item, builtin), then any broken link in the
    /// chain (unknown field, non-record receiver, non-array base, a root
    /// that isn't even a value), then the root's own resolution failures.
    fn lower_field_assign_target(
        &mut self,
        b: &mut BodyBuilder,
        target: ExprId,
        value: ExprId,
        value_op: Operand,
    ) {
        let PlaceChain {
            root,
            kind,
            steps: chain,
        } = self.body.place_chain(target);
        // The target is walked, not lowered: its links' turbofish const
        // arguments lower here.
        self.lower_link_args(b, chain.iter().rev().copied());
        // The whole target rejected (assigning over a linear place): the
        // links' own errors trap first, then the rejection, and the write
        // doesn't happen.
        if let Some(messages) = self.assign_traps.get(&target).cloned() {
            if !chain.is_empty() {
                self.place_traps_walked(b, root, &chain);
            }
            self.trap(b, target, messages);
            return;
        }
        // A deref roots the chain (`p.* = v;`, `p.*.x = v;`, `p.*[i] = v;`):
        // the store goes through the raw pointer — a new root whose
        // legality is the pointer's provenance (judged by the machine),
        // not any binding's `mut`-ness. The pointer (the deref's receiver)
        // evaluates like any read — deeper derefs inside it are ordinary
        // loads with their own unsafe gating — and the store's place is a
        // pointer-rooted temp with a leading `Deref` projection; liveness
        // and writability are the machine's store-time checks.
        if let PlaceRoot::Deref { receiver } = kind {
            let deref = root;
            // The write was rejected on the governing deref (a shared
            // pointer): trap with the squiggle's exact text — the write
            // must not happen. Checked BEFORE the pointer is evaluated,
            // unlike the deref's read-side judgements.
            if let Some(messages) = self.assign_traps.get(&deref).cloned() {
                self.trap(b, deref, messages);
                return;
            }
            // A broken or unguarded deref replaces the store with the
            // trap (the pointer still evaluated for its effects); an
            // `{error}`-typed receiver skips the store, like the field
            // path's missing-index case.
            let local = match self.lower_deref_root(b, deref, receiver) {
                DerefRoot::Local(local) => local,
                DerefRoot::Trap(messages) => {
                    self.trap(b, deref, messages);
                    return;
                }
                DerefRoot::Silent => return,
            };
            // A broken link above the deref (unknown field, non-record
            // receiver, non-array base, compile-time OOB): pending value
            // traps from the target's read-typing, innermost first.
            if let Some((link, messages)) = self.first_link_trap(chain.iter().rev().copied()) {
                self.trap(b, link, messages);
                return;
            }
            // `{error}`-typed links skip the write silently, keeping
            // lowering total, like the name-rooted path's missing-index
            // case.
            let root = PlaceBase::Place(Place {
                local,
                projection: vec![crate::ProjElem::Deref],
            });
            let Some(place) = self.lower_place_projection(b, &chain, root, ElementAccess::Write)
            else {
                return;
            };
            b.push_assign(place.into_place(), ValueExpr::Use(value_op), value);
            return;
        }
        // Inference rejected the root as an assignment target (immutable
        // binding, item, builtin): trap with the squiggle's exact text.
        if let Some(messages) = self.assign_traps.get(&root).cloned() {
            self.trap(b, root, messages);
            return;
        }
        // A broken link, root-outward: the root read itself (a type name,
        // …), then each projection (unknown field, non-record receiver,
        // undetermined type) — all pending value traps seeded from the
        // target's read-typing.
        if let Some((link, messages)) = self.first_link_trap(root_outward(root, &chain)) {
            self.trap(b, link, messages);
            return;
        }
        let name = match kind {
            PlaceRoot::Name(name) => name,
            // Justified by the parse errors of the broken source.
            PlaceRoot::Missing => {
                self.trap(b, root, "syntax error: missing expression".to_owned());
                return;
            }
            // A chain rooted in a non-variable: validation already
            // squiggled the whole target with exactly this text. (A deref
            // root was lowered above.)
            PlaceRoot::Deref { .. } | PlaceRoot::Temporary(_) | PlaceRoot::Value => {
                self.trap(b, target, syntax::CAN_ONLY_ASSIGN_TO_A_VARIABLE.to_owned());
                return;
            }
        };
        match self.resolutions.get(root) {
            Some(Resolution::Local(binding)) => match b.local_for_binding.get(binding) {
                Some(&local) => {
                    // Innermost projection first: `p.a.b` writes through
                    // `a`'s index in `p`, then `b`'s index in `p.a`.
                    // Element indices evaluate here, innermost first too —
                    // after the RHS (which the caller lowered), a fixed,
                    // deterministic order. An `{error}`-typed link (no
                    // diagnosed trap above, so the value the root would
                    // hold is already trapped upstream) skips the write,
                    // like the read path's never-observed placeholder.
                    let root = PlaceBase::Place(local.into());
                    let Some(place) =
                        self.lower_place_projection(b, &chain, root, ElementAccess::Write)
                    else {
                        return;
                    };
                    b.push_assign(place.into_place(), ValueExpr::Use(value_op), value);
                }
                // A local of an enclosing function: the same unsupported
                // capture the read path (`lower_name_ref`) reports.
                None => {
                    let diag = MirDiagnostic::UnsupportedCapture {
                        expr: root,
                        name: name.to_owned(),
                    };
                    let message = diag.message();
                    self.diagnostics.push(diag);
                    self.trap(b, root, message);
                }
            },
            // Item and builtin roots were seeded into `assign_traps` above
            // (inference always reports them — fields don't make a
            // non-place root assignable), so these arms are unreachable in
            // practice; kept total by re-rendering the same diagnostics'
            // messages, like `lower_assign_target`'s twins.
            Some(Resolution::ConstParam(_)) => {
                let message = InferenceDiagnostic::AssignToConstParam {
                    target: root,
                    name: name.to_owned(),
                }
                .message();
                self.trap(b, root, message);
            }
            Some(Resolution::Item(loc)) => {
                let constness = hir::item_data(self.db, loc.to_id(self.db))
                    .as_ref()
                    .and_then(|it| it.kind.constness())
                    .unwrap_or(hir::Constness::Static);
                let message = InferenceDiagnostic::AssignToItem {
                    target: root,
                    item: loc.clone(),
                    constness,
                }
                .message();
                self.trap(b, root, message);
            }
            // A type name's field: the root read already carries the
            // type-not-a-value diagnostic (a pending value trap, handled
            // above); re-render for totality.
            Some(Resolution::TypeItem(_)) => {
                let message = InferenceDiagnostic::TypeNotValue {
                    expr: root,
                    name: name.to_owned(),
                }
                .message();
                self.trap(b, root, message);
            }
            Some(Resolution::TraitItem(_)) => {
                let message = InferenceDiagnostic::TraitNotValue {
                    expr: root,
                    name: name.to_owned(),
                }
                .message();
                self.trap(b, root, message);
            }
            Some(Resolution::Builtin(builtin)) => {
                let message = InferenceDiagnostic::AssignToBuiltin {
                    target: root,
                    builtin: *builtin,
                }
                .message();
                self.trap(b, root, message);
            }
            // Justified by the duplicate-definition diagnostics.
            Some(Resolution::Ambiguous(_)) => {
                self.trap(b, root, hir::diag::defined_multiple_times(name));
            }
            // Justified by the unresolved-name diagnostic.
            None => {
                self.trap(b, root, hir::diag::unresolved_name(name));
            }
        }
    }

    /// Read a PLACE-shaped chain (`p`, `p.x`, `p.a.b`, `a[i]`, `b.*.x`,
    /// `b.*.a.q`) through one [`Place`] projection instead of
    /// materializing the receiver and extracting from the copy. Built out
    /// of the same three pieces the write side
    /// ([`Self::lower_field_assign_target`]) and address-of
    /// ([`Self::lower_addr_of_flavored`]) are — [`Body::place_chain`],
    /// [`Self::lower_deref_root`], [`Self::lower_place_projection`].
    ///
    /// This is what keeps the dynamic aliasing check's path narrow: a
    /// read of `p.y` is checked against path `[y]`, not against the whole
    /// of `p`, so it cannot suspend a live borrow of the sibling `p.x`
    /// (`paths_overlap` in `eval::machine`). Materializing the receiver
    /// first makes every read as wide as its chain's ROOT, which is a
    /// foreign access to every borrow underneath it.
    ///
    /// `None` when the chain is not place-shaped — a call result, a
    /// literal, a record literal, an item, a capture of an enclosing
    /// function's local: those still lower as
    /// [`ValueExpr::Field`]/[`ValueExpr::Index`] over a materialized base,
    /// which is the right shape for a value that has no place of its own.
    fn lower_place_read(&mut self, b: &mut BodyBuilder, expr: ExprId) -> Option<Operand> {
        let PlaceChain {
            root,
            kind,
            steps: chain,
        } = self.body.place_chain(expr);
        // `a.` — a missing field name anywhere in the chain: the general
        // path reports the parse error, after evaluating the receiver.
        if chain.iter().any(|&link| {
            matches!(&self.body.exprs[link], ExprData::Field { name, .. } if name.is_empty())
        }) {
            return None;
        }
        // The root local the projection hangs off: a deref roots it in
        // the POINTER (the read goes through it, path extended — nothing
        // materialized, the original allocation's identity preserved), a
        // name roots it in the binding's own storage.
        // A name root settles here (it lowers nothing); a deref root is the
        // pointer still to read.
        let root_local = match kind {
            PlaceRoot::Deref { receiver } => Err(receiver),
            PlaceRoot::Name(_) => {
                let Some(Resolution::Local(binding)) = self.resolutions.get(root) else {
                    return None;
                };
                // A local of an enclosing function has no local here; the
                // general path reports the unsupported capture.
                Ok(*b.local_for_binding.get(binding)?)
            }
            PlaceRoot::Temporary(_) | PlaceRoot::Missing | PlaceRoot::Value => return None,
        };
        // The chain is walked, not lowered: its links' turbofish const
        // arguments lower here, `expr`'s own included, before the root, as
        // in the address-of walk.
        self.lower_link_args(b, chain.iter().rev().copied());
        let local = match root_local {
            Ok(local) => local,
            Err(receiver) => match self.lower_deref_root(b, root, receiver) {
                DerefRoot::Local(local) => local,
                DerefRoot::Trap(messages) => return Some(self.trap(b, root, messages)),
                // Never observable: read the placeholder instead.
                DerefRoot::Silent => return Some(Operand::Const(Const::Unit)),
            },
        };
        // A broken root or link INSIDE the chain (unknown field,
        // non-record receiver, non-array base, compile-time OOB),
        // root-outward: pending value traps from the read's own typing,
        // exactly as the write and address-of walks reconcile them (a
        // deref root's own trap is already reconciled — re-reading it
        // here finds nothing).
        // `expr`'s own trap is excluded — it is the wrapper's
        // ([`Self::lower_expr_traps`]) to fire, and it must fire instead
        // of the read, not after it.
        let inner = root_outward(root, &chain).filter(|&link| link != expr);
        if let Some((link, messages)) = self.first_link_trap(inner) {
            return Some(self.trap(b, link, messages));
        }
        let lead = matches!(&self.body.exprs[root], ExprData::Deref { .. })
            .then_some(crate::ProjElem::Deref);
        let root = PlaceBase::Place(Place {
            local,
            projection: lead.into_iter().collect(),
        });
        // `{error}`-typed links read as the never-observed placeholder,
        // like the general path's missing-field-index case.
        let Some(place) = self.lower_place_projection(b, &chain, root, ElementAccess::Read) else {
            return Some(Operand::Const(Const::Unit));
        };
        let place = place.into_place();
        if self.value_traps.contains_key(&expr) {
            return Some(Operand::Const(Const::Unit));
        }
        // The read happens HERE, not wherever the operand is consumed:
        // its effects (bounds checks, deref liveness, the aliasing check)
        // belong at this point in the CFG.
        let ty = self.ty(expr);
        // A whole local of a type with no `forget` capability cannot be
        // duplicated, so its read is the last one: a MOVE (see
        // `Operand::Move`).
        let moved = place.projection.is_empty() && !hir::capability::has_forget(self.db, &ty);
        let dest = b.temp(ty);
        let read = if moved {
            Operand::Move(place)
        } else {
            Operand::Copy(place)
        };
        b.push_assign(dest, ValueExpr::Use(read), expr);
        Some(Operand::Copy(dest.into()))
    }

    /// Lower `place.&raw` for the accepted place shapes (everything
    /// else was diagnosed and value-trapped upstream): the chain's field
    /// and element steps resolve exactly like a field-assign target's,
    /// then the root decides the flavor —
    ///
    /// - a **local**: [`ValueExpr::AddrOf`] of its place, and the local is
    ///   marked `addressable` (the two-tier promotion fact);
    /// - a **`static` item**: [`ValueExpr::AddrOfStatic`] — the item's one
    ///   machine-wide allocation, so every `S.&raw` is the same address;
    /// - a **`const` item**: the value is copied into a fresh temp and the
    ///   temp's address is taken — const=copied, now observable (each
    ///   `C.&raw` mention is its own address, honestly);
    /// - a **deref** (`p.*.x.&raw`): the pointer (the deref's
    ///   receiver) evaluates as an ordinary read, and the result is that
    ///   pointer — the ORIGINAL allocation's identity — with the extended
    ///   path: no intermediate materialization, no new allocation. Nothing
    ///   is promoted (the root local's *value* is read, not its slot
    ///   addressed). An element step is bounds-checked by the prelude
    ///   (`index` for `.&`, `check_index` for `.&raw`); past that, validity
    ///   is a deref-time judgement.
    ///
    /// This is the ONE walk both `.&raw` and `.&` share. `flavor` decides
    /// the value expression planted at the end and how an element is
    /// reached ([`ElementAccess`]: through `index`'s borrow, or checked by
    /// `check_index` without a borrow);
    /// every other place rule, every trap and the `addressable` marking are
    /// identical.
    fn lower_addr_of_flavored(
        &mut self,
        b: &mut BodyBuilder,
        expr: ExprId,
        place: ExprId,
        flavor: PtrFlavor,
        at: MintAt<'_>,
    ) -> Operand {
        let at = at.only_if_mutable(matches!(flavor, PtrFlavor::Borrow { mutable: true }));
        let PlaceChain {
            root,
            kind,
            steps: chain,
        } = self.body.place_chain(place);
        // The place is walked, not lowered: its links' turbofish const
        // arguments lower here.
        self.lower_link_args(b, chain.iter().rev().copied());
        // A deref-rooted place: the pointer reads like any expression
        // (deeper derefs inside it are ordinary loads with their own
        // unsafe gating), then the address is that pointer, path-extended.
        if let PlaceRoot::Deref { receiver } = kind {
            let deref = root;
            // The deref rule is uniform — the place's own deref included —
            // so a broken or unguarded one traps here.
            let local = match self.lower_deref_root(b, deref, receiver) {
                DerefRoot::Local(local) => local,
                DerefRoot::Trap(messages) => return self.trap(b, deref, messages),
                DerefRoot::Silent => return Operand::Const(Const::Unit),
            };
            // Broken links above the deref: pending value traps from the
            // operand's read-typing, innermost first.
            if let Some((link, messages)) = self.first_link_trap(chain.iter().rev().copied()) {
                return self.trap(b, link, messages);
            }
            let root = Place {
                local,
                projection: vec![crate::ProjElem::Deref],
            };
            return self.mint_place(b, flavor, root, &chain, expr, at);
        }
        // A broken link in the chain (unknown field, non-record receiver,
        // non-array base): pending value traps from the operand's
        // read-typing.
        if let Some((link, messages)) = self.first_link_trap(root_outward(root, &chain)) {
            return self.trap(b, link, messages);
        }
        let name = match kind {
            PlaceRoot::Name(name) => name,
            // A materialized temporary at the root (M12): the value is
            // lowered where it is written and stored into its own local,
            // which is then addressed. The store is the initialization, on
            // whatever path runs.
            PlaceRoot::Temporary(binding) => {
                let value = self.lower_expr(b, root);
                let local = self.alloc_binding_local(b, binding);
                b.push_assign(local, ValueExpr::Use(value), root);
                return self.address_of_local(b, flavor, local, &chain, expr, at);
            }
            // Non-place roots were diagnosed (`AddrOfNonPlace`) and
            // trapped by the wrapper; a missing root is a parse error. (A
            // deref root was lowered above.)
            PlaceRoot::Deref { .. } | PlaceRoot::Missing | PlaceRoot::Value => {
                return Operand::Const(Const::Unit);
            }
        };
        match self.resolutions.get(root) {
            Some(Resolution::Local(binding)) => match b.local_for_binding.get(binding) {
                Some(&local) => self.address_of_local(b, flavor, local, &chain, expr, at),
                // A local of an enclosing function: the same unsupported
                // capture the read path reports.
                None => {
                    let diag = MirDiagnostic::UnsupportedCapture {
                        expr: root,
                        name: name.to_owned(),
                    };
                    let message = diag.message();
                    self.diagnostics.push(diag);
                    self.trap(b, root, message)
                }
            },
            Some(Resolution::Item(loc)) => {
                let loc = loc.clone();
                let target = loc.to_id(self.db);
                if hir::signature(self.db, target).contains_error() {
                    // Same reconciliation as `lower_name_ref`'s
                    // broken-annotation arm.
                    let generic_caller = || hir::is_generic_body(self.db, self.item);
                    let needs = hir::ty::needs_annotation(self.db, target);
                    let message = match InferenceDiagnostic::needs_annotation(
                        root,
                        &loc,
                        generic_caller,
                        needs,
                    ) {
                        Some(diag) => diag.message(),
                        None => format!("cannot use `{name}`: its type annotation has errors"),
                    };
                    return self.trap(b, root, message);
                }
                let constness = hir::item_data(self.db, target)
                    .as_ref()
                    .and_then(|it| it.kind.constness())
                    .unwrap_or(hir::Constness::Static);
                match constness {
                    hir::Constness::Static => {
                        let root = PlaceBase::Static {
                            item: loc,
                            projection: Vec::new(),
                        };
                        let Some(place) =
                            self.lower_place_projection(b, &chain, root, flavor.element_access())
                        else {
                            return Operand::Const(Const::Unit);
                        };
                        // Only a `.&` reaches here (`.&mut` of a static is a
                        // value trap), and a `.&` is minted where it is
                        // written.
                        let value = match place {
                            PlaceBase::Static { item, projection } => {
                                ValueExpr::AddrOfStatic { item, projection }
                            }
                            // An element step went through `index`: the
                            // address is the element's, behind the borrow
                            // it returned.
                            PlaceBase::Place(place) => flavor.address_of(place),
                        };
                        let dest = b.temp(self.ty(expr));
                        b.push_assign(dest, value, expr);
                        Operand::Copy(dest.into())
                    }
                    hir::Constness::Const => {
                        // The address of THIS use's copy: materialize the
                        // (cloned) const value in a temp and point at it.
                        let copy = b.temp(self.ty(root));
                        // A `const` stays one value at every use: writing
                        // into this copy through the pointer is UB.
                        b.locals[copy].read_only = Some(crate::ReadOnly::ConstCopy);
                        b.declare(copy);
                        b.push_assign(copy, ValueExpr::Use(Operand::Const(Const::Item(loc))), root);
                        self.address_of_local(b, flavor, copy, &chain, expr, at)
                    }
                }
            }
            // Justified by the duplicate-definition diagnostics.
            Some(Resolution::Ambiguous(_)) => {
                self.trap(b, root, hir::diag::defined_multiple_times(name))
            }
            // Non-places (const params, types, builtins) were diagnosed
            // and trapped by the wrapper; kept total regardless.
            Some(
                Resolution::ConstParam(_)
                | Resolution::TypeItem(_)
                | Resolution::TraitItem(_)
                | Resolution::Builtin(_),
            ) => Operand::Const(Const::Unit),
            // Justified by the unresolved-name diagnostic.
            None => self.trap(b, root, hir::diag::unresolved_name(name)),
        }
    }

    /// The address of `local` extended by `chain`, as the value expression `flavor`
    /// asks for. Marks the local addressable.
    fn address_of_local(
        &mut self,
        b: &mut BodyBuilder,
        flavor: PtrFlavor,
        local: LocalId,
        chain: &[ExprId],
        expr: ExprId,
        at: MintAt<'_>,
    ) -> Operand {
        b.locals[local].addressable = true;
        self.mint_place(b, flavor, local.into(), chain, expr, at)
    }

    /// The address of `root` extended by `chain`, minted where `at` says.
    /// A held mint evaluates the chain's index values here, in source
    /// order, and leaves the element calls for the call (see [`Held`]).
    fn mint_place(
        &mut self,
        b: &mut BodyBuilder,
        flavor: PtrFlavor,
        root: Place,
        chain: &[ExprId],
        expr: ExprId,
        at: MintAt<'_>,
    ) -> Operand {
        let dest = match at {
            MintAt::Now => {
                let root = PlaceBase::Place(root);
                let Some(place) =
                    self.lower_place_projection(b, chain, root, flavor.element_access())
                else {
                    return Operand::Const(Const::Unit);
                };
                let dest = b.temp(self.ty(expr));
                b.push_assign(dest, flavor.address_of(place.into_place()), expr);
                dest
            }
            MintAt::Call(slot) => {
                let Some(steps) = self.place_steps(b, chain) else {
                    return Operand::Const(Const::Unit);
                };
                let dest = b.temp(self.ty(expr));
                *slot = Some(PendingMint {
                    dest,
                    held: Held::Place {
                        root,
                        steps,
                        flavor,
                    },
                    origin: expr,
                });
                dest
            }
        };
        Operand::Copy(dest.into())
    }

    /// `chain`'s steps, every index value evaluated, innermost first,
    /// before any element call is made: an index expression never runs
    /// while an element borrow of the same place is held. `None` for a
    /// broken link or a diagnosed step, whose trap fires instead.
    fn place_steps(&mut self, b: &mut BodyBuilder, chain: &[ExprId]) -> Option<Vec<PlaceStep>> {
        let mut steps = Vec::with_capacity(chain.len());
        for &link in chain.iter().rev() {
            match &self.body.exprs[link] {
                ExprData::Field { receiver, name, .. } => {
                    let index = self.field_index(*receiver, name)?;
                    // TODO(#313): a struct unwrapped to its
                    // record through a borrow loses its fields' flags.
                    let shared_mut = match self.ty(*receiver) {
                        Ty::Named(named) => hir::is_shared_mut_field(self.db, &named, index),
                        _ => false,
                    };
                    steps.push(PlaceStep::Proj(crate::ProjElem::Field {
                        index,
                        shared_mut,
                    }));
                }
                ExprData::Index { base: array, index } => {
                    let (array, index) = (*array, *index);
                    let array_ty = self.ty(array);
                    if !matches!(array_ty, Ty::Array { .. }) {
                        return None;
                    }
                    let index_op = self.lower_expr(b, index);
                    // A diagnosed step (a compile-time out-of-bounds
                    // index): its trap fires instead of the access, so the
                    // call must not run.
                    if self.value_traps.contains_key(&link) {
                        return None;
                    }
                    // Inside the prelude `[i]` is the element step itself.
                    if !hir::index_is_a_call(self.db, self.loc.file) {
                        steps.push(PlaceStep::Proj(crate::ProjElem::Index(index_op)));
                        continue;
                    }
                    steps.push(PlaceStep::Index(
                        self.element_step(link, array_ty, index_op)?,
                    ));
                }
                _ => unreachable!("chain holds only projection expressions"),
            }
        }
        Some(steps)
    }

    /// `base` extended by `steps`, each element step reached for `access`:
    /// a call of `index` or `index_mut`, or for a raw pointer
    /// `check_index` and the element's address, borrowing nothing.
    fn apply_steps(
        &mut self,
        b: &mut BodyBuilder,
        mut base: PlaceBase,
        steps: Vec<PlaceStep>,
        access: ElementAccess,
    ) -> PlaceBase {
        for step in steps {
            match step {
                PlaceStep::Proj(elem) => base.projection_mut().push(elem),
                PlaceStep::Index(step) => {
                    let mutable = match access {
                        ElementAccess::Read => false,
                        ElementAccess::Write => true,
                        ElementAccess::Raw => {
                            self.check_index_call(b, &step);
                            base.projection_mut()
                                .push(crate::ProjElem::Index(step.index));
                            continue;
                        }
                    };
                    let referent = self.index_call(b, step, base, mutable);
                    base = PlaceBase::Place(referent);
                }
            }
        }
        base
    }

    /// A held mint's value, with its element calls made.
    fn held_value(&mut self, b: &mut BodyBuilder, held: Held) -> ValueExpr {
        match held {
            Held::Value(value) => value,
            Held::Place {
                root,
                steps,
                flavor,
            } => {
                let root = PlaceBase::Place(root);
                let place = self.apply_steps(b, root, steps, flavor.element_access());
                flavor.address_of(place.into_place())
            }
        }
    }

    /// Lower a call's operands left to right (G24), holding each `.&mut`
    /// operand's mint (written, or a reborrow the checker inserted) until
    /// all of them have run, so `v.&mut.push(v.len())` and
    /// `push(v.&mut, v.len())` read `v` before the `&mut` exists. Only the
    /// mint waits: the place's parts (its root pointer, index values) are
    /// evaluated where they are written. Every other borrow is minted
    /// where it is written.
    fn lower_call_operands(
        &mut self,
        b: &mut BodyBuilder,
        operands: impl IntoIterator<Item = ExprId>,
    ) -> Vec<Operand> {
        let mut mints = Vec::new();
        let mut ops = Vec::new();
        for operand in operands {
            let mut pending = None;
            ops.push(self.lower_call_operand(b, operand, &mut pending));
            if let Some(mint) = pending {
                mints.push((b.point(), mint));
            }
        }

        let call = b.point();
        for (placed, PendingMint { dest, held, origin }) in mints {
            let value = self.held_value(b, held);
            b.deferred_borrows.push(DeferredBorrow {
                placed,
                call,
                minted: b.point(),
            });
            b.push_assign(dest, value, origin);
        }
        ops
    }

    /// One call operand, its `.&mut` mint (if any) left in `pending`.
    fn lower_call_operand(
        &mut self,
        b: &mut BodyBuilder,
        operand: ExprId,
        pending: &mut Option<PendingMint>,
    ) -> Operand {
        let op = self.lower_expr_traps(b, operand, MintAt::Call(pending));
        self.materialize_reborrow(b, operand, op, MintAt::Call(pending))
    }

    /// When `expr` is a mention or a borrow with a value trap, lower its
    /// const arguments or its place's links in its place, and say so: the
    /// construct itself never lowers, and the wrapper plants its trap.
    fn lower_refused(&mut self, b: &mut BodyBuilder, expr: ExprId) -> bool {
        if !self.value_traps.contains_key(&expr) {
            return false;
        }
        match &self.body.exprs[expr] {
            ExprData::GenericApp { .. } | ExprData::VariantPath { .. } => {
                self.refused_mention_args(b, expr);
            }
            ExprData::AddrOf { place, .. } | ExprData::Borrow { place, .. } => {
                self.place_traps(b, *place);
            }
            _ => return false,
        }
        true
    }

    /// Lower the const arguments written anywhere in a mention that is
    /// refused without being lowered (`Buf::<8>(...)`, `D::<const { .. }>::n`):
    /// the refusal pre-empts them, but each error inside has its trap.
    fn refused_mention_args(&mut self, b: &mut BodyBuilder, mention: ExprId) {
        let mut pending = vec![mention];
        while let Some(expr) = pending.pop() {
            let data = &self.body.exprs[expr];
            // A field's receiver lowers on its own; only the member's list
            // belongs to the refused path.
            if let ExprData::GenericApp { base, .. } | ExprData::VariantPath { base, .. } = data {
                pending.push(*base);
            }
            let values: Vec<ExprId> = data.const_arg_values().collect();
            for value in values {
                self.lower_expr(b, value);
            }
        }
    }

    /// Whether `callee` names `size_of`, `align_of` or `offset_of`, whose
    /// calls the `layout` crate answers.
    fn is_layout_builtin(&self, callee: ExprId) -> bool {
        let base = match &self.body.exprs[callee] {
            ExprData::GenericApp { base, .. } => *base,
            _ => callee,
        };
        matches!(
            self.resolutions.get(base),
            Some(Resolution::Builtin(
                hir::Builtin::SizeOf | hir::Builtin::AlignOf | hir::Builtin::OffsetOf
            ))
        )
    }

    /// Emit the pending value traps along a place chain whose operation is
    /// refused, root outward (the order its links evaluate in): the refusal
    /// pre-empts the walk, but each error inside has its trap.
    fn place_traps(&mut self, b: &mut BodyBuilder, place: ExprId) {
        let PlaceChain {
            root, steps: chain, ..
        } = self.body.place_chain(place);
        self.lower_link_args(b, chain.iter().rev().copied());
        self.place_traps_walked(b, root, &chain);
    }

    /// [`Self::place_traps`] for a chain whose link arguments are already
    /// lowered.
    fn place_traps_walked(&mut self, b: &mut BodyBuilder, root: ExprId, chain: &[ExprId]) {
        for link in root_outward(root, chain) {
            if let Some(messages) = self.link_traps(link) {
                self.trap(b, link, messages);
            }
        }
    }

    /// Lower the const arguments of each field link's turbofish (refused,
    /// but code: each error inside has its trap).
    fn lower_link_args(&mut self, b: &mut BodyBuilder, links: impl IntoIterator<Item = ExprId>) {
        let body = self.body;
        for link in links {
            for value in body.exprs[link].const_arg_values() {
                self.lower_expr(b, value);
            }
        }
    }

    /// The first of `links` with pending traps, and its messages.
    fn first_link_trap(
        &self,
        mut links: impl Iterator<Item = ExprId>,
    ) -> Option<(ExprId, Vec<String>)> {
        links.find_map(|link| Some((link, self.link_traps(link)?)))
    }

    /// The traps pending on a place-chain link, which is walked rather than
    /// lowered as a value: an error on it before it starts, then its
    /// refused value.
    fn link_traps(&self, link: ExprId) -> Option<Vec<String>> {
        let entry = (!self.entry_traps.is_empty())
            .then(|| self.entry_traps.get(&link))
            .flatten();
        let value = self.value_traps.get(&link);
        if entry.is_none() && value.is_none() {
            return None;
        }
        Some(entry.into_iter().chain(value).flatten().cloned().collect())
    }

    /// Resolve a deref-rooted place chain's root: the pointer (the
    /// deref's receiver) evaluates like any other read — deeper derefs
    /// inside it are ordinary loads with their own unsafe gating — and
    /// the judgements that belong to the deref ITSELF are reconciled
    /// here, leaving the caller only the shape of the answer.
    ///
    /// The place that comes out is the ORIGINAL allocation's identity
    /// with an extended path: nothing is materialized, so a write, an
    /// address-of and a read through the same chain all name the same
    /// bytes.
    fn lower_deref_root(
        &mut self,
        b: &mut BodyBuilder,
        deref: ExprId,
        receiver: ExprId,
    ) -> DerefRoot {
        let ptr_op = self.lower_expr(b, receiver);
        if let Some(messages) = self.value_traps.get(&deref).cloned() {
            return DerefRoot::Trap(messages);
        }
        if let Some(messages) = self.unsafe_traps.get(&deref).cloned() {
            return DerefRoot::Trap(messages);
        }
        if !matches!(self.ty(receiver), Ty::RawPtr { .. } | Ty::Borrow { .. }) {
            return DerefRoot::Silent;
        }
        DerefRoot::Local(self.operand_local(b, ptr_op, receiver))
    }

    /// Resolve a place chain's links (outermost first, as the target/place
    /// walks collect them) onto `base`, innermost first: field names to
    /// canonical indices, element steps as `access` picks
    /// ([`Self::apply_steps`]), after every index operand is evaluated.
    /// `None` when a link is `{error}`-typed (silently broken upstream):
    /// the caller skips the operation and keeps lowering total.
    fn lower_place_projection(
        &mut self,
        b: &mut BodyBuilder,
        chain: &[ExprId],
        base: PlaceBase,
        access: ElementAccess,
    ) -> Option<PlaceBase> {
        let steps = self.place_steps(b, chain)?;
        Some(self.apply_steps(b, base, steps, access))
    }

    /// A place's element step into `array`; `None` for a length this body
    /// cannot name.
    fn element_step(&self, link: ExprId, array: Ty, index: Operand) -> Option<ElementStep> {
        let Ty::Array { elem, len } = &array else {
            return None;
        };
        let len = self.array_len_const(len)?;
        let elem = (**elem).clone();
        Some(ElementStep {
            link,
            array,
            elem,
            len,
            index,
        })
    }

    /// An array length as the const argument the prelude's element
    /// functions take; `None` for a length this body cannot name (broken
    /// upstream).
    fn array_len_const(&self, len: &hir::ConstArgValue) -> Option<Const> {
        match len {
            hir::ConstArgValue::Int(len) => {
                Some(Const::Int(i128::try_from(*len).ok().and_then(|len| {
                    hir::IntValue::new(hir::IntKind::Usize, len)
                })?))
            }
            hir::ConstArgValue::Param { item, index, .. } if *item == self.loc => {
                Some(Const::ConstParam(self.const_param_index(*index)))
            }
            _ => None,
        }
    }

    /// `a[i].&raw` outside the prelude: `check_index::<N>(i)`, then the
    /// element step itself. The index is checked like any other `a[i]`,
    /// but the array is not borrowed, so taking one element's raw pointer
    /// leaves the others' valid.
    fn check_index_call(&mut self, b: &mut BodyBuilder, step: &ElementStep) {
        let ElementStep {
            link, len, index, ..
        } = step;
        let link = *link;
        let callee = b.temp(Ty::fn_type(vec![Ty::Int(hir::IntKind::Usize)], Ty::Unit));
        b.push_assign(
            callee,
            ValueExpr::Instantiate {
                item: hir::prelude_check_index_loc(self.db),
                const_args: vec![Operand::Const(len.clone())],
            },
            link,
        );
        let dest = b.temp(Ty::Unit);
        let next = b.new_block();
        b.terminate(
            TerminatorKind::Call {
                callee: Operand::Copy(callee.into()),
                args: vec![index.clone()],
                dest,
                target: Some(next),
            },
            link,
        );
        b.current = next;
    }

    /// `a[i]` outside the prelude: `index(a.&, i).*`, or
    /// `index_mut(a.&mut, i).*` when `mutable`. The bounds check is the
    /// prelude's, so an index out of range panics with its message.
    /// Returns the element's place, through the returned borrow.
    ///
    /// The checks over MIR see through the call to `a`'s element step
    /// ([`MirBody::index_steps`]): what the user wrote is an access of the
    /// element, and that is the access they judge.
    fn index_call(
        &mut self,
        b: &mut BodyBuilder,
        step: ElementStep,
        base: PlaceBase,
        mutable: bool,
    ) -> Place {
        let ElementStep {
            link,
            array,
            elem,
            len,
            index,
        } = step;
        let (borrow, mutable, array_place) = match base {
            PlaceBase::Place(place) => {
                // A deref-led place reads its root's pointer; anything
                // else borrows the root's own storage.
                if place.projection.first() != Some(&crate::ProjElem::Deref) {
                    b.locals[place.local].addressable = true;
                }
                let array_place = place.clone();
                (
                    ValueExpr::Borrow { mutable, place },
                    mutable,
                    Some(array_place),
                )
            }
            // A static is read-only, so its elements are only ever read,
            // and the checks have nothing to see through to.
            PlaceBase::Static { item, projection } => {
                (ValueExpr::AddrOfStatic { item, projection }, false, None)
            }
        };
        let borrowed_ty = Ty::borrow(mutable, hir::ty::Region::Erased, array.clone());
        let referent_ty = Ty::borrow(mutable, hir::ty::Region::Erased, elem);
        let borrowed = b.temp(borrowed_ty.clone());
        b.push_assign(borrowed, borrow, link);
        let callee = b.temp(Ty::fn_type(
            vec![borrowed_ty, Ty::Int(hir::IntKind::Usize)],
            referent_ty.clone(),
        ));
        b.push_assign(
            callee,
            ValueExpr::Instantiate {
                item: hir::prelude_index_loc(self.db, mutable),
                const_args: vec![Operand::Const(len)],
            },
            link,
        );
        let dest = b.temp(referent_ty);
        let next = b.new_block();
        b.terminate(
            TerminatorKind::Call {
                callee: Operand::Copy(callee.into()),
                args: vec![Operand::Copy(borrowed.into()), index.clone()],
                dest,
                target: Some(next),
            },
            link,
        );
        b.current = next;
        if let Some(place) = array_place {
            b.index_steps.push(crate::IndexStep {
                borrow: borrowed,
                dest,
                place,
                index,
            });
        }
        Place {
            local: dest,
            projection: vec![crate::ProjElem::Deref],
        }
    }

    /// A resolved variant mention's value, whichever spelling reached it:
    /// the payload-less variant IS the value (the tag, no payload), and a
    /// payload-carrying one is a first-class constructor function,
    /// synthesized as a tiny MIR body so calling it through a variable runs
    /// like any function value.
    ///
    /// Shared by the qualified path and the elided sigil deliberately: they
    /// resolve to the same `ResolvedVariant`, so they must lower to the same
    /// thing, and one function is how that stays true.
    fn variant_value_operand(
        &mut self,
        b: &mut BodyBuilder,
        expr: ExprId,
        variant: &hir::ResolvedVariant,
    ) -> Operand {
        // Substituted with the mention's enum args, so a synthesized
        // constructor body's param types are the instance's, not the rigid
        // generic body's.
        let payload_tys = hir::variant_payloads_for(self.db, variant).unwrap_or_default();
        if payload_tys.is_empty() {
            let dest = b.temp(self.ty(expr));
            b.push_assign(dest, variant_aggregate(variant, Vec::new()), expr);
            Operand::Copy(dest.into())
        } else {
            let body_id = self.synth_ctor_body(expr, variant, &payload_tys);
            Operand::Const(Const::Fn(body_id))
        }
    }

    /// Synthesize the body of a first-class variant constructor
    /// (`let f = Shape::Circle; f(3)`): one block that assembles the
    /// parameters into the enum aggregate and returns it. The
    /// same shape a user-written `fn (p0, ...) { Shape::Circle(p0, ...) }`
    /// would lower to, minus the interception.
    fn synth_ctor_body(
        &mut self,
        expr: ExprId,
        variant: &hir::ResolvedVariant,
        payload_tys: &[Ty],
    ) -> BodyId {
        let ret_ty = variant.enum_ty();
        let mut b = BodyBuilder::new(ret_ty, expr);
        for ty in payload_tys {
            let local = b.alloc_local(LocalData {
                ty: ty.clone(),
                name: None,
                binding: None,
                addressable: false,
                read_only: None,
                test_only: false,
                points_into: None,
            });
            b.params.push(local);
        }
        let ops = b.params.iter().map(|&p| Operand::Copy(p.into())).collect();
        let ret = b.ret;
        b.push_assign(ret, variant_aggregate(variant, ops), expr);
        b.terminate(TerminatorKind::Return, expr);
        self.bodies.alloc(MirBody {
            locals: b.locals,
            blocks: b.blocks,
            params: b.params,
            entry: b.entry,
            deferred_borrows: b.deferred_borrows,
            index_steps: b.index_steps,
        })
    }

    /// The local holding `op`'s value, to project from: the temp it
    /// names, else a fresh one typed as `expr`.
    fn operand_local(&mut self, b: &mut BodyBuilder, op: Operand, expr: ExprId) -> LocalId {
        if let Operand::Copy(place) = &op
            && place.projection.is_empty()
        {
            return place.local;
        }
        let temp = b.temp(self.ty(expr));
        b.push_assign(temp, ValueExpr::Use(op), expr);
        temp
    }

    /// Emit the trap planted before statement `index` of `block`, if any,
    /// located at `span`.
    fn stmt_trap(&mut self, b: &mut BodyBuilder, block: ExprId, index: usize, span: ExprId) {
        if !self.stmt_traps.is_empty()
            && let Some(messages) = self.stmt_traps.get(&(block, index)).cloned()
        {
            self.trap(b, span, messages);
        }
    }

    /// The messages a call refuses with: the const-check findings (outside
    /// the item initializer, where they are unconditional) and the broken
    /// call operation. At initializer level the const-check findings are
    /// conditional [`TerminatorKind::ConstTrap`]s, emitted here.
    fn call_refusal(&mut self, b: &mut BodyBuilder, expr: ExprId) -> Option<Vec<String>> {
        let mut messages = Vec::new();
        if let Some(found) = self.const_call_traps.get(&expr).cloned() {
            if self.initializer_context {
                self.const_traps(b, expr, found);
            } else {
                messages.extend(found);
            }
        }
        messages.extend(self.call_traps.get(&expr).into_iter().flatten().cloned());
        (!messages.is_empty()).then_some(messages)
    }

    /// Emit [`TerminatorKind::ConstTrap`]s guarding `expr`, one per message.
    fn const_traps(&mut self, b: &mut BodyBuilder, expr: ExprId, messages: Vec<String>) {
        for message in messages {
            let target = b.new_block();
            b.terminate(TerminatorKind::ConstTrap { message, target }, expr);
            b.current = target;
        }
    }

    /// Emit a trap producing `expr`'s value and continue in a fresh block.
    /// Several messages blamed on one site trap in order: the first fires,
    /// and every error has its trap.
    fn trap(&mut self, b: &mut BodyBuilder, expr: ExprId, messages: impl Messages) -> Operand {
        let mut op = Operand::Const(Const::Unit);
        for message in messages.into_messages() {
            let dest = b.temp(self.ty(expr));
            let target = b.new_block();
            b.terminate(
                TerminatorKind::Trap {
                    message,
                    dest,
                    target,
                },
                expr,
            );
            b.current = target;
            op = Operand::Copy(dest.into());
        }
        op
    }

    /// Lower one turbofish const argument's value expression to its own
    /// zero-parameter body — the same shape as a `const { … }` block's
    /// (compile-time under every execution, so `initializer_context` is
    /// off: const violations in it trap unconditionally) — and record it
    /// for the check-time evaluation surface.
    fn lower_const_arg(&mut self, value: ExprId) -> BodyId {
        let saved = std::mem::replace(&mut self.initializer_context, false);
        let body_id = self.lower_fn(&[], value, self.ty(value));
        self.initializer_context = saved;
        self.const_args.push((value, body_id));
        body_id
    }

    /// The dictionary operands an instantiation keyed at `key` appends to
    /// its call: per canonical slot, per trait requirement, an impl
    /// member's fn value ([`Const::Item`]) or a forwarded dictionary
    /// parameter of the enclosing body. `Err` carries the trap message for
    /// unresolvable entries (an unsatisfied/undetermined bound already
    /// diagnosed upstream, or a broken impl whose definition site carries
    /// the diagnostic).
    fn dict_operands(&mut self, key: ExprId) -> Result<Vec<Operand>, String> {
        let Some(entries) = self.infer.bound_dicts_of_expr.get(key) else {
            return Ok(Vec::new());
        };
        let mut ops = Vec::new();
        for entry in entries {
            match entry {
                hir::infer::DictEntry::Impl(members) => {
                    for member in members {
                        ops.push(Operand::Const(Const::Item(member.clone())));
                    }
                }
                hir::infer::DictEntry::Forward {
                    param_index,
                    trait_,
                } => {
                    let locals = self
                        .dict_locals
                        .iter()
                        .find(|(slot, _)| {
                            slot.param_index == *param_index && slot.trait_ == *trait_
                        })
                        .map(|(_, locals)| locals.clone());
                    match locals {
                        Some(locals) => {
                            for local in locals {
                                ops.push(Operand::Copy(local.into()));
                            }
                        }
                        None => {
                            return Err("cannot forward the trait dictionary here (broken bounds)"
                                .to_owned());
                        }
                    }
                }
                hir::infer::DictEntry::BrokenImpl { .. } | hir::infer::DictEntry::Error => {
                    return Err(
                        "cannot resolve a trait bound for this call (see the reported errors)"
                            .to_owned(),
                    );
                }
            }
        }
        Ok(ops)
    }

    /// The shared tail of every RESOLVED member-call lowering (bound-
    /// directed, qualified, dot-form): the call-site traps, the
    /// dictionary operands keyed at the CALL expression, the callee
    /// operand (computed after the traps, so a trapped call never builds
    /// one), then the `Call` terminator — divergence judged from the
    /// callee expression's fn type, exactly like the default call path.
    fn lower_resolved_member_call(
        &mut self,
        b: &mut BodyBuilder,
        expr: ExprId,
        callee: ExprId,
        mut arg_ops: Vec<Operand>,
        make_callee: impl FnOnce(&mut Self, &mut BodyBuilder) -> Result<Operand, String>,
    ) -> Operand {
        if let Some(trap) = self.member_call_refusal(b, expr, callee) {
            return trap;
        }
        match self.dict_operands(expr) {
            Ok(ops) => arg_ops.extend(ops),
            Err(message) => return self.trap(b, expr, message),
        }
        let callee_op = match make_callee(self, b) {
            Ok(op) => op,
            Err(message) => return self.trap(b, expr, message),
        };
        let diverges = matches!(
            self.ty(callee),
            Ty::Fn(f) if f.ret == Ty::Never
        );
        let dest = b.temp(self.ty(expr));
        let next = b.new_block();
        b.terminate(
            TerminatorKind::Call {
                callee: callee_op,
                args: arg_ops,
                dest,
                target: (!diverges).then_some(next),
            },
            expr,
        );
        b.current = next;
        Operand::Copy(dest.into())
    }

    /// The trap of a member call refused by a diagnostic on the call or
    /// on its callee (a refused turbofish or trait, a refused conversion),
    /// or `None` when the call may run.
    fn member_call_refusal(
        &mut self,
        b: &mut BodyBuilder,
        expr: ExprId,
        callee: ExprId,
    ) -> Option<Operand> {
        // The callee is never lowered as a value, so its trap lands on the
        // call too.
        let callee_refusal = self.value_traps.get(&callee).cloned();
        if callee_refusal.is_some() {
            self.refused_mention_args(b, callee);
        }
        let refusal = self.call_refusal(b, expr);
        if refusal.is_none() && callee_refusal.is_none() {
            return None;
        }
        let messages = refusal
            .into_iter()
            .chain(callee_refusal)
            .flatten()
            .collect::<Vec<_>>();
        Some(self.trap(b, expr, messages))
    }

    /// `p.cast::<U>()`: a [`ValueExpr::PtrCast`] whose step is read off
    /// the two pointee types as this body writes them.
    fn lower_cast(
        &mut self,
        b: &mut BodyBuilder,
        expr: ExprId,
        callee: ExprId,
        arg_ops: Vec<Operand>,
    ) -> Operand {
        if let Some(trap) = self.member_call_refusal(b, expr, callee) {
            return trap;
        }
        let ExprData::Field { receiver, .. } = &self.body.exprs[callee] else {
            return self.trap(
                b,
                expr,
                vec!["internal error: a cast with no receiver".to_owned()],
            );
        };
        let (Ty::RawPtr { pointee: from, .. }, Ty::RawPtr { pointee: to, .. }, Some(op)) = (
            self.ty(*receiver),
            self.ty(expr),
            arg_ops.into_iter().next(),
        ) else {
            return self.trap(
                b,
                expr,
                vec!["internal error: a cast of no pointer".to_owned()],
            );
        };
        let step = match &*from {
            same if *same == *to => CastStep::Same,
            Ty::Array { elem, .. } if **elem == *to => CastStep::FirstElement,
            _ => {
                let (from_text, to_text) = hir::ty::display_pair(self.db, &from, &to);
                CastStep::Unfollowable {
                    from: from_text,
                    to: to_text,
                }
            }
        };
        let dest = b.temp(self.ty(expr));
        b.push_assign(dest, ValueExpr::PtrCast { op, step }, expr);
        Operand::Copy(dest.into())
    }

    /// `x.into::<T>()` and `x.try_into::<T>()`: no call. `into` is a
    /// [`ValueExpr::Convert`]; `try_into` tests [`ValueExpr::Fits`] and
    /// builds `Ok` with the converted value, or `Err` of an `OutOfRange`.
    /// The result's type comes from the target, never from the call's
    /// recorded type, which a mismatch replaces with the expected one.
    fn lower_conversion(
        &mut self,
        b: &mut BodyBuilder,
        expr: ExprId,
        callee: ExprId,
        arg_ops: Vec<Operand>,
    ) -> Operand {
        if let Some(trap) = self.member_call_refusal(b, expr, callee) {
            return trap;
        }
        let (Some(&hir::infer::Conversion { fallible, to, .. }), Some(op)) = (
            self.infer.conversion_of_expr.get(expr),
            arg_ops.into_iter().next(),
        ) else {
            // Every way to get here reports a diagnostic, and every such
            // diagnostic traps above.
            return self.trap(
                b,
                expr,
                vec!["internal error: a conversion with no target".to_owned()],
            );
        };
        if !fallible {
            let dest = b.temp(to.ty());
            b.push_assign(dest, ValueExpr::Convert { op, to }, expr);
            return Operand::Copy(dest.into());
        }
        let result = hir::conversion_result(self.db, to.ty());
        let variant = |name: &str| {
            hir::ResolvedVariant::named(self.db, result.decl.clone(), result.args.clone(), name)
        };
        let (Some(ok), Some(err)) = (variant("Ok"), variant("Err")) else {
            return self.trap(
                b,
                expr,
                vec!["internal error: the prelude's `Result` lacks a variant".to_owned()],
            );
        };
        // A nominal struct is its record at runtime, so `OutOfRange` is the
        // empty record (pinned by hir's
        // `the_prelude_out_of_range_is_an_empty_struct`).
        let out_of_range_ty = hir::out_of_range(self.db);
        let dest = b.temp(ok.enum_ty());
        let fits = b.temp(Ty::Bool);
        b.push_assign(fits, ValueExpr::Fits { op: op.clone(), to }, expr);
        let ok_block = b.new_block();
        let out_block = b.new_block();
        let join = b.new_block();
        b.terminate(
            TerminatorKind::SwitchBool {
                discr: Operand::Copy(fits.into()),
                then_block: ok_block,
                else_block: out_block,
            },
            expr,
        );
        b.current = ok_block;
        let converted = b.temp(to.ty());
        b.push_assign(converted, ValueExpr::Convert { op, to }, expr);
        b.push_assign(
            dest,
            variant_aggregate(&ok, vec![Operand::Copy(converted.into())]),
            expr,
        );
        b.terminate(TerminatorKind::Goto { target: join }, expr);
        b.current = out_block;
        let out_of_range = b.temp(Ty::Named(out_of_range_ty));
        b.push_assign(
            out_of_range,
            ValueExpr::Aggregate {
                kind: AggregateKind::Record(Vec::new()),
                ops: Vec::new(),
            },
            expr,
        );
        b.push_assign(
            dest,
            variant_aggregate(&err, vec![Operand::Copy(out_of_range.into())]),
            expr,
        );
        b.terminate(TerminatorKind::Goto { target: join }, expr);
        b.current = join;
        Operand::Copy(dest.into())
    }

    /// The callee operand of a bound-directed member call: the enclosing
    /// body's dictionary parameter for the call's slot and member.
    fn bound_member_callee(&self, call: &hir::infer::BoundMemberCall) -> Option<Operand> {
        self.dict_locals
            .iter()
            .find(|(slot, _)| slot.param_index == call.param_index && slot.trait_ == call.trait_)
            .and_then(|(_, locals)| locals.get(call.member_index as usize))
            .map(|&local| Operand::Copy(local.into()))
    }

    /// Binder index → dense const-only index (what [`Const::ConstParam`]
    /// and `FnValue.const_args` use): type params claim no runtime slot.
    fn const_param_index(&self, binder_index: u32) -> u32 {
        self.own_generics
            .iter()
            .take(binder_index as usize)
            .filter(|param| matches!(param.kind, hir::item_tree::GenericParamKind::Const(_)))
            .count() as u32
    }

    /// The callee operand of a resolved member call: the member item's
    /// value — instantiated with the RECEIVER type's const-argument values
    /// when the owner's binder declares const params (the receiver's type
    /// supplies the OWNER's arguments, which a dot-call never spells; their
    /// values live in the annotation-representable const domain, so they
    /// lower to plain constants — or to a forwarded `ConstParam` read inside
    /// a generic body). Type params need nothing (erasure).
    ///
    /// INVARIANT this rests on: the owner's binder is the LOW-INDEX PREFIX
    /// of a member's (TR10 — `hir::item_data` puts the owner's generics
    /// first and the member's own after them), and only the owner's half can
    /// carry const params, because member-own const parameters are still
    /// refused (`syntax::validation`). So every index `receiver_args` is
    /// asked for lands in the owner prefix, which is what makes
    /// `receiver_args.get(index)` right.
    fn member_callee_operand(
        &mut self,
        b: &mut BodyBuilder,
        expr: ExprId,
        callee: ExprId,
        member: &ItemLoc,
        receiver: ExprId,
    ) -> Operand {
        // Type params need nothing at runtime (erasure), so only an owner
        // binder with CONST params has to read the receiver's arguments.
        if !self.member_owner_has_const_params(member) {
            return Operand::Const(Const::Item(member.clone()));
        }
        // The receiver's type carries the owner's arguments.
        let receiver_args = match self.ty(receiver) {
            Ty::Named(named) => named.args,
            _ => {
                // Inference resolved the member off a Named receiver; a
                // non-Named type here is broken code with its own
                // diagnostics.
                return self.trap(
                    b,
                    expr,
                    "cannot call the member: the receiver's type is broken".to_owned(),
                );
            }
        };
        self.member_value_operand(b, expr, callee, member, &receiver_args)
    }

    /// Whether a member's OWNER binder declares const params — the only
    /// reason a member's fn value needs an instance.
    fn member_owner_has_const_params(&self, member: &ItemLoc) -> bool {
        hir::item_data(self.db, member.to_id(self.db))
            .as_ref()
            .is_some_and(|data| {
                data.generics
                    .iter()
                    .any(|param| matches!(param.kind, hir::item_tree::GenericParamKind::Const(_)))
            })
    }

    /// A member item's fn VALUE at the owner's generic arguments — shared
    /// by dot-calls (whose arguments come from the receiver's type) and
    /// qualified member references (which write them). Const params of the
    /// owner's binder materialize per instance ([`ValueExpr::Instantiate`]);
    /// type params need nothing (erasure).
    fn member_value_operand(
        &mut self,
        b: &mut BodyBuilder,
        expr: ExprId,
        callee: ExprId,
        member: &ItemLoc,
        owner_args: &[hir::GenericArg],
    ) -> Operand {
        if !self.member_owner_has_const_params(member) {
            return Operand::Const(Const::Item(member.clone()));
        }
        let member_id = member.to_id(self.db);
        let generics = hir::item_data(self.db, member_id)
            .as_ref()
            .map(|data| data.generics.clone())
            .unwrap_or_default();
        let receiver_args = owner_args;
        let mut const_args = Vec::new();
        for (index, param) in generics.iter().enumerate() {
            if !matches!(param.kind, hir::item_tree::GenericParamKind::Const(_)) {
                continue;
            }
            let value = match receiver_args.get(index) {
                Some(hir::GenericArg::Const(value)) => value.clone(),
                _ => hir::ConstArgValue::Error,
            };
            let op = match value {
                hir::ConstArgValue::Int(v) => {
                    match hir::ty::const_param_declared_ty(self.db, member_id, index as u32) {
                        Ty::Int(kind) => i128::try_from(v)
                            .ok()
                            .and_then(|v| hir::IntValue::new(kind, v))
                            .map(|iv| Operand::Const(Const::Int(iv))),
                        _ => None,
                    }
                }
                hir::ConstArgValue::Str(s) => Some(Operand::Const(Const::Str(s.to_string()))),
                hir::ConstArgValue::Bool(v) => Some(Operand::Const(Const::Bool(v))),
                hir::ConstArgValue::Char(c) => Some(Operand::Const(Const::Char(c))),
                // The enclosing generic body forwards its own const param
                // (a member calling a sibling member on `Self`).
                hir::ConstArgValue::Param {
                    item,
                    index: binder_index,
                    ..
                } if item == self.loc => Some(Operand::Const(Const::ConstParam(
                    self.const_param_index(binder_index),
                ))),
                _ => None,
            };
            match op {
                Some(op) => const_args.push(op),
                // Broken const arguments carry their diagnostics upstream
                // (at the receiver's type); refuse the call here.
                None => {
                    return self.trap(
                        b,
                        expr,
                        "cannot call the member: the receiver type's const arguments \
                         are broken"
                            .to_owned(),
                    );
                }
            }
        }
        let dest = b.temp(self.ty(callee));
        b.push_assign(
            dest,
            ValueExpr::Instantiate {
                item: member.clone(),
                const_args,
            },
            expr,
        );
        Operand::Copy(dest.into())
    }
}

/// Where a place walk stands ([`LowerCtx::lower_place_projection`]): a
/// MIR place, or a path inside a `static`'s one allocation, which only
/// [`ValueExpr::AddrOfStatic`] names.
enum PlaceBase {
    Place(Place),
    Static {
        item: ItemLoc,
        projection: Vec<crate::ProjElem>,
    },
}

impl PlaceBase {
    fn projection_mut(&mut self) -> &mut Vec<crate::ProjElem> {
        match self {
            PlaceBase::Place(place) => &mut place.projection,
            PlaceBase::Static { projection, .. } => projection,
        }
    }

    /// The MIR place, for a walk that started at one.
    fn into_place(self) -> Place {
        match self {
            PlaceBase::Place(place) => place,
            PlaceBase::Static { .. } => unreachable!("a static-rooted walk ends as a static"),
        }
    }
}

/// What a deref-rooted place chain resolved to — see
/// [`LowerCtx::lower_deref_root`].
enum DerefRoot {
    /// The local the leading `Deref` projection hangs off.
    Local(LocalId),
    /// The deref is broken (a non-pointer receiver) or unguarded (a raw
    /// deref outside `unsafe`): plant these messages, in whatever shape
    /// the caller needs.
    Trap(Vec<String>),
    /// An `{error}`-typed receiver: nothing rooted here is ever
    /// observable, so the place is dropped and lowering stays total.
    Silent,
}

/// A value a pattern meets while a `match`, `let` or parameter lowers.
#[derive(Clone)]
enum PatVal {
    /// What a `ValueExpr` produces: the value itself, or a part read out of
    /// an owned value.
    Owned(Box<ValueExpr>),
    /// Reached through a borrow: the value lives at `place`, rooted at a
    /// pointer's deref. Typed as a borrow of the value, in the flavor
    /// `mutable`; reads through it are blamed on `origin`.
    Borrowed {
        place: Place,
        mutable: bool,
        origin: ExprId,
        /// The struct whose underlying record this place holds, when the
        /// place was reached by unwrapping one: its fields' `shared mut`
        /// flags come from there.
        owner: Option<hir::NamedTy>,
    },
}

/// A [`PatVal`] opened for a pattern that looks inside it.
enum OpenVal {
    Owned(Operand),
    /// At a place no projection follows the deref of.
    Borrowed {
        place: Place,
        mutable: bool,
        origin: ExprId,
        /// As [`PatVal::Borrowed`]'s.
        owner: Option<hir::NamedTy>,
    },
}

impl OpenVal {
    /// The expression a read of this value is blamed on: the scrutinee
    /// through a borrow, where the read is real; else `owned`.
    fn origin(&self, owned: ExprId) -> ExprId {
        match self {
            OpenVal::Owned(_) => owned,
            OpenVal::Borrowed { origin, .. } => *origin,
        }
    }
}

/// One arm still in the running in a `match` decision tree: its patterns
/// left to test, one per column, `None` where a wildcard stands in.
#[derive(Clone)]
struct MatchRow {
    pats: Vec<Option<PatId>>,
    arm: usize,
}

/// One part of the scrutinee a decision tree can test.
#[derive(Clone)]
struct MatchCol {
    val: PatVal,
    /// The type a pattern on this part meets.
    ty: Ty,
    /// Where reads of the part are blamed.
    origin: ExprId,
}

/// The fixed ends of one `match`'s decision tree.
struct MatchTree<'a> {
    expr: ExprId,
    arm_blocks: &'a [BlockId],
    /// Where a value no arm matches goes, made on first use.
    fail: Option<BlockId>,
}

impl MatchTree<'_> {
    fn fail(&mut self, b: &mut BodyBuilder) -> BlockId {
        *self.fail.get_or_insert_with(|| b.new_block())
    }
}

/// `index` as a `usize` constant.
fn usize_const(index: usize) -> Const {
    hir::IntValue::new(hir::IntKind::Usize, index as i128).map_or(Const::Unit, Const::Int)
}

/// One live `loop` during lowering: where `continue` goes (the header),
/// where `break` goes (the exit), and the local carrying the loop's value.
#[derive(Clone, Copy)]
struct LoopFrame {
    header: BlockId,
    exit: BlockId,
    result: LocalId,
    /// How many storage scopes were open when the loop was entered.
    scope_depth: usize,
}

struct BodyBuilder {
    locals: Arena<LocalData>,
    blocks: Arena<BlockData>,
    params: Vec<LocalId>,
    local_for_binding: FxHashMap<BindingId, LocalId>,
    ret: LocalId,
    entry: BlockId,
    current: BlockId,
    /// The loops currently being lowered, innermost last. Lives on the
    /// *builder* — one per MIR body — so `fn` literals and `const` blocks
    /// (which lower to bodies of their own) reset it structurally: a
    /// `break` in them can never target a block of the enclosing body.
    loop_frames: Vec<LoopFrame>,
    /// The expression this body was built from; its block is the frame.
    body_expr: ExprId,
    /// The open storage scopes, innermost last, each with the locals it
    /// has declared so far.
    scopes: Vec<(Scope, Vec<LocalId>)>,
    /// Origin for the placeholder terminators of fresh blocks.
    fallback_origin: ExprId,
    /// See [`MirBody::deferred_borrows`].
    deferred_borrows: Vec<DeferredBorrow>,
    /// See [`MirBody::index_steps`].
    index_steps: Vec<crate::IndexStep>,
}

/// Every parameter pattern of `body`'s `fn` literals, nested ones included,
/// mapped to the body of the `fn` it belongs to.
fn param_pats(body: &Body) -> FxHashMap<PatId, ExprId> {
    let roots = body.exprs.iter().filter_map(|(_, data)| match data {
        ExprData::FnLiteral {
            params,
            body: fn_body,
            ..
        } => Some(params.iter().map(|param| (param.pat, *fn_body))),
        _ => None,
    });
    pat_owners(body, roots.flatten())
}

/// Every pattern in a match arm, the arm's own included, mapped to the
/// arm's pattern.
fn arm_owners(body: &Body) -> FxHashMap<PatId, PatId> {
    pat_owners(body, match_arm_pats(body).map(|arm| (arm, arm)))
}

/// Every match arm's pattern in `body`.
fn match_arm_pats(body: &Body) -> impl Iterator<Item = PatId> + '_ {
    let arms = body.exprs.iter().filter_map(|(_, data)| match data {
        ExprData::Match { arms, .. } => Some(arms.iter().map(|arm| arm.pat)),
        _ => None,
    });
    arms.flatten()
}

/// Each root pattern and every pattern nested in it, mapped to the root's
/// owner.
fn pat_owners<T: Copy>(
    body: &Body,
    roots: impl IntoIterator<Item = (PatId, T)>,
) -> FxHashMap<PatId, T> {
    let mut out = FxHashMap::default();
    let mut stack: Vec<_> = roots.into_iter().collect();
    while let Some((pat, owner)) = stack.pop() {
        out.insert(pat, owner);
        stack.extend(body.children(pat).map(|sub| (sub, owner)));
    }
    out
}

/// The enum value `variant`'s constructor builds from `ops`, its payload.
fn variant_aggregate(variant: &hir::ResolvedVariant, ops: Vec<Operand>) -> ValueExpr {
    ValueExpr::Aggregate {
        kind: AggregateKind::Variant {
            decl: variant.decl.clone(),
            index: variant.index,
            variant: variant.name.to_string(),
        },
        ops,
    }
}

impl BodyBuilder {
    fn new(ret_ty: Ty, origin: ExprId) -> BodyBuilder {
        let mut locals = Arena::default();
        let ret = locals.alloc(LocalData {
            ty: ret_ty.erase_regions(),
            name: None,
            binding: None,
            addressable: false,
            read_only: None,
            test_only: false,
            points_into: None,
        });
        let mut blocks = Arena::default();
        let entry = blocks.alloc(BlockData {
            statements: Vec::new(),
            terminator: Terminator {
                kind: TerminatorKind::Unreachable,
                origin,
            },
        });
        BodyBuilder {
            locals,
            blocks,
            params: Vec::new(),
            local_for_binding: FxHashMap::default(),
            ret,
            entry,
            current: entry,
            loop_frames: Vec::new(),
            body_expr: origin,
            scopes: Vec::new(),
            fallback_origin: origin,
            deferred_borrows: Vec::new(),
            index_steps: Vec::new(),
        }
    }

    /// Where the next statement of the current block goes.
    fn point(&self) -> (BlockId, usize) {
        (self.current, self.blocks[self.current].statements.len())
    }

    /// Register a local with the innermost open storage scope. With none
    /// open it belongs to the frame.
    fn declare(&mut self, local: LocalId) {
        if let Some((_, locals)) = self.scopes.last_mut() {
            locals.push(local);
        }
    }

    /// End the storage of every scope from `depth` up, innermost first, at
    /// `origin`. The scopes stay open.
    fn push_storage_dead_from(&mut self, depth: usize, origin: ExprId) {
        let dying: Vec<(LocalId, Scope)> = self.scopes[depth..]
            .iter()
            .rev()
            .flat_map(|(scope, locals)| locals.iter().rev().map(|local| (*local, *scope)))
            .collect();
        for (local, scope) in dying {
            self.blocks[self.current].statements.push(Statement {
                kind: StatementKind::StorageDead { local, scope },
                origin,
            });
        }
    }

    /// End the innermost scope's storage at `exit` and close it.
    fn close_scope(&mut self, exit: ExprId) {
        self.push_storage_dead_from(self.scopes.len() - 1, exit);
        self.scopes.pop();
    }

    fn new_block(&mut self) -> BlockId {
        self.blocks.alloc(BlockData {
            statements: Vec::new(),
            terminator: Terminator {
                kind: TerminatorKind::Unreachable,
                origin: self.fallback_origin,
            },
        })
    }

    fn temp(&mut self, ty: Ty) -> LocalId {
        self.alloc_local(LocalData {
            ty,
            name: None,
            binding: None,
            addressable: false,
            read_only: None,
            test_only: false,
            points_into: None,
        })
    }

    /// THE local-allocation chokepoint, and the second half of the region
    /// boundary (`LowerCtx::ty` is the first). Every local's type is erased
    /// here, so a type that reached MIR by any route — a binding's inferred
    /// type, a pattern slot, a synthesized constructor parameter — arrives
    /// region-free. One function, so "did we erase on this path?" is never
    /// a question anyone has to re-answer.
    fn alloc_local(&mut self, mut data: LocalData) -> LocalId {
        data.ty = data.ty.erase_regions();
        self.locals.alloc(data)
    }

    fn push_assign(&mut self, dest: impl Into<Place>, value: ValueExpr, origin: ExprId) {
        self.blocks[self.current].statements.push(Statement {
            kind: StatementKind::Assign {
                dest: dest.into(),
                value,
            },
            origin,
        });
    }

    fn terminate(&mut self, kind: TerminatorKind, origin: ExprId) {
        self.blocks[self.current].terminator = Terminator { kind, origin };
    }
}

/// Which flavor of pointer a place walk mints. The place rules are
/// identical for both — see [`LowerCtx::lower_addr_of_flavored`] — so the
/// distinction lives here, in one two-armed constructor, rather than being
/// smeared across the walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PtrFlavor {
    /// `.&raw` — by-access semantics, no aliasing node.
    Raw,
    /// `.&` / `.&mut` — a safe borrow, which mints an aliasing-tree node.
    Borrow { mutable: bool },
}

/// What an element step `a[i]` is reached for, which decides how it is
/// checked: through `index`, through `index_mut`, or, for a raw pointer,
/// a bounds check that borrows nothing.
#[derive(Clone, Copy)]
enum ElementAccess {
    Read,
    Write,
    Raw,
}

impl PtrFlavor {
    fn element_access(self) -> ElementAccess {
        match self {
            PtrFlavor::Raw => ElementAccess::Raw,
            PtrFlavor::Borrow { mutable: false } => ElementAccess::Read,
            PtrFlavor::Borrow { mutable: true } => ElementAccess::Write,
        }
    }

    fn address_of(self, place: Place) -> ValueExpr {
        match self {
            PtrFlavor::Raw => ValueExpr::AddrOf { place },
            PtrFlavor::Borrow { mutable } => ValueExpr::Borrow { mutable, place },
        }
    }
}

/// The message, or the messages, a trap site carries.
trait Messages {
    fn into_messages(self) -> Vec<String>;
}

impl Messages for String {
    fn into_messages(self) -> Vec<String> {
        vec![self]
    }
}

impl Messages for Vec<String> {
    fn into_messages(self) -> Vec<String> {
        self
    }
}

/// A place chain's links from the root outward, the order they evaluate
/// in: `a`, `a.b`, then `a.b.c` for `a.b.c`.
fn root_outward(root: ExprId, chain: &[ExprId]) -> impl Iterator<Item = ExprId> + '_ {
    std::iter::once(root).chain(chain.iter().rev().copied())
}

/// Adds `message` to the traps planted at `site`.
fn push_trap<K: std::hash::Hash + Eq>(
    traps: &mut FxHashMap<K, Vec<String>>,
    site: K,
    message: String,
) {
    traps.entry(site).or_default().push(message);
}

/// A call's operands in the order lowering evaluates them (G24): the
/// receiver first when the call resolved to a dot-callable member, then
/// the written arguments. `callee` is the callee expression when it is
/// evaluated as a value before them; a member call evaluates none.
pub(crate) struct CallShape<'a> {
    pub callee: Option<ExprId>,
    pub receiver: Option<ExprId>,
    args: &'a [ExprId],
}

impl CallShape<'_> {
    pub fn operands(&self) -> impl Iterator<Item = ExprId> + '_ {
        self.receiver.into_iter().chain(self.args.iter().copied())
    }
}

/// The [`CallShape`] of `call`, an [`ExprData::Call`]: lowering's own
/// rule, so a quick fix that reorders operands sees the order that runs.
pub(crate) fn call_operands<'a>(
    body: &'a Body,
    infer: &InferenceResult,
    call: ExprId,
) -> CallShape<'a> {
    let ExprData::Call { callee, args, .. } = &body.exprs[call] else {
        unreachable!("`call_operands` is asked only about calls");
    };
    let receiver = || match &body.exprs[*callee] {
        ExprData::Field { receiver, .. } => *receiver,
        _ => unreachable!("a dot-call resolution is recorded only on a field-access callee"),
    };
    let (callee, receiver) = if let Some(bound) = infer.bound_member_of_expr.get(call) {
        (None, bound.dot_form.then(receiver))
    } else if infer.qualified_member_of_expr.get(call).is_some() {
        (None, None)
    } else if infer.builtin_member_of_expr.get(call).is_some()
        || infer.member_of_expr.get(call).is_some()
    {
        (None, Some(receiver()))
    } else {
        (Some(*callee), None)
    };
    CallShape {
        callee,
        receiver,
        args,
    }
}
