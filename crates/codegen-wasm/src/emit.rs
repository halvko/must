//! MIR → WebAssembly: one function body per monomorphized instance.
//!
//! **Control flow.** MIR is an unstructured CFG; WebAssembly is
//! structured. Rather than a relooper, this backend uses the
//! always-correct fallback: one `loop` whose body is a `br_table` dispatch
//! over a block counter, with every MIR basic block sitting between two
//! `end`s. Every MIR edge costs a store to the counter and a branch.
//! Correct, obvious, and slow — the first thing a pre-mono LIR (P08) would
//! replace, by structuring control flow before it ever reaches a backend.
//!
//! **Values.** Every value is a run of consecutive `i64` locals (see
//! `layout.rs`). Reads produce "a base local index plus a slot offset";
//! writes pop the value into scratch locals and copy it into place.
//!
//! **Borrowed places live in memory.** A local whose place is borrowed
//! lives in its function's frame on a shadow stack in linear memory, and a
//! borrowed `static` in the module's static data. A borrow is the
//! referent's byte address; a place through one (`r.*`, `r.*[i]`) is
//! address arithmetic plus loads and stores at each scalar's width, in the
//! target's byte layout (`layout::memory`). There is no runtime aliasing
//! check: the static loan check is the fence (M14).
//!
//! **Traps.** A trap writes its reason's index into the exported
//! `trap_code` global and executes `unreachable`. The global survives the
//! trap, so a host can ask *which* trap fired and compare it against what
//! the interpreter would have said.

use base_db::Db;
use eval::Value;
use hir::body::BinOp;
use hir::{ExprId, IntKind, ItemLoc, Scalar, Ty};
use mir::{
    AggregateKind, BlockId, Const, LocalId, MirBody, Operand, Place, ProjElem, StatementKind,
    TerminatorKind, ValueExpr,
};

use std::sync::Arc;

use rustc_hash::FxHashMap;

use crate::layout::{self, EqSlot, ForeignSignature, ForeignSlot, MemLayout, Piece, Unsupported};
use crate::mono::{CallTarget, InstanceKey, Mono, PointerOp, Refusal};
use crate::wasm::{FuncBody, ValType};
use crate::{StaticData, TrapKey, TrapKind, Traps};

/// Where a value's slots come from.
enum Src {
    /// A run of wasm locals starting at this index.
    Locals(u32),
    /// Compile-time slots.
    Consts(Vec<i64>),
}

/// Where a memory-resident place starts: an `i64` local holding a base
/// address, plus a static byte offset from it.
#[derive(Clone, Copy)]
struct Addr {
    base: u32,
    offset: u32,
}

/// Where a projection walk is: in wasm locals until the first deref (or
/// never, for a place rooted in memory), in memory after.
enum At {
    Locals(u32),
    Memory(Addr),
}

/// An index operand, resolved by [`Emitter::checked_index`].
enum Checked {
    /// A compile-time index inside the array.
    InRange(u32),
    /// A compile-time index outside it: the trap is already emitted.
    Trapped,
    /// A runtime index, bounds-checked, in this `i64` local.
    Runtime(u32),
}

/// The locals of `mir` whose place is borrowed or has its address taken —
/// the ones that need an address, and so a frame slot. MIR already marks
/// them `addressable` (a borrow through a deref, `r.*.f.&` or
/// `p.*.f.&raw`, names memory that already has an address, so it marks
/// nothing).
pub fn borrowed_locals(mir: &MirBody) -> Vec<bool> {
    mir.locals
        .iter()
        .map(|(_, local)| local.addressable)
        .collect()
}

/// Whether a place lives in memory: its root is a frame slot, or it goes
/// through a deref.
fn in_memory(ctx: &Ctx<'_>, place: &Place) -> bool {
    ctx.frame[raw(place.local)].is_some()
        || place
            .projection
            .iter()
            .any(|elem| matches!(elem, ProjElem::Deref))
}

/// What `dangling()` answers: nothing may be read or written through it,
/// so any `usize` address will do (M03 lets it equal a live one).
const DANGLING: i64 = 0xFFFF_FFF8;

/// Bytes per wasm memory page.
const PAGE_BYTES: i64 = 65_536;

/// The slots a direct call passes and gets back.
#[derive(Clone, Copy)]
enum CallSignature<'a> {
    /// A function of this module: `i64` slots both ways.
    Module { params: u32, results: u32 },
    /// An `extern` import or an exported function: each slot at the
    /// target's width.
    Foreign(&'a ForeignSignature),
}

pub struct Emitter<'a, 'db> {
    pub mono: &'a mut Mono<'db>,
    pub data: &'a mut StaticData,
    pub traps: &'a mut Traps,
    /// Function index of the imported `print`, declared iff a reachable
    /// body prints.
    pub print: Option<u32>,
    /// Function index of the generated `str_eq` helper.
    pub str_eq: u32,
    /// Global index of `trap_code`.
    pub trap_global: u32,
    /// Globals holding a runtime-computed panic message, as
    /// `(offset, length)` into the module's memory.
    pub panic_offset: u32,
    pub panic_len: u32,
    /// Function index per registered instance, by registration order.
    pub func_indices: &'a [u32],
    /// Global index of the shadow stack's `stack_pointer`; declared iff
    /// `borrowed` marks any local.
    pub stack_pointer: Option<u32>,
    /// [`borrowed_locals`] per registered instance, by registration order.
    pub borrowed: &'a [Vec<bool>],
    /// Function index per `extern` ITEM, keyed by the name the module imports
    /// under — the declaring `static`'s own name. Declared before any
    /// defined function (imports own the low index space), so this map is
    /// complete before the first body is written.
    pub extern_imports: &'a FxHashMap<hir::ExternLink, u32>,
    /// The boundary signature of each instance an `export` item names. It
    /// is compiled at the target's widths, as the host calls it, and the
    /// module's own calls to it use the same signature.
    pub exported: &'a FxHashMap<InstanceKey, ForeignSignature>,
}

/// Per-function emission state.
struct Ctx<'db> {
    key: InstanceKey,
    loc: ItemLoc,
    mir: &'db MirBody,
    locals: Vec<Ty>,
    /// First wasm local of each MIR local.
    base: Vec<u32>,
    slots: Vec<u32>,
    /// Where each borrowed local's frame slot is (the frame base local plus
    /// a byte offset); `None` for a local that lives in wasm locals.
    frame: Vec<Option<Addr>>,
    /// How each borrowed local's value is laid out in its frame slot.
    frame_memory: Vec<Option<Arc<MemLayout>>>,
    /// The `i64` local holding this call's frame base, which every
    /// `Return` pops back into the stack pointer.
    fp: Option<u32>,
    body: FuncBody,
    pc: u32,
    block_count: u32,
    /// How deep the emitter currently is inside blocks opened *within*
    /// the current MIR block's code (each one shifts branch depths).
    depth: u32,
    /// Which MIR block is being emitted (fixes the depth of the dispatch
    /// loop from here).
    current: u32,
    /// Reusable `i64` scratch locals, and how many of them are claimed by
    /// the statement being emitted.
    scratch: Vec<u32>,
    scratch_used: u32,
    /// The result slot of an exported instance, which `Return` hands back
    /// at its target width.
    foreign_result: Option<ForeignSlot>,
}

impl<'db> Ctx<'db> {
    fn ty(&self, local: LocalId) -> Ty {
        self.locals[raw(local)].clone()
    }

    /// Branch depth of the dispatch `loop` from the current position.
    fn loop_depth(&self) -> u32 {
        (self.block_count - 1 - self.current) + self.depth
    }

    fn claim_scratch(&mut self, count: u32) -> u32 {
        if count == 0 {
            return 0;
        }
        while self.scratch.len() < (self.scratch_used + count) as usize {
            let index = self.body.local(ValType::I64);
            self.scratch.push(index);
        }
        let first = self.scratch[self.scratch_used as usize];
        self.scratch_used += count;
        // The pool is allocated in order, so a claim is contiguous.
        first
    }
}

impl<'a, 'db> Emitter<'a, 'db> {
    fn db(&self) -> &'db dyn Db {
        self.mono.db
    }

    /// The wasm signature of an instance: parameters are the value
    /// parameters' slots (dictionary parameters have none — they are gone),
    /// results are the return type's slots.
    pub fn signature(
        &mut self,
        key: &InstanceKey,
    ) -> Result<(Vec<ValType>, Vec<ValType>), Refusal> {
        let analysis = self.mono.analyze(key);
        let mir = &mir::mir_checked(self.db(), key.func.value.item.to_id(self.db())).bodies
            [key.func.value.body];
        let entry_expr = mir.blocks[mir.entry].terminator.origin;
        let slots = |local| {
            layout::slots(self.db(), &analysis.locals[raw(local)])
                .map_err(|err| Refusal::from_layout(err, &key.func.value.item, entry_expr))
        };
        let widths = (mir.params.iter())
            .map(|&param| slots(param))
            .collect::<Result<Vec<_>, _>>()?;
        let count = slots(mir.return_local())?;
        let Some(foreign) = self.exported.get(key) else {
            let params = vec![ValType::I64; widths.iter().sum::<u32>() as usize];
            return Ok((params, vec![ValType::I64; count as usize]));
        };
        // Both views come from the one declared signature, so each value's
        // slots agree unless this backend lays a type out two ways.
        let one_slot = |slot: Option<ForeignSlot>| u32::from(slot.is_some());
        let agree = widths.len() == foreign.params.len()
            && (widths.iter().zip(&foreign.params)).all(|(&width, &slot)| width == one_slot(slot))
            && count == one_slot(foreign.result);
        if !agree {
            return Err(Refusal::new(
                "an `export` whose signature is laid out two ways (that is a bug in the wasm \
                 backend, not in your program)",
                &key.func.value.item,
                entry_expr,
            ));
        }
        Ok((foreign.param_types(), foreign.result_types()))
    }

    /// Emit the body of `key`, the instance registered `index`-th.
    pub fn emit(&mut self, key: &InstanceKey, index: usize) -> Result<FuncBody, Refusal> {
        let analysis = self.mono.analyze(key);
        let loc = key.func.value.item.clone();
        let mir = &mir::mir_checked(self.db(), loc.to_id(self.db())).bodies[key.func.value.body];
        let entry_expr = mir.blocks[mir.entry].terminator.origin;

        let count = mir.locals.len();
        let borrowed = &self.borrowed[index];
        let mut base = vec![0u32; count];
        let mut slots = vec![0u32; count];
        let mut frame = vec![None; count];
        let mut frame_memory = vec![None; count];
        let mut frame_bytes: u32 = 0;
        let mut next = 0;
        for param in &mir.params {
            let width = layout::slots(self.db(), &analysis.locals[raw(param)])
                .map_err(|err| Refusal::from_layout(err, &loc, entry_expr))?;
            base[raw(param)] = next;
            slots[raw(param)] = width;
            next += width;
        }
        let mut body = FuncBody::new(next);
        for (id, _) in mir.locals.iter() {
            if mir.params.contains(&id) {
                continue;
            }
            // Blame a local the backend cannot lay out where it is first
            // written — the `let` a reader would look at — rather than at
            // the top of the function.
            let width = layout::slots(self.db(), &analysis.locals[raw(id)]).map_err(|err| {
                Refusal::from_layout(err, &loc, local_origin(mir, id, entry_expr))
            })?;
            slots[raw(id)] = width;
            if borrowed[raw(id)] {
                continue;
            }
            if width > 0 {
                let first = body.local(ValType::I64);
                for _ in 1..width {
                    body.local(ValType::I64);
                }
                base[raw(id)] = first;
            }
        }
        // An exported instance takes a narrow parameter at its target width:
        // it is widened, on entry, into an `i64` local the body reads.
        let foreign = self.exported.get(key);
        let mut widened = Vec::new();
        if let Some(foreign) = foreign {
            for (param, slot) in mir.params.iter().zip(&foreign.params) {
                // `signature` checked that a slot's parameter is one slot.
                let Some(slot @ ForeignSlot::Narrow { .. }) = *slot else {
                    continue;
                };
                let local = body.local(ValType::I64);
                widened.push((base[raw(param)], local, slot));
                base[raw(param)] = local;
            }
        }
        // Frame slots, in local order. A borrowed parameter arrives in wasm
        // locals like any other and is copied into its slot on entry.
        let fp = borrowed.contains(&true).then(|| body.local(ValType::I64));
        // Each at its alignment; the frame's size keeps the stack pointer
        // aligned for the next one.
        let too_large = |id| {
            Refusal::new(
                "a function whose borrowed locals need more than 4GiB of frame",
                &loc,
                local_origin(mir, id, entry_expr),
            )
        };
        for (id, _) in mir.locals.iter() {
            if let (true, Some(fp)) = (borrowed[raw(id)], fp) {
                let memory =
                    layout::memory(self.db(), &analysis.locals[raw(id)]).map_err(|err| {
                        Refusal::from_layout(err, &loc, local_origin(mir, id, entry_expr))
                    })?;
                let offset = (frame_bytes.checked_next_multiple_of(memory.align))
                    .ok_or_else(|| too_large(id))?;
                frame[raw(id)] = Some(Addr { base: fp, offset });
                frame_bytes = (offset.checked_add(memory.size)).ok_or_else(|| too_large(id))?;
                frame_memory[raw(id)] = Some(Arc::new(memory));
            }
        }
        let frame_bytes = (frame_bytes.checked_next_multiple_of(layout::STACK_ALIGN))
            .ok_or_else(|| too_large(mir.return_local()))?;
        let pc = body.local(ValType::I32);

        let mut ctx = Ctx {
            key: key.clone(),
            loc,
            mir,
            locals: analysis.locals.clone(),
            base,
            slots,
            frame,
            frame_memory,
            fp,
            body,
            pc,
            block_count: mir.blocks.len() as u32,
            depth: 0,
            current: 0,
            scratch: Vec::new(),
            scratch_used: 0,
            foreign_result: foreign.and_then(|foreign| foreign.result),
        };

        for (param, local, slot) in widened {
            ctx.body.local_get(param);
            slot.emit_from_foreign(&mut ctx.body);
            ctx.body.local_set(local);
        }
        if let Some(fp) = fp {
            self.prologue(&mut ctx, fp, frame_bytes);
        }

        // pc = entry block
        ctx.body.i32_const(raw(mir.entry) as i32);
        ctx.body.local_set(ctx.pc);
        ctx.body.loop_void();
        for _ in 0..ctx.block_count {
            ctx.body.block_void();
        }
        // The innermost block holds only the dispatch.
        ctx.body.block_void();
        ctx.body.local_get(ctx.pc);
        // Inside the dispatch block, label 0 is the dispatch block
        // itself, so MIR block `i` is label `i + 1`.
        let targets: Vec<u32> = (0..ctx.block_count).map(|index| index + 1).collect();
        ctx.body.br_table(&targets, 1);
        ctx.body.end();
        ctx.body.unreachable();

        for (block_id, block) in mir.blocks.iter() {
            // Close this block's `block`, landing at its code.
            ctx.body.end();
            ctx.current = raw(block_id) as u32;
            ctx.depth = 0;
            for statement in &block.statements {
                ctx.scratch_used = 0;
                self.statement(&mut ctx, &statement.kind, statement.origin)?;
            }
            ctx.scratch_used = 0;
            self.terminator(
                &mut ctx,
                block_id,
                &block.terminator.kind,
                block.terminator.origin,
            )?;
        }
        // Close the dispatch loop. Falling out of it is unreachable: every
        // block's code ends in a branch, a return or a trap.
        ctx.body.end();
        ctx.body.unreachable();
        Ok(ctx.body)
    }

    /// Claim this call's frame on the shadow stack — growing memory when
    /// the frame does not fit, and trapping when the engine will not grow
    /// it — then copy borrowed parameters into their slots.
    fn prologue(&mut self, ctx: &mut Ctx<'db>, fp: u32, frame_bytes: u32) {
        let sp = self
            .stack_pointer
            .expect("`compile` declares the stack pointer whenever a body borrows a local");
        let top = ctx.body.local(ValType::I64);
        ctx.body.global_get(sp);
        ctx.body.local_tee(fp);
        ctx.body.i64_const(i64::from(frame_bytes));
        ctx.body.i64_add();
        ctx.body.local_tee(top);
        ctx.body.global_set(sp);
        // Does the frame's end lie past the memory's end?
        ctx.body.local_get(top);
        ctx.body.memory_size();
        ctx.body.i64_extend_i32_u();
        ctx.body.i64_const(PAGE_BYTES);
        ctx.body.i64_mul();
        ctx.body.i64_gt_u();
        ctx.body.if_void();
        // Grow by the pages still missing.
        ctx.body.local_get(top);
        ctx.body.i64_const(PAGE_BYTES - 1);
        ctx.body.i64_add();
        ctx.body.i64_const(PAGE_BYTES);
        ctx.body.i64_div_u();
        ctx.body.memory_size();
        ctx.body.i64_extend_i32_u();
        ctx.body.i64_sub();
        ctx.body.i32_wrap_i64();
        ctx.body.memory_grow();
        ctx.body.i32_const(-1);
        ctx.body.i32_eq();
        ctx.body.if_void();
        let trap = self.traps.intern_key(TrapKey::StackOverflow);
        self.trap(ctx, trap);
        ctx.body.end();
        ctx.body.end();
        for param in &ctx.mir.params {
            if let (Some(addr), Some(memory)) =
                (ctx.frame[raw(param)], ctx.frame_memory[raw(param)].clone())
            {
                let base = ctx.base[raw(param)];
                self.store_memory(ctx, addr, base, &memory);
            }
        }
    }

    // --- statements ------------------------------------------------------

    fn statement(
        &mut self,
        ctx: &mut Ctx<'db>,
        kind: &StatementKind,
        origin: ExprId,
    ) -> Result<(), Refusal> {
        let StatementKind::Assign { dest, value } = kind else {
            // A storage end emits nothing: every local has its own wasm
            // local for the whole function. It is the point at which a
            // slot could be handed to another local instead.
            return Ok(());
        };
        let dest_ty = self.place_ty(ctx, dest, origin)?;
        let width = self.slots(ctx, &dest_ty, origin)?;
        let pushed = self.value_expr(ctx, value, &dest_ty, width, origin)?;
        // Deferred-error MIR can put a value of one shape where another
        // was expected (the program already has a diagnostic). Reconcile
        // rather than emit an ill-formed module.
        for _ in width..pushed {
            ctx.body.drop_();
        }
        for _ in pushed..width {
            ctx.body.i64_const(0);
        }
        // The value is on the stack; the destination's own index operands
        // are resolved after it — the interpreter's order.
        let scratch = ctx.claim_scratch(width);
        for slot in (0..width).rev() {
            ctx.body.local_set(scratch + slot);
        }
        self.store_place(ctx, dest, scratch, &dest_ty, width, origin)
    }

    // --- value expressions -----------------------------------------------

    fn value_expr(
        &mut self,
        ctx: &mut Ctx<'db>,
        value: &ValueExpr,
        dest_ty: &Ty,
        width: u32,
        origin: ExprId,
    ) -> Result<u32, Refusal> {
        match value {
            ValueExpr::Use(op) => {
                let (src, ty) = self.operand(ctx, op, origin)?;
                let count = self.slots(ctx, &ty, origin)?;
                self.push_range(ctx, &src, 0, count, origin)?;
                Ok(count)
            }
            ValueExpr::BinaryOp(op, l, r) => {
                self.binary(ctx, *op, l, r, origin)?;
                Ok(1)
            }
            ValueExpr::UnaryNeg(op) => {
                self.negate(ctx, op, origin)?;
                Ok(1)
            }
            // Every integer and `char` is one `i64` slot holding its value
            // (a `u64` as its bit pattern), so a value that fits its
            // target is already that target's slot.
            ValueExpr::Convert { op, .. } => {
                let (src, _) = self.operand(ctx, op, origin)?;
                self.push_range(ctx, &src, 0, 1, origin)?;
                Ok(1)
            }
            // A pointer is one address slot whatever it points at, and
            // element 0 of an array is at the array's address.
            ValueExpr::PtrCast { op, .. } => {
                let (src, _) = self.operand(ctx, op, origin)?;
                self.push_range(ctx, &src, 0, 1, origin)?;
                Ok(1)
            }
            ValueExpr::Fits { op, to } => {
                self.fits(ctx, op, *to, origin)?;
                Ok(1)
            }
            ValueExpr::Aggregate {
                kind: AggregateKind::Variant { index, .. },
                ops,
            } => self.variant(ctx, ops, *index, dest_ty, width, origin),
            // Records and arrays are the same thing here: slots
            // concatenate in the aggregate's canonical order, which IS the
            // order MIR hands the operands over in (records sorted by name,
            // elements positional).
            ValueExpr::Aggregate { ops, .. } => {
                let mut total = 0;
                for op in ops {
                    let (src, ty) = self.operand(ctx, op, origin)?;
                    let count = self.slots(ctx, &ty, origin)?;
                    self.push_range(ctx, &src, 0, count, origin)?;
                    total += count;
                }
                Ok(total)
            }
            ValueExpr::Field { base, index } => {
                let (src, ty) = self.operand(ctx, base, origin)?;
                let read = layout::field(self.db(), &ty, *index)
                    .map_err(|err| self.refuse(ctx, err, origin))?;
                let count = match read.ty() {
                    // Records and named structs: the field's own type says
                    // how wide the read is.
                    Some(field_ty) => self.slots(ctx, field_ty, origin)?,
                    // An enum's payload column. Which variant this
                    // arm matched is not in MIR, so the element's type is
                    // unknowable here — but the DESTINATION's type is
                    // exactly that element's type (it is the binding the
                    // arm introduced), and a payload element always starts
                    // at its column offset. So the destination sizes the
                    // read: sizing it from the first variant that
                    // *declares* the position would under-read whenever a
                    // later variant is wider — see
                    // `a_tagged_enum_payload_read_is_sized_by_its_binding_not_by_variant_order`
                    // in tests/differential.rs.
                    None => width,
                };
                self.push_range(ctx, &src, read.offset(), count, origin)?;
                Ok(count)
            }
            ValueExpr::Index { base, index } => {
                let (src, ty) = self.operand(ctx, base, origin)?;
                let (_, element_width, len) =
                    layout::element(self.db(), &ty).map_err(|err| self.refuse(ctx, err, origin))?;
                let element = self.index_into(ctx, &src, index, element_width, len, origin)?;
                self.push_range(ctx, &Src::Locals(element), 0, element_width, origin)?;
                Ok(element_width)
            }
            // `[e; N]`: N copies. The count is a compile-time value by
            // checking, so it is materialized here, not looped over.
            ValueExpr::Repeat { elem, count } => {
                let times = match self.const_int(ctx, count)? {
                    Some(value) => value,
                    None => {
                        return Err(Refusal::new(
                            "an array repeat count that is not a compile-time value",
                            &ctx.loc,
                            origin,
                        ));
                    }
                };
                let (src, ty) = self.operand(ctx, elem, origin)?;
                let each = self.slots(ctx, &ty, origin)?;
                for _ in 0..times {
                    self.push_range(ctx, &src, 0, each, origin)?;
                }
                Ok(each * times as u32)
            }
            // A function value: zero slots. Monomorphization already
            // recorded which function this is.
            ValueExpr::Instantiate { .. } => Ok(0),
            // `S.&` / `S.&raw` (and `S.f.&`, `S[i].&raw`): the static's
            // one place, its baked value in the module's static data.
            // Safe code never writes there (`.&mut` of a static is
            // rejected upstream). A raw pointer may write its `shared mut`
            // fields (#186); any other write through one is undefined
            // behavior.
            ValueExpr::AddrOfStatic { item, projection } => {
                let ty = hir::signature(self.db(), item.to_id(self.db()));
                let offset = self.static_place(ctx, item, &ty, origin)?;
                let base = ctx.claim_scratch(1);
                ctx.body.i64_const(i64::from(offset));
                ctx.body.local_set(base);
                let addr =
                    self.project_memory(ctx, Addr { base, offset: 0 }, ty, projection, origin)?;
                self.push_address(ctx, addr);
                Ok(1)
            }
            // The referent's address. Every borrowed place is in memory:
            // its root is a frame slot (`borrowed_locals`), or it leads
            // with a deref and so is already somewhere a pointer points.
            // A `.&raw` is a plain address too: the interpreter's aliasing
            // checks have no compiled counterpart.
            ValueExpr::Borrow { place, .. } | ValueExpr::AddrOf { place } => {
                let Some(addr) = self.place_address(ctx, place, origin)? else {
                    return Err(Refusal::new(
                        "a borrow of a place with no address (that is a bug in the wasm \
                         backend, not in your program)",
                        &ctx.loc,
                        origin,
                    ));
                };
                self.push_address(ctx, addr);
                Ok(1)
            }
        }
    }

    /// A variant constructor's enum value: the tag, then each payload
    /// operand in its column, zero-filling everything the variant does not
    /// occupy.
    fn variant(
        &mut self,
        ctx: &mut Ctx<'db>,
        ops: &[Operand],
        index: u32,
        dest_ty: &Ty,
        width: u32,
        origin: ExprId,
    ) -> Result<u32, Refusal> {
        // The layout is read off the DESTINATION type (X10), which is the
        // enum; each payload operand's own type sizes its column's fill.
        let enum_layout =
            layout::enum_layout(self.db(), dest_ty).map_err(|err| self.refuse(ctx, err, origin))?;
        ctx.body.i64_const(i64::from(index));
        let mut emitted = 1;
        for position in 0..enum_layout.columns.len() {
            let column_width = enum_layout.column_width(position);
            let mut written = 0;
            if let Some(op) = ops.get(position) {
                let (src, ty) = self.operand(ctx, op, origin)?;
                written = self.slots(ctx, &ty, origin)?;
                self.push_range(ctx, &src, 0, written, origin)?;
            }
            for _ in written..column_width {
                ctx.body.i64_const(0);
            }
            emitted += column_width;
        }
        debug_assert_eq!(
            emitted, width,
            "a variant value must fill exactly its enum's layout"
        );
        Ok(emitted)
    }

    // --- operands and places ---------------------------------------------

    /// Where an operand's slots live, and its concrete type.
    fn operand(
        &mut self,
        ctx: &mut Ctx<'db>,
        op: &Operand,
        origin: ExprId,
    ) -> Result<(Src, Ty), Refusal> {
        let ty = self
            .mono
            .operand_ty(&ctx.key, &ctx.locals, op)
            .map_err(|err| self.refuse(ctx, err, origin))?;
        match op {
            // A MOVE is a copy plus an ALIASING fact, and this backend has
            // no aliasing model to tell — linearity is check-time only, so
            // the two lower identically and a linear program's bytes are
            // the same as its forgettable twin's.
            Operand::Copy(place) | Operand::Move(place) => {
                let base = self.read_place(ctx, place, &ty, origin)?;
                Ok((Src::Locals(base), ty))
            }
            // A static holding a `shared mut` field is read from its one
            // place, which writes into that field change (#186).
            Operand::Const(Const::Item(item)) if self.is_mutable_static(item, &ty) => {
                let offset = self.static_place(ctx, item, &ty, origin)?;
                let width = self.slots(ctx, &ty, origin)?;
                let memory = self.memory(ctx, &ty, origin)?;
                let base = ctx.claim_scratch(1);
                ctx.body.i64_const(i64::from(offset));
                ctx.body.local_set(base);
                let out = ctx.claim_scratch(width);
                self.load_memory(ctx, Addr { base, offset: 0 }, out, &memory);
                Ok((Src::Locals(out), ty))
            }
            Operand::Const(konst) => {
                let slots = self.const_slots(ctx, konst, &ty, origin)?;
                Ok((Src::Consts(slots), ty))
            }
        }
    }

    /// Whether `item` is a `static` whose value can change while the
    /// program runs: one holding a `shared mut` field (#186). Its reads
    /// go to its place in memory instead of being baked in.
    fn is_mutable_static(&self, item: &ItemLoc, ty: &Ty) -> bool {
        let is_static = hir::item_data(self.db(), item.to_id(self.db()))
            .as_ref()
            .and_then(|data| data.kind.constness())
            == Some(hir::Constness::Static);
        is_static && hir::holds_shared_mut(self.db(), ty)
    }

    /// Resolve a place to the first wasm local of its value, emitting code
    /// for any dynamic index steps along the way. A place in memory is
    /// loaded into scratch locals here — the read happens now, at the
    /// point MIR reads it. `ty` is the value's type, which sizes that load.
    fn read_place(
        &mut self,
        ctx: &mut Ctx<'db>,
        place: &Place,
        ty: &Ty,
        origin: ExprId,
    ) -> Result<u32, Refusal> {
        let at = self.locate(ctx, place, origin)?;
        match at {
            At::Locals(base) => Ok(base),
            At::Memory(addr) => {
                let width = self.slots(ctx, ty, origin)?;
                let memory = self.memory(ctx, ty, origin)?;
                let out = ctx.claim_scratch(width);
                self.load_memory(ctx, addr, out, &memory);
                Ok(out)
            }
        }
    }

    /// The address of a place that lives in memory — one rooted in a
    /// borrowed local's frame slot, or one reached through a deref — or
    /// `None` for a place in wasm locals. Emits the address arithmetic,
    /// bounds checks and borrow reads the projection needs, in order.
    fn place_address(
        &mut self,
        ctx: &mut Ctx<'db>,
        place: &Place,
        origin: ExprId,
    ) -> Result<Option<Addr>, Refusal> {
        if !in_memory(ctx, place) {
            return Ok(None);
        }
        match self.locate(ctx, place, origin)? {
            At::Memory(addr) => Ok(Some(addr)),
            At::Locals(_) => unreachable!("a place with a deref ends in memory"),
        }
    }

    /// Where a place is: wasm locals or memory.
    fn locate(&mut self, ctx: &mut Ctx<'db>, place: &Place, origin: ExprId) -> Result<At, Refusal> {
        let root = raw(place.local);
        let at = match ctx.frame[root] {
            Some(addr) => At::Memory(addr),
            None => At::Locals(ctx.base[root]),
        };
        let ty = ctx.ty(place.local);
        self.project(ctx, at, ty, &place.projection, origin)
    }

    /// [`Emitter::project`] from a place already in memory, which a walk
    /// never leaves.
    fn project_memory(
        &mut self,
        ctx: &mut Ctx<'db>,
        addr: Addr,
        ty: Ty,
        projection: &[ProjElem],
        origin: ExprId,
    ) -> Result<Addr, Refusal> {
        match self.project(ctx, At::Memory(addr), ty, projection, origin)? {
            At::Memory(addr) => Ok(addr),
            At::Locals(_) => unreachable!("a walk that starts in memory stays there"),
        }
    }

    /// Push the address `addr` names, as one `i64` slot.
    fn push_address(&mut self, ctx: &mut Ctx<'db>, addr: Addr) {
        ctx.body.local_get(addr.base);
        if addr.offset > 0 {
            ctx.body.i64_const(i64::from(addr.offset));
            ctx.body.i64_add();
        }
    }

    /// Walk a projection from `at`, a value of type `ty`, emitting the
    /// address arithmetic, bounds checks and borrow reads it needs, in
    /// order.
    fn project(
        &mut self,
        ctx: &mut Ctx<'db>,
        mut at: At,
        ty: Ty,
        projection: &[ProjElem],
        origin: ExprId,
    ) -> Result<At, Refusal> {
        // `None` only after a step into an enum's payload column, which has
        // no knowable type: fine as the LAST step (a payload borrow needs
        // the address alone), refused before any other.
        let mut ty = Some(ty);
        for elem in projection {
            let Some(current) = ty.take() else {
                return Err(Refusal::new(
                    "projecting through a payload of a tagged enum (which variant it \
                     holds is not recorded on the place, so its type is not knowable here)",
                    &ctx.loc,
                    origin,
                ));
            };
            match elem {
                ProjElem::Field { index, .. } => {
                    let read = layout::field(self.db(), &current, *index)
                        .map_err(|err| self.refuse(ctx, err, origin))?;
                    match &mut at {
                        At::Locals(base) => *base += read.offset(),
                        At::Memory(addr) => {
                            let offset = layout::memory_field(self.db(), &current, *index)
                                .map_err(|err| self.refuse(ctx, err, origin))?;
                            addr.offset = (addr.offset.checked_add(offset))
                                .ok_or_else(|| self.too_far(ctx, origin))?;
                        }
                    }
                    ty = read.ty().cloned();
                }
                ProjElem::Index(index) => {
                    let (element_ty, width, len) = layout::element(self.db(), &current)
                        .map_err(|err| self.refuse(ctx, err, origin))?;
                    at = match at {
                        At::Locals(base) => At::Locals(self.index_into(
                            ctx,
                            &Src::Locals(base),
                            index,
                            width,
                            len,
                            origin,
                        )?),
                        At::Memory(addr) => {
                            let stride = layout::stride(self.db(), &element_ty)
                                .map_err(|err| self.refuse(ctx, err, origin))?;
                            At::Memory(self.index_address(ctx, addr, index, stride, len, origin)?)
                        }
                    };
                    ty = Some(element_ty);
                }
                // Read the borrow the place holds so far: its value is the
                // address the rest of the projection continues from.
                ProjElem::Deref => {
                    let held = ctx.claim_scratch(1);
                    match at {
                        At::Locals(base) => {
                            ctx.body.local_get(base);
                            ctx.body.local_set(held);
                        }
                        At::Memory(addr) => {
                            let memory = self.memory(ctx, &current, origin)?;
                            self.load_memory(ctx, addr, held, &memory);
                        }
                    }
                    at = At::Memory(Addr {
                        base: held,
                        offset: 0,
                    });
                    ty = Some(
                        layout::referent(&current).map_err(|err| self.refuse(ctx, err, origin))?,
                    );
                }
            }
        }
        Ok(at)
    }

    /// Element `index` of the array at `addr`: bounds-checked exactly where
    /// the interpreter checks it, then plain arithmetic.
    fn index_address(
        &mut self,
        ctx: &mut Ctx<'db>,
        addr: Addr,
        index: &Operand,
        stride: u32,
        len: u32,
        origin: ExprId,
    ) -> Result<Addr, Refusal> {
        let idx = match self.checked_index(ctx, index, len, origin)? {
            Checked::Trapped => return Ok(addr),
            Checked::InRange(value) => {
                let offset = (value.checked_mul(stride))
                    .and_then(|bytes| addr.offset.checked_add(bytes))
                    .ok_or_else(|| self.too_far(ctx, origin))?;
                return Ok(Addr {
                    base: addr.base,
                    offset,
                });
            }
            Checked::Runtime(idx) => idx,
        };
        let base = ctx.claim_scratch(1);
        ctx.body.local_get(addr.base);
        ctx.body.local_get(idx);
        ctx.body.i64_const(i64::from(stride));
        ctx.body.i64_mul();
        ctx.body.i64_add();
        ctx.body.local_set(base);
        Ok(Addr {
            base,
            offset: addr.offset,
        })
    }

    /// Resolve an index operand into an array of `len` elements. A constant
    /// index is in range or has already trapped; a runtime one is
    /// bounds-checked into a local.
    fn checked_index(
        &mut self,
        ctx: &mut Ctx<'db>,
        index: &Operand,
        len: u32,
        origin: ExprId,
    ) -> Result<Checked, Refusal> {
        if let Some(value) = self.const_int(ctx, index)? {
            return Ok(match self.known_index(ctx, value, len) {
                Some(value) => Checked::InRange(value),
                None => Checked::Trapped,
            });
        }
        let (index_src, _) = self.operand(ctx, index, origin)?;
        let idx = ctx.claim_scratch(1);
        self.push_range(ctx, &index_src, 0, 1, origin)?;
        ctx.body.local_set(idx);
        self.bounds_check(ctx, idx, len);
        Ok(Checked::Runtime(idx))
    }

    /// A compile-time index into an array held in wasm locals; `None` once
    /// an out-of-range one has trapped. A runtime index never reaches one:
    /// outside the prelude every `a[i]` borrows its array, which puts the
    /// array in memory.
    fn constant_index(
        &mut self,
        ctx: &mut Ctx<'db>,
        index: &Operand,
        len: u32,
        origin: ExprId,
    ) -> Result<Option<u32>, Refusal> {
        let Some(value) = self.const_int(ctx, index)? else {
            return Err(Refusal::new(
                "a runtime index into an array held in wasm locals",
                &ctx.loc,
                origin,
            ));
        };
        Ok(self.known_index(ctx, value, len))
    }

    /// A compile-time index `value` into `[_; len]`; `None` once an
    /// out-of-range one has trapped.
    fn known_index(&mut self, ctx: &mut Ctx<'db>, value: u128, len: u32) -> Option<u32> {
        if value >= u128::from(len) {
            let trap = self
                .traps
                .intern_key(TrapKey::IndexConstant { len, index: value });
            // MIR lowers an index the checker refused, so the program
            // traps with the checker's message.
            self.trap(ctx, trap);
            return None;
        }
        Some(value as u32)
    }

    /// Trap unless the index in local `idx` is below `len`.
    fn bounds_check(&mut self, ctx: &mut Ctx<'db>, idx: u32, len: u32) {
        ctx.body.local_get(idx);
        ctx.body.i64_const(i64::from(len));
        ctx.body.i64_ge_u();
        ctx.body.if_void();
        ctx.depth += 1;
        let trap = self.traps.intern_key(TrapKey::IndexDynamic { len });
        self.trap(ctx, trap);
        ctx.depth -= 1;
        ctx.body.end();
    }

    /// Load a value laid out as `memory` at `addr` into the locals at
    /// `out`.
    fn load_memory(&mut self, ctx: &mut Ctx<'db>, addr: Addr, out: u32, memory: &MemLayout) {
        self.load_pieces(ctx, addr, &memory.pieces, out);
    }

    fn load_pieces(&mut self, ctx: &mut Ctx<'db>, addr: Addr, pieces: &[Piece], out: u32) {
        let mut slot = out;
        for piece in pieces {
            match piece {
                Piece::Scalar { offset, scalar } => {
                    ctx.body.local_get(addr.base);
                    ctx.body.i32_wrap_i64();
                    ctx.body.i64_load_as(*scalar, addr.offset + offset);
                    ctx.body.local_set(slot);
                }
                // The tag says which variant's elements the columns hold;
                // the slots no variant element fills stay zero, as a
                // variant value in locals has them.
                Piece::Enum { offset, layout } => {
                    let at = Addr {
                        base: addr.base,
                        offset: addr.offset + offset,
                    };
                    ctx.body.local_get(at.base);
                    ctx.body.i32_wrap_i64();
                    ctx.body.i64_load_as(layout.tag, at.offset);
                    ctx.body.local_set(slot);
                    for rest in 1..layout.slots {
                        ctx.body.i64_const(0);
                        ctx.body.local_set(slot + rest);
                    }
                    for (index, elements) in layout.variants.iter().enumerate() {
                        if elements.is_empty() {
                            continue;
                        }
                        self.if_tag(ctx, slot, index);
                        for (start, pieces) in elements {
                            self.load_pieces(ctx, at, pieces, slot + start);
                        }
                        ctx.depth -= 1;
                        ctx.body.end();
                    }
                }
            }
            slot += piece.slots();
        }
    }

    /// Store the locals at `value`, a value laid out as `memory`, into
    /// memory at `addr`. Padding is left as it was.
    fn store_memory(&mut self, ctx: &mut Ctx<'db>, addr: Addr, value: u32, memory: &MemLayout) {
        self.store_pieces(ctx, addr, &memory.pieces, value);
    }

    fn store_pieces(&mut self, ctx: &mut Ctx<'db>, addr: Addr, pieces: &[Piece], value: u32) {
        let mut slot = value;
        for piece in pieces {
            match piece {
                Piece::Scalar { offset, scalar } => {
                    ctx.body.local_get(addr.base);
                    ctx.body.i32_wrap_i64();
                    ctx.body.local_get(slot);
                    ctx.body.i64_store_as(*scalar, addr.offset + offset);
                }
                Piece::Enum { offset, layout } => {
                    let at = Addr {
                        base: addr.base,
                        offset: addr.offset + offset,
                    };
                    ctx.body.local_get(at.base);
                    ctx.body.i32_wrap_i64();
                    ctx.body.local_get(slot);
                    ctx.body.i64_store_as(layout.tag, at.offset);
                    for (index, elements) in layout.variants.iter().enumerate() {
                        if elements.is_empty() {
                            continue;
                        }
                        self.if_tag(ctx, slot, index);
                        for (start, pieces) in elements {
                            self.store_pieces(ctx, at, pieces, slot + start);
                        }
                        ctx.depth -= 1;
                        ctx.body.end();
                    }
                }
            }
            slot += piece.slots();
        }
    }

    /// Open an `if` taken when the tag in local `tag` is variant `index`;
    /// the caller closes it and steps `depth` back.
    fn if_tag(&mut self, ctx: &mut Ctx<'db>, tag: u32, index: usize) {
        ctx.body.local_get(tag);
        ctx.body.i64_const(index as i64);
        ctx.body.i64_eq();
        ctx.body.if_void();
        ctx.depth += 1;
    }

    /// Read element `index` out of an array value, bounds-checked exactly
    /// where the interpreter checks it. Returns the first wasm local of
    /// the element.
    fn index_into(
        &mut self,
        ctx: &mut Ctx<'db>,
        src: &Src,
        index: &Operand,
        width: u32,
        len: u32,
        origin: ExprId,
    ) -> Result<u32, Refusal> {
        let Some(value) = self.constant_index(ctx, index, len, origin)? else {
            return Ok(match src {
                Src::Locals(base) => *base,
                Src::Consts(_) => ctx.claim_scratch(width),
            });
        };
        let offset = value * width;
        match src {
            Src::Locals(base) => Ok(base + offset),
            Src::Consts(values) => {
                let scratch = ctx.claim_scratch(width);
                for slot in 0..width {
                    let value = values
                        .get((offset + slot) as usize)
                        .copied()
                        .unwrap_or_default();
                    ctx.body.i64_const(value);
                    ctx.body.local_set(scratch + slot);
                }
                Ok(scratch)
            }
        }
    }

    /// Copy `width` slots, a value of type `ty`, from scratch into a
    /// place.
    fn store_place(
        &mut self,
        ctx: &mut Ctx<'db>,
        place: &Place,
        value: u32,
        ty: &Ty,
        width: u32,
        origin: ExprId,
    ) -> Result<(), Refusal> {
        if let Some(addr) = self.place_address(ctx, place, origin)? {
            let memory = self.memory(ctx, ty, origin)?;
            self.store_memory(ctx, addr, value, &memory);
            return Ok(());
        }
        // A place in wasm locals: every step is a compile-time offset.
        let mut ty = ctx.ty(place.local);
        let mut base = ctx.base[raw(place.local)];
        for elem in &place.projection {
            match elem {
                ProjElem::Field { index, .. } => {
                    let (offset, field) = self.field_of(ctx, &ty, *index, origin)?;
                    base += offset;
                    ty = field;
                }
                ProjElem::Index(index) => {
                    let (element_ty, element_width, len) = layout::element(self.db(), &ty)
                        .map_err(|err| self.refuse(ctx, err, origin))?;
                    let Some(element) = self.constant_index(ctx, index, len, origin)? else {
                        return Ok(());
                    };
                    base += element * element_width;
                    ty = element_ty;
                }
                // `place_address` takes every place with a deref.
                ProjElem::Deref => unreachable!("a deref place is a memory place"),
            }
        }
        for slot in 0..width {
            ctx.body.local_get(value + slot);
            ctx.body.local_set(base + slot);
        }
        Ok(())
    }

    fn push_range(
        &mut self,
        ctx: &mut Ctx<'db>,
        src: &Src,
        offset: u32,
        count: u32,
        origin: ExprId,
    ) -> Result<(), Refusal> {
        match src {
            Src::Locals(base) => {
                for slot in 0..count {
                    ctx.body.local_get(base + offset + slot);
                }
                Ok(())
            }
            Src::Consts(values) => {
                for slot in 0..count {
                    let Some(value) = values.get((offset + slot) as usize) else {
                        return Err(Refusal::new(
                            "a constant whose shape does not match its type",
                            &ctx.loc,
                            origin,
                        ));
                    };
                    ctx.body.i64_const(*value);
                }
                Ok(())
            }
        }
    }

    // --- constants -------------------------------------------------------

    /// The slots of a MIR constant. `static`s, `const { … }` blocks and
    /// const parameters are forced through the interpreter's const machine
    /// and baked in — there is no runtime initialization anywhere in the
    /// generated module.
    fn const_slots(
        &mut self,
        ctx: &mut Ctx<'db>,
        konst: &Const,
        ty: &Ty,
        origin: ExprId,
    ) -> Result<Vec<i64>, Refusal> {
        match konst {
            // A callee is a compile-time identity, not data: zero slots.
            // An `extern` item is one too — its name is resolved at link time, so
            // there is nothing to lay out here either.
            Const::Unit | Const::Fn(_) | Const::ExternFn(_) | Const::Builtin(_) => Ok(Vec::new()),
            Const::Int(value) => Ok(vec![value.to_i128() as i64]),
            Const::Layout(ask) => {
                let value = ask
                    .usize(self.mono.db)
                    .map_err(|message| Refusal::new(message, &ctx.loc, origin))?;
                Ok(vec![value.to_i128() as i64])
            }
            Const::Bool(value) => Ok(vec![i64::from(*value)]),
            // One slot holding the scalar value, exactly as an integer
            // does — `char` IS an i32 quantity on this target (see
            // `layout::slots`).
            Const::Char(value) => Ok(vec![i64::from(u32::from(*value))]),
            Const::Str(text) => {
                let (offset, len) = self.data.intern(text);
                Ok(vec![i64::from(offset), i64::from(len)])
            }
            Const::Item(item) => {
                let value = self
                    .mono
                    .force_item(item)
                    .map_err(|message| Refusal::new(message, &ctx.loc, origin))?;
                self.value_slots(ctx, &value, ty, origin)
            }
            Const::ConstBlock(body) => {
                let value = self
                    .mono
                    .force_const_block(&ctx.loc, *body, ctx.key.func.value.const_args.clone())
                    .map_err(|message| Refusal::new(message, &ctx.loc, origin))?;
                self.value_slots(ctx, &value, ty, origin)
            }
            Const::ConstParam(index) => {
                let Some(value) = ctx.key.func.value.const_args.get(*index as usize).cloned()
                else {
                    return Err(Refusal::new(
                        "a const parameter with no value at this instantiation",
                        &ctx.loc,
                        origin,
                    ));
                };
                self.value_slots(ctx, &value, ty, origin)
            }
        }
    }

    /// Where `item`'s value sits in the module's data: baked once, the
    /// first time anything borrows it, and shared by every borrow after
    /// (a static has one place, so all its borrows are one address).
    fn static_place(
        &mut self,
        ctx: &mut Ctx<'db>,
        item: &ItemLoc,
        ty: &Ty,
        origin: ExprId,
    ) -> Result<u32, Refusal> {
        if let Some(offset) = self.data.static_offset(item) {
            return Ok(offset);
        }
        let slots = self.const_slots(ctx, &Const::Item(item.clone()), ty, origin)?;
        let memory = self.memory(ctx, ty, origin)?;
        Ok(self
            .data
            .place_static(item, &layout::encode(&memory, &slots), memory.align))
    }

    /// Lay out an interpreter value — the bridge that makes const-baked
    /// statics literally the same values the interpreter computes.
    fn value_slots(
        &mut self,
        ctx: &mut Ctx<'db>,
        value: &Value,
        ty: &Ty,
        origin: ExprId,
    ) -> Result<Vec<i64>, Refusal> {
        let mismatch = |ctx: &Ctx<'db>| {
            Refusal::new(
                format!(
                    "a compile-time `{}` value the backend cannot lay out",
                    ty.display()
                ),
                &ctx.loc,
                origin,
            )
        };
        match value {
            Value::Unit | Value::Fn(_) | Value::ExternFn(_) | Value::Builtin(_) => Ok(Vec::new()),
            Value::Int(int) => Ok(vec![int.to_i128() as i64]),
            Value::Bool(b) => Ok(vec![i64::from(*b)]),
            Value::Char(c) => Ok(vec![i64::from(u32::from(*c))]),
            Value::Str(text) => {
                let (offset, len) = self.data.intern(text);
                Ok(vec![i64::from(offset), i64::from(len)])
            }
            Value::Record { fields } => {
                let mut out = Vec::new();
                for (index, (_, field)) in fields.iter().enumerate() {
                    let (_, field_ty) = self.field_of(ctx, ty, index as u32, origin)?;
                    out.extend(self.value_slots(ctx, field, &field_ty, origin)?);
                }
                Ok(out)
            }
            Value::Array(values) => {
                let (element_ty, _, _) =
                    layout::element(self.db(), ty).map_err(|err| self.refuse(ctx, err, origin))?;
                let mut out = Vec::new();
                for value in values {
                    out.extend(self.value_slots(ctx, value, &element_ty, origin)?);
                }
                Ok(out)
            }
            Value::Variant { index, payload, .. } => {
                let enum_layout = layout::enum_layout(self.db(), ty)
                    .map_err(|err| self.refuse(ctx, err, origin))?;
                let Some((_, types)) = enum_layout.variants.get(*index as usize) else {
                    return Err(mismatch(ctx));
                };
                let mut out = vec![i64::from(*index)];
                for position in 0..enum_layout.columns.len() {
                    let column_width = enum_layout.column_width(position);
                    let mut written = 0;
                    if let (Some(value), Some(element_ty)) =
                        (payload.get(position), types.get(position))
                    {
                        let slots = self.value_slots(ctx, value, element_ty, origin)?;
                        written = slots.len() as u32;
                        out.extend(slots);
                    }
                    out.extend(std::iter::repeat_n(0, (column_width - written) as usize));
                }
                Ok(out)
            }
            Value::Ptr { .. } | Value::Uninit => Err(Refusal::new(
                "a compile-time pointer or uninitialized value (neither can leave \
                 compile-time evaluation)",
                &ctx.loc,
                origin,
            )),
        }
    }

    /// A compile-time integer operand, when it is one.
    fn const_int(&mut self, ctx: &mut Ctx<'db>, op: &Operand) -> Result<Option<u128>, Refusal> {
        let value = match op {
            Operand::Const(Const::Int(value)) => Some(*value),
            Operand::Const(Const::Layout(ask)) => ask.usize(self.mono.db).ok(),
            Operand::Const(Const::ConstBlock(body)) => {
                match self.mono.const_block(&ctx.key, *body) {
                    Some(Value::Int(value)) => Some(value),
                    _ => None,
                }
            }
            Operand::Const(Const::ConstParam(index)) => {
                match ctx.key.func.value.const_args.get(*index as usize) {
                    Some(Value::Int(value)) => Some(*value),
                    _ => None,
                }
            }
            Operand::Const(Const::Item(item)) => match self.mono.force_item(item) {
                Ok(Value::Int(value)) => Some(value),
                _ => None,
            },
            _ => None,
        };
        Ok(value.and_then(|value| u128::try_from(value.to_i128()).ok()))
    }

    // --- arithmetic ------------------------------------------------------

    /// Integer arithmetic with the ruled semantics: **overflow traps
    /// everywhere**, one behavior, no debug/release split. WebAssembly
    /// arithmetic wraps, so every operation carries its own check.
    fn binary(
        &mut self,
        ctx: &mut Ctx<'db>,
        op: BinOp,
        l: &Operand,
        r: &Operand,
        origin: ExprId,
    ) -> Result<(), Refusal> {
        if matches!(op, BinOp::Eq | BinOp::Ne) {
            return self.equality(ctx, op, l, r, origin);
        }
        let (lsrc, lty) = self.operand(ctx, l, origin)?;
        let (rsrc, _) = self.operand(ctx, r, origin)?;
        let Ty::Int(kind) = lty else {
            return Err(Refusal::new(
                format!("`{}` on `{}` values", op_symbol(op), lty.display()),
                &ctx.loc,
                origin,
            ));
        };
        let lhs = ctx.claim_scratch(1);
        let rhs = ctx.claim_scratch(1);
        self.push_range(ctx, &lsrc, 0, 1, origin)?;
        ctx.body.local_set(lhs);
        self.push_range(ctx, &rsrc, 0, 1, origin)?;
        ctx.body.local_set(rhs);
        match op {
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                ctx.body.local_get(lhs);
                ctx.body.local_get(rhs);
                match (op, kind.is_signed()) {
                    (BinOp::Lt, true) => ctx.body.i64_lt_s(),
                    (BinOp::Lt, false) => ctx.body.i64_lt_u(),
                    (BinOp::Le, true) => ctx.body.i64_le_s(),
                    (BinOp::Le, false) => ctx.body.i64_le_u(),
                    (BinOp::Gt, true) => ctx.body.i64_gt_s(),
                    (BinOp::Gt, false) => ctx.body.i64_gt_u(),
                    (BinOp::Ge, true) => ctx.body.i64_ge_s(),
                    (BinOp::Ge, false) => ctx.body.i64_ge_u(),
                    _ => unreachable!("comparison arm"),
                }
                ctx.body.i64_extend_i32_u();
                Ok(())
            }
            BinOp::Div => {
                self.trap_if_zero(ctx, rhs, TrapKey::DivideByZero);
                if kind.is_signed() {
                    // `MIN / -1` overflows; wasm's own `div_s` would trap
                    // with no reason attached, so it is caught here first.
                    let overflow = self.overflow_trap(kind, "/");
                    ctx.body.local_get(lhs);
                    ctx.body.i64_const(min_of(kind));
                    ctx.body.i64_eq();
                    ctx.body.i64_extend_i32_u();
                    ctx.body.local_get(rhs);
                    ctx.body.i64_const(-1);
                    ctx.body.i64_eq();
                    ctx.body.i64_extend_i32_u();
                    ctx.body.i64_and();
                    ctx.body.i64_eqz();
                    ctx.body.i32_eqz();
                    ctx.body.if_void();
                    ctx.depth += 1;
                    self.trap(ctx, overflow);
                    ctx.depth -= 1;
                    ctx.body.end();
                }
                ctx.body.local_get(lhs);
                ctx.body.local_get(rhs);
                if kind.is_signed() {
                    ctx.body.i64_div_s();
                } else {
                    ctx.body.i64_div_u();
                }
                self.range_check(ctx, kind, "/");
                Ok(())
            }
            BinOp::Rem => {
                self.trap_if_zero(ctx, rhs, TrapKey::RemainderByZero);
                // No overflow case: `MIN % -1` is 0, which wasm's `rem_s`
                // returns rather than trapping, and a remainder is never
                // wider than its divisor, so the result needs no range check.
                ctx.body.local_get(lhs);
                ctx.body.local_get(rhs);
                if kind.is_signed() {
                    ctx.body.i64_rem_s();
                } else {
                    ctx.body.i64_rem_u();
                }
                Ok(())
            }
            BinOp::Add | BinOp::Sub | BinOp::Mul => {
                let symbol = op_symbol(op);
                if kind.target_bits() == 64 {
                    self.wide_arith(ctx, kind, op, lhs, rhs);
                } else {
                    ctx.body.local_get(lhs);
                    ctx.body.local_get(rhs);
                    match op {
                        BinOp::Add => ctx.body.i64_add(),
                        BinOp::Sub => ctx.body.i64_sub(),
                        _ => ctx.body.i64_mul(),
                    }
                    self.range_check(ctx, kind, symbol);
                }
                Ok(())
            }
            BinOp::Eq | BinOp::Ne => unreachable!("handled above"),
        }
    }

    /// Traps with `key` when the `i64` in local `value` is zero.
    fn trap_if_zero(&mut self, ctx: &mut Ctx<'db>, value: u32, key: TrapKey) {
        let trap = self.traps.intern_key(key);
        ctx.body.local_get(value);
        ctx.body.i64_eqz();
        ctx.body.if_void();
        ctx.depth += 1;
        self.trap(ctx, trap);
        ctx.depth -= 1;
        ctx.body.end();
    }

    /// The 64-bit cases, where no wider carrier is available: overflow is
    /// detected from the wrapped result itself.
    fn wide_arith(&mut self, ctx: &mut Ctx<'db>, kind: IntKind, op: BinOp, lhs: u32, rhs: u32) {
        let trap = self.overflow_trap(kind, op_symbol(op));
        let result = ctx.claim_scratch(1);
        ctx.body.local_get(lhs);
        ctx.body.local_get(rhs);
        match op {
            BinOp::Add => ctx.body.i64_add(),
            BinOp::Sub => ctx.body.i64_sub(),
            _ => ctx.body.i64_mul(),
        }
        ctx.body.local_set(result);
        // Push the "overflowed" condition as an i32.
        match (op, kind.is_signed()) {
            // Unsigned add: the sum wrapped iff it came out below an operand.
            (BinOp::Add, false) => {
                ctx.body.local_get(result);
                ctx.body.local_get(lhs);
                ctx.body.i64_lt_u();
            }
            (BinOp::Sub, false) => {
                ctx.body.local_get(lhs);
                ctx.body.local_get(rhs);
                ctx.body.i64_lt_u();
            }
            // Unsigned multiply: recover an operand by dividing back.
            (BinOp::Mul, false) => {
                ctx.body.local_get(lhs);
                ctx.body.i64_eqz();
                ctx.body.if_i64();
                ctx.body.i64_const(0);
                ctx.body.else_();
                ctx.body.local_get(result);
                ctx.body.local_get(lhs);
                ctx.body.i64_div_u();
                ctx.body.local_get(rhs);
                ctx.body.i64_ne();
                ctx.body.i64_extend_i32_u();
                ctx.body.end();
                ctx.body.i64_eqz();
                ctx.body.i32_eqz();
            }
            // Signed add: overflow iff both operands differ in sign from
            // the result.
            (BinOp::Add, true) => {
                ctx.body.local_get(lhs);
                ctx.body.local_get(result);
                ctx.body.i64_xor();
                ctx.body.local_get(rhs);
                ctx.body.local_get(result);
                ctx.body.i64_xor();
                ctx.body.i64_and();
                ctx.body.i64_const(0);
                ctx.body.i64_lt_s();
            }
            (BinOp::Sub, true) => {
                ctx.body.local_get(lhs);
                ctx.body.local_get(rhs);
                ctx.body.i64_xor();
                ctx.body.local_get(lhs);
                ctx.body.local_get(result);
                ctx.body.i64_xor();
                ctx.body.i64_and();
                ctx.body.i64_const(0);
                ctx.body.i64_lt_s();
            }
            (BinOp::Mul, true) => {
                // `lhs == 0` cannot overflow; `lhs == -1 && rhs == MIN`
                // must be caught before the division, which would itself
                // trap on `MIN / -1`.
                ctx.body.local_get(lhs);
                ctx.body.i64_eqz();
                ctx.body.if_i64();
                ctx.body.i64_const(0);
                ctx.body.else_();
                ctx.body.local_get(lhs);
                ctx.body.i64_const(-1);
                ctx.body.i64_eq();
                ctx.body.i64_extend_i32_u();
                ctx.body.local_get(rhs);
                ctx.body.i64_const(i64::MIN);
                ctx.body.i64_eq();
                ctx.body.i64_extend_i32_u();
                ctx.body.i64_and();
                ctx.body.i64_eqz();
                ctx.body.i32_eqz();
                ctx.body.if_i64();
                ctx.body.i64_const(1);
                ctx.body.else_();
                ctx.body.local_get(result);
                ctx.body.local_get(lhs);
                ctx.body.i64_div_s();
                ctx.body.local_get(rhs);
                ctx.body.i64_ne();
                ctx.body.i64_extend_i32_u();
                ctx.body.end();
                ctx.body.end();
                ctx.body.i64_eqz();
                ctx.body.i32_eqz();
            }
            _ => unreachable!("wide_arith takes add/sub/mul only"),
        }
        ctx.body.if_void();
        ctx.depth += 1;
        self.trap(ctx, trap);
        ctx.depth -= 1;
        ctx.body.end();
        ctx.body.local_get(result);
    }

    /// Range-check a result computed in the wide carrier against the
    /// narrow type it must fit — the shape every `i/u 8/16/32` operation
    /// takes.
    fn range_check(&mut self, ctx: &mut Ctx<'db>, kind: IntKind, symbol: &'static str) {
        if kind.target_bits() == 64 {
            return;
        }
        let trap = self.overflow_trap(kind, symbol);
        let result = ctx.claim_scratch(1);
        ctx.body.local_set(result);
        ctx.body.local_get(result);
        ctx.body.i64_const(max_of(kind));
        ctx.body.i64_gt_s();
        ctx.body.local_get(result);
        ctx.body.i64_const(min_of(kind));
        ctx.body.i64_lt_s();
        ctx.body.i32_add();
        ctx.body.if_void();
        ctx.depth += 1;
        self.trap(ctx, trap);
        ctx.depth -= 1;
        ctx.body.end();
        ctx.body.local_get(result);
    }

    fn overflow_trap(&mut self, kind: IntKind, symbol: &'static str) -> u32 {
        self.traps.intern_key(TrapKey::Overflow { kind, symbol })
    }

    /// `-x`: negate in the wide carrier and range-check — on an unsigned
    /// type every non-zero operand traps, and so does the signed minimum.
    fn negate(&mut self, ctx: &mut Ctx<'db>, op: &Operand, origin: ExprId) -> Result<(), Refusal> {
        let (src, ty) = self.operand(ctx, op, origin)?;
        let Ty::Int(kind) = ty else {
            return Err(Refusal::new(
                format!("negating a `{}` value", ty.display()),
                &ctx.loc,
                origin,
            ));
        };
        let value = ctx.claim_scratch(1);
        self.push_range(ctx, &src, 0, 1, origin)?;
        ctx.body.local_set(value);
        let trap = self.overflow_trap(kind, "-");
        if !kind.is_signed() {
            ctx.body.local_get(value);
            ctx.body.i64_eqz();
            ctx.body.i32_eqz();
            ctx.body.if_void();
            ctx.depth += 1;
            self.trap(ctx, trap);
            ctx.depth -= 1;
            ctx.body.end();
            ctx.body.i64_const(0);
            return Ok(());
        }
        ctx.body.local_get(value);
        ctx.body.i64_const(min_of(kind));
        ctx.body.i64_eq();
        ctx.body.if_void();
        ctx.depth += 1;
        self.trap(ctx, trap);
        ctx.depth -= 1;
        ctx.body.end();
        ctx.body.i64_const(0);
        ctx.body.local_get(value);
        ctx.body.i64_sub();
        Ok(())
    }

    /// Whether the integer or `char` `op` is a value of `to`, as a `bool`
    /// slot. The bounds are [`Scalar`]'s; what is this backend's own is
    /// how a slot reads (unsigned for 64-bit unsigned sources).
    fn fits(
        &mut self,
        ctx: &mut Ctx<'db>,
        op: &Operand,
        to: Scalar,
        origin: ExprId,
    ) -> Result<(), Refusal> {
        let (src, ty) = self.operand(ctx, op, origin)?;
        // Whether the slot reads unsigned: a `u64`-wide value above
        // `i64::MAX` is negative as an `i64`.
        let from_unsigned_64 = match ty {
            Ty::Int(kind) => !kind.is_signed() && kind.target_bits() == 64,
            Ty::Char => false,
            _ => {
                return Err(Refusal::new(
                    format!("converting a `{}` value", ty.display()),
                    &ctx.loc,
                    origin,
                ));
            }
        };
        let value = ctx.claim_scratch(1);
        self.push_range(ctx, &src, 0, 1, origin)?;
        ctx.body.local_set(value);
        if let Scalar::Int(kind) = to
            && kind.target_bits() == 64
        {
            // Equal to the source's signedness, every value fits; across
            // it, the values in `0..=i64::MAX` do.
            if kind.is_signed() == !from_unsigned_64 {
                ctx.body.i32_const(1);
            } else {
                ctx.body.local_get(value);
                ctx.body.i64_const(0);
                ctx.body.i64_ge_s();
            }
            ctx.body.i64_extend_i32_u();
            return Ok(());
        }
        // Below 64 bits every bound is an `i64`.
        let (min, max) = to.target_bounds();
        let (min, max) = (min as i64, max as i64);
        // `min..=max` with `max <= i64::MAX`: an unsigned source is in it
        // when it is at most `max` read unsigned (`min` is then at most 0).
        if from_unsigned_64 {
            ctx.body.local_get(value);
            ctx.body.i64_const(max);
            ctx.body.i64_le_u();
        } else {
            ctx.body.local_get(value);
            ctx.body.i64_const(min);
            ctx.body.i64_ge_s();
            ctx.body.local_get(value);
            ctx.body.i64_const(max);
            ctx.body.i64_le_s();
            ctx.body.i32_and();
        }
        if to == Scalar::Char {
            // Not a surrogate: below 0xD800 or above 0xDFFF, read unsigned
            // (a negative value already failed above).
            ctx.body.local_get(value);
            ctx.body.i64_const(i64::from(*Scalar::SURROGATES.start()));
            ctx.body.i64_lt_u();
            ctx.body.local_get(value);
            ctx.body.i64_const(i64::from(*Scalar::SURROGATES.end()));
            ctx.body.i64_gt_u();
            ctx.body.i32_or();
            ctx.body.i32_and();
        }
        ctx.body.i64_extend_i32_u();
        Ok(())
    }

    /// Structural equality, slot by slot, with `str` slots compared by
    /// their bytes.
    fn equality(
        &mut self,
        ctx: &mut Ctx<'db>,
        op: BinOp,
        l: &Operand,
        r: &Operand,
        origin: ExprId,
    ) -> Result<(), Refusal> {
        let (lsrc, lty) = self.operand(ctx, l, origin)?;
        let (rsrc, rty) = self.operand(ctx, r, origin)?;
        // Both operands have one type, so one plan serves both sides.
        let plan = layout::eq_plan(self.db(), &lty)
            .or_else(|_| layout::eq_plan(self.db(), &rty))
            .map_err(|err| self.refuse(ctx, err, origin))?;
        ctx.body.i64_const(1);
        for (slot, entry) in plan.iter().enumerate() {
            let slot = slot as u32;
            match entry {
                EqSlot::StrLen => {}
                EqSlot::Value => {
                    self.push_range(ctx, &lsrc, slot, 1, origin)?;
                    self.push_range(ctx, &rsrc, slot, 1, origin)?;
                    ctx.body.i64_eq();
                    ctx.body.i64_extend_i32_u();
                    ctx.body.i64_and();
                }
                EqSlot::StrStart => {
                    self.push_range(ctx, &lsrc, slot, 2, origin)?;
                    self.push_range(ctx, &rsrc, slot, 2, origin)?;
                    ctx.body.call(self.str_eq);
                    ctx.body.i64_and();
                }
            }
        }
        if matches!(op, BinOp::Ne) {
            ctx.body.i64_eqz();
            ctx.body.i64_extend_i32_u();
        }
        Ok(())
    }

    // --- terminators -----------------------------------------------------

    fn terminator(
        &mut self,
        ctx: &mut Ctx<'db>,
        block: BlockId,
        kind: &TerminatorKind,
        origin: ExprId,
    ) -> Result<(), Refusal> {
        match kind {
            TerminatorKind::Goto { target } => {
                self.goto(ctx, *target);
                Ok(())
            }
            TerminatorKind::SwitchBool {
                discr,
                then_block,
                else_block,
            } => {
                let (src, _) = self.operand(ctx, discr, origin)?;
                ctx.body.i32_const(raw(then_block) as i32);
                ctx.body.i32_const(raw(else_block) as i32);
                self.push_range(ctx, &src, 0, 1, origin)?;
                ctx.body.i32_wrap_i64();
                ctx.body.select();
                ctx.body.local_set(ctx.pc);
                ctx.body.br(ctx.loop_depth());
                Ok(())
            }
            TerminatorKind::SwitchVariant {
                discr,
                arms,
                otherwise,
                ..
            } => {
                let (src, _) = self.operand(ctx, discr, origin)?;
                let tag = ctx.claim_scratch(1);
                // Slot 0 of an enum value is its variant index.
                self.push_range(ctx, &src, 0, 1, origin)?;
                ctx.body.local_set(tag);
                for (index, target) in arms {
                    ctx.body.local_get(tag);
                    ctx.body.i64_const(i64::from(*index));
                    ctx.body.i64_eq();
                    ctx.body.if_void();
                    ctx.depth += 1;
                    self.goto(ctx, *target);
                    ctx.depth -= 1;
                    ctx.body.end();
                }
                self.goto(ctx, *otherwise);
                Ok(())
            }
            TerminatorKind::Call {
                args, dest, target, ..
            } => {
                let analysis = self.mono.analyze(&ctx.key);
                let call = analysis.calls.get(&block).cloned();
                match call {
                    Some(CallTarget::Print) => {
                        let Some(op) = args.first() else {
                            return Err(Refusal::new(
                                "a `print` with no argument",
                                &ctx.loc,
                                origin,
                            ));
                        };
                        let Some(print) = self.print else {
                            return Err(Refusal::new(
                                "a `print` the module never imported (that is a bug in \
                                 the wasm backend, not in your program)",
                                &ctx.loc,
                                origin,
                            ));
                        };
                        let (src, _) = self.operand(ctx, op, origin)?;
                        self.push_range(ctx, &src, 0, 1, origin)?;
                        ctx.body.i32_wrap_i64();
                        self.push_range(ctx, &src, 1, 1, origin)?;
                        ctx.body.i32_wrap_i64();
                        ctx.body.call(print);
                    }
                    Some(CallTarget::Panic) => {
                        // A literal message can be baked into the trap
                        // table; anything else is only known at runtime,
                        // so the module publishes it the way it publishes
                        // its output — as (offset, length) into its own
                        // memory, in two exported globals a host reads
                        // after the trap.
                        match args.first() {
                            Some(Operand::Const(Const::Str(text))) => {
                                let trap = self.traps.intern_text(TrapKind::Panic, text);
                                self.trap(ctx, trap);
                            }
                            Some(op) => {
                                let (src, _) = self.operand(ctx, op, origin)?;
                                self.push_range(ctx, &src, 0, 1, origin)?;
                                ctx.body.global_set(self.panic_offset);
                                self.push_range(ctx, &src, 1, 1, origin)?;
                                ctx.body.global_set(self.panic_len);
                                let trap = self.traps.intern_key(TrapKey::PanicRuntime);
                                self.trap(ctx, trap);
                            }
                            None => {
                                return Err(Refusal::new(
                                    "a `panic` with no argument",
                                    &ctx.loc,
                                    origin,
                                ));
                            }
                        }
                        // `panic` diverges: no continuation is emitted.
                        return Ok(());
                    }
                    // The prelude's `index` out of range: the same trap
                    // as an out-of-range element step.
                    Some(CallTarget::IndexOutOfBounds) => {
                        let [len, index] = args.as_slice() else {
                            return Err(Refusal::new(
                                "an `index_out_of_bounds` without two arguments",
                                &ctx.loc,
                                origin,
                            ));
                        };
                        let Some(len) = self.const_int(ctx, len)? else {
                            return Err(Refusal::new(
                                "an array length that is not known at compile time",
                                &ctx.loc,
                                origin,
                            ));
                        };
                        let Ok(len) = u32::try_from(len) else {
                            return Err(Refusal::new(
                                format!("an array of {len} elements (too large to flatten)"),
                                &ctx.loc,
                                origin,
                            ));
                        };
                        let key = match self.const_int(ctx, index)? {
                            Some(index) => TrapKey::IndexConstant { len, index },
                            None => TrapKey::IndexDynamic { len },
                        };
                        let trap = self.traps.intern_key(key);
                        self.trap(ctx, trap);
                        return Ok(());
                    }
                    Some(CallTarget::Instance(callee)) => {
                        let (params, results) = self.signature(&callee)?;
                        let (expected, results) = (params.len() as u32, results.len() as u32);
                        let Some(slot) = self.mono.func_index(&callee) else {
                            return Err(Refusal::new(
                                "a call to a function that was never registered",
                                &ctx.loc,
                                origin,
                            ));
                        };
                        let index = self.func_indices[slot as usize];
                        // An exported callee takes the signature the host
                        // calls it with.
                        let signature = match self.exported.get(&callee) {
                            Some(foreign) => CallSignature::Foreign(foreign),
                            None => CallSignature::Module {
                                params: expected,
                                results,
                            },
                        };
                        self.direct_call(
                            ctx,
                            args,
                            *dest,
                            origin,
                            index,
                            signature,
                            format_args!("a function"),
                        )?;
                    }
                    // An `extern` item: a `call` into the import index
                    // space, each slot at the width the import takes.
                    Some(CallTarget::Extern {
                        name,
                        link,
                        signature,
                        ..
                    }) => {
                        let Some(&index) = self.extern_imports.get(&link) else {
                            return Err(Refusal::new(
                                format!("the `extern` item `{name}` (it was never declared)"),
                                &ctx.loc,
                                origin,
                            ));
                        };
                        self.direct_call(
                            ctx,
                            args,
                            *dest,
                            origin,
                            index,
                            CallSignature::Foreign(&signature),
                            format_args!("an `extern` item"),
                        )?;
                    }
                    Some(CallTarget::Pointer(op)) => {
                        self.pointer_call(ctx, op, args, *dest, origin)?;
                    }
                    Some(CallTarget::Refused(refusal)) => return Err(refusal),
                    None => {
                        return Err(Refusal::new(
                            "a call the backend did not resolve",
                            &ctx.loc,
                            origin,
                        ));
                    }
                }
                match target {
                    Some(target) => self.goto(ctx, *target),
                    // The callee's type says it never returns.
                    None => ctx.body.unreachable(),
                }
                Ok(())
            }
            TerminatorKind::Return => {
                let ret = ctx.mir.return_local();
                let width = ctx.slots[raw(ret)];
                let mut base = ctx.base[raw(ret)];
                if let (Some(addr), Some(memory)) =
                    (ctx.frame[raw(ret)], ctx.frame_memory[raw(ret)].clone())
                {
                    base = ctx.claim_scratch(width);
                    self.load_memory(ctx, addr, base, &memory);
                }
                for slot in 0..width {
                    ctx.body.local_get(base + slot);
                }
                if let Some(slot) = ctx.foreign_result {
                    slot.emit_to_foreign(&mut ctx.body);
                }
                // Pop this call's frame.
                if let (Some(fp), Some(sp)) = (ctx.fp, self.stack_pointer) {
                    ctx.body.local_get(fp);
                    ctx.body.global_set(sp);
                }
                ctx.body.return_();
                Ok(())
            }
            // A planted diagnostic: the compiled program aborts with
            // exactly the message the editor shows and the interpreter
            // prints.
            TerminatorKind::Trap { message, .. } => {
                let trap = self.traps.intern_text(TrapKind::Diagnostic, message);
                self.trap(ctx, trap);
                Ok(())
            }
            // A const-context violation. Compiled code is not a const
            // context (the runner's `const_depth` 0 escape), so it falls
            // through exactly as it does under the interpreter.
            TerminatorKind::ConstTrap { target, .. } => {
                self.goto(ctx, *target);
                Ok(())
            }
            TerminatorKind::Unreachable => {
                let trap = self.traps.intern_key(TrapKey::Unreachable);
                self.trap(ctx, trap);
                Ok(())
            }
        }
    }

    /// Emit one direct `call`: push the arguments, guard the arity, call
    /// `index`, and reconcile the callee's result count with the
    /// destination's width. A [`CallSignature::Foreign`] callee (an `extern`
    /// import or an exported function) takes each slot at its target width.
    ///
    /// The arity guard is defense in depth. Under the dispatch-loop shape
    /// stray operands are LEGALLY abandoned at every block exit, so a
    /// module whose call arity is wrong still validates and quietly
    /// computes with the wrong values — a wasm engine's own validation
    /// cannot catch it (a type argument mis-derived as the dummy `()`, for
    /// instance, would otherwise pass silently; see
    /// `a_fn_literal_passed_to_a_generic_keeps_its_own_return_type` in
    /// tests/differential.rs). An argument list that does not fill the
    /// callee's parameters is a bug in this backend, and it stops here
    /// instead of shipping.
    #[allow(clippy::too_many_arguments)]
    fn direct_call(
        &mut self,
        ctx: &mut Ctx<'db>,
        args: &[Operand],
        dest: LocalId,
        origin: ExprId,
        index: u32,
        signature: CallSignature<'_>,
        callee: std::fmt::Arguments<'_>,
    ) -> Result<(), Refusal> {
        let (expected, results) = match signature {
            CallSignature::Module { params, results } => (params, results),
            CallSignature::Foreign(foreign) => (
                foreign.params.iter().flatten().count() as u32,
                u32::from(foreign.result.is_some()),
            ),
        };
        let arity_bug = |ctx: &Ctx<'db>, pushed: u32| {
            Refusal::new(
                format!(
                    "this call (the backend built {pushed} argument slot(s) for {callee} \
                     taking {expected} — that is a bug in the wasm backend, not in your \
                     program)"
                ),
                &ctx.loc,
                origin,
            )
        };
        let mut pushed = 0;
        for (i, op) in args.iter().enumerate() {
            let (src, ty) = self.operand(ctx, op, origin)?;
            let width = self.slots(ctx, &ty, origin)?;
            if pushed + width > expected {
                return Err(arity_bug(ctx, pushed + width));
            }
            self.push_range(ctx, &src, 0, width, origin)?;
            if let CallSignature::Foreign(foreign) = signature {
                // A boundary value is one slot (`ForeignSignature`).
                match foreign.params.get(i) {
                    Some(Some(slot)) if width == 1 => slot.emit_to_foreign(&mut ctx.body),
                    Some(None) if width == 0 => {}
                    _ => return Err(arity_bug(ctx, pushed + width)),
                }
            }
            pushed += width;
        }
        if pushed != expected {
            return Err(arity_bug(ctx, pushed));
        }
        ctx.body.call(index);
        if let CallSignature::Foreign(ForeignSignature {
            result: Some(slot), ..
        }) = signature
        {
            slot.emit_from_foreign(&mut ctx.body);
        }
        self.store_results(ctx, dest, results);
        Ok(())
    }

    /// A pointer builtin, inline. None of them checks anything: what the
    /// interpreter detects here (`add` off an array element, `offset` below
    /// an allocation, `copy` out of bounds) is undefined behavior.
    fn pointer_call(
        &mut self,
        ctx: &mut Ctx<'db>,
        op: PointerOp,
        args: &[Operand],
        dest: LocalId,
        origin: ExprId,
    ) -> Result<(), Refusal> {
        let arity = || {
            Refusal::new(
                format!(
                    "a pointer builtin call with {} argument(s) (that is a bug in the wasm \
                     backend, not in your program)",
                    args.len()
                ),
                &ctx.loc,
                origin,
            )
        };
        match op {
            // `p + i * stride`. Wrapping is exact for a negative `offset`
            // too: the slot holds `isize` sign-extended.
            PointerOp::Step { stride } => {
                let [p, i] = args else {
                    return Err(arity());
                };
                let (p, _) = self.operand(ctx, p, origin)?;
                let (i, _) = self.operand(ctx, i, origin)?;
                self.push_range(ctx, &p, 0, 1, origin)?;
                self.push_range(ctx, &i, 0, 1, origin)?;
                ctx.body.i64_const(i64::from(stride));
                ctx.body.i64_mul();
                ctx.body.i64_add();
                // An address is a `usize`: stepping wraps at 32 bits.
                ctx.body.i64_const(i64::from(u32::MAX));
                ctx.body.i64_and();
                self.store_results(ctx, dest, 1);
            }
            // A zero-length copy is defined through any pointer, and
            // `memory.copy` traps on an address past the memory even
            // copying nothing, so a zero count skips it.
            PointerOp::Copy { stride } => {
                let [src, dst, n] = args else {
                    return Err(arity());
                };
                let (src, _) = self.operand(ctx, src, origin)?;
                let (dst, _) = self.operand(ctx, dst, origin)?;
                let (n, _) = self.operand(ctx, n, origin)?;
                let bytes = ctx.claim_scratch(1);
                self.push_range(ctx, &n, 0, 1, origin)?;
                ctx.body.i64_const(i64::from(stride));
                ctx.body.i64_mul();
                ctx.body.local_tee(bytes);
                ctx.body.i64_eqz();
                ctx.body.i32_eqz();
                ctx.body.if_void();
                ctx.depth += 1;
                self.push_range(ctx, &dst, 0, 1, origin)?;
                ctx.body.i32_wrap_i64();
                self.push_range(ctx, &src, 0, 1, origin)?;
                ctx.body.i32_wrap_i64();
                ctx.body.local_get(bytes);
                ctx.body.i32_wrap_i64();
                ctx.body.memory_copy();
                ctx.depth -= 1;
                ctx.body.end();
                self.store_results(ctx, dest, 0);
            }
            PointerOp::Dangling => {
                if !args.is_empty() {
                    return Err(arity());
                }
                ctx.body.i64_const(DANGLING);
                self.store_results(ctx, dest, 1);
            }
            PointerOp::Pass { arg } => {
                let Some(operand) = args.get(arg) else {
                    return Err(arity());
                };
                let (operand, _) = self.operand(ctx, operand, origin)?;
                self.push_range(ctx, &operand, 0, 1, origin)?;
                self.store_results(ctx, dest, 1);
            }
        }
        Ok(())
    }

    /// Pop a call's `results` slots into `dest`.
    ///
    /// The callee's result count and the destination's width can
    /// genuinely differ: inference recovers a mismatch by trusting an
    /// annotation, so a call to a `!`-returning function can be *typed*
    /// by the expectation at its use site. Reconcile — the surplus code
    /// is dead either way, since such a call never returns.
    fn store_results(&mut self, ctx: &mut Ctx<'db>, dest: LocalId, results: u32) {
        let width = ctx.slots[raw(dest)];
        let mut base = ctx.base[raw(dest)];
        let frame_slot = ctx.frame[raw(dest)];
        if frame_slot.is_some() {
            base = ctx.claim_scratch(width);
        }
        for _ in width..results {
            ctx.body.drop_();
        }
        for _ in results..width {
            ctx.body.i64_const(0);
        }
        for slot in (0..width).rev() {
            ctx.body.local_set(base + slot);
        }
        if let (Some(addr), Some(memory)) = (frame_slot, ctx.frame_memory[raw(dest)].clone()) {
            self.store_memory(ctx, addr, base, &memory);
        }
    }

    fn goto(&mut self, ctx: &mut Ctx<'db>, target: BlockId) {
        ctx.body.i32_const(raw(target) as i32);
        ctx.body.local_set(ctx.pc);
        ctx.body.br(ctx.loop_depth());
    }

    /// Record which trap fired, then stop.
    fn trap(&mut self, ctx: &mut Ctx<'db>, index: u32) {
        ctx.body.i32_const(index as i32);
        ctx.body.global_set(self.trap_global);
        ctx.body.unreachable();
    }

    // --- helpers ---------------------------------------------------------

    fn slots(&mut self, ctx: &Ctx<'db>, ty: &Ty, origin: ExprId) -> Result<u32, Refusal> {
        layout::slots(self.db(), ty).map_err(|err| Refusal::from_layout(err, &ctx.loc, origin))
    }

    fn memory(&mut self, ctx: &Ctx<'db>, ty: &Ty, origin: ExprId) -> Result<MemLayout, Refusal> {
        layout::memory(self.db(), ty).map_err(|err| Refusal::from_layout(err, &ctx.loc, origin))
    }

    /// A place whose static offset from its base passes 4GiB.
    fn too_far(&self, ctx: &Ctx<'db>, origin: ExprId) -> Refusal {
        Refusal::new("a place more than 4GiB into its value", &ctx.loc, origin)
    }

    fn refuse(&self, ctx: &Ctx<'db>, err: Unsupported, origin: ExprId) -> Refusal {
        Refusal::from_layout(err, &ctx.loc, origin)
    }

    /// A field read that MUST know the element's type — every caller that
    /// continues walking into the element, or lays a compile-time value
    /// out through it. An enum's payload column has no knowable
    /// type ([`layout::FieldRead`]), so this refuses rather than guesses.
    /// MIR does not emit such a read today (place projections come from
    /// NAMED field access, and enums have no named fields; payload reads
    /// are `ValueExpr::Field`, which is destination-sized above) — this is
    /// the guard that keeps it that way.
    fn field_of(
        &self,
        ctx: &Ctx<'db>,
        ty: &Ty,
        index: u32,
        origin: ExprId,
    ) -> Result<(u32, Ty), Refusal> {
        let read =
            layout::field(self.db(), ty, index).map_err(|err| self.refuse(ctx, err, origin))?;
        match read.ty() {
            Some(field) => Ok((read.offset(), field.clone())),
            None => Err(Refusal::new(
                format!(
                    "projecting into a payload of the tagged enum `{}` (which variant \
                     it holds is not recorded on the read, so its type is not knowable \
                     here)",
                    ty.display()
                ),
                &ctx.loc,
                origin,
            )),
        }
    }

    fn place_ty(
        &mut self,
        ctx: &mut Ctx<'db>,
        place: &Place,
        origin: ExprId,
    ) -> Result<Ty, Refusal> {
        let mut ty = ctx.ty(place.local);
        for elem in &place.projection {
            ty = match elem {
                ProjElem::Field { index, .. } => self.field_of(ctx, &ty, *index, origin)?.1,
                ProjElem::Index(_) => {
                    layout::element(self.db(), &ty)
                        .map_err(|err| self.refuse(ctx, err, origin))?
                        .0
                }
                ProjElem::Deref => {
                    layout::referent(&ty).map_err(|err| self.refuse(ctx, err, origin))?
                }
            };
        }
        Ok(ty)
    }
}

/// The `str_eq` support function: byte-wise comparison of two
/// `(offset, length)` pairs, returning 1 or 0 in an `i64`.
///
/// This is the module's only piece of generated support code, and it is
/// generated INTO the module — there is no runtime library to link.
pub fn str_eq_body() -> FuncBody {
    let mut body = FuncBody::new(4);
    // Parameters: the two `(offset, length)` pairs.
    let (a_off, a_len, b_off, b_len) = (0, 1, 2, 3);
    let index = body.local(ValType::I64);
    // Different lengths cannot be equal.
    body.local_get(a_len);
    body.local_get(b_len);
    body.i64_ne();
    body.if_void();
    body.i64_const(0);
    body.return_();
    body.end();
    body.i64_const(0);
    body.local_set(index);
    body.loop_void();
    // Done: every byte matched.
    body.local_get(index);
    body.local_get(a_len);
    body.i64_ge_u();
    body.if_void();
    body.i64_const(1);
    body.return_();
    body.end();
    body.local_get(a_off);
    body.local_get(index);
    body.i64_add();
    body.i32_wrap_i64();
    body.i32_load8_u();
    body.local_get(b_off);
    body.local_get(index);
    body.i64_add();
    body.i32_wrap_i64();
    body.i32_load8_u();
    body.i32_ne();
    body.if_void();
    body.i64_const(0);
    body.return_();
    body.end();
    body.local_get(index);
    body.i64_const(1);
    body.i64_add();
    body.local_set(index);
    body.br(0);
    body.end();
    // The loop only leaves through a `return`; this keeps the function
    // well-formed for the validator.
    body.unreachable();
    body
}

fn op_symbol(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Rem => "%",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
    }
}

fn min_of(kind: IntKind) -> i64 {
    Scalar::Int(kind).target_bounds().0 as i64
}

/// The bit pattern of `kind`'s greatest value (`u64::MAX` reads as -1).
fn max_of(kind: IntKind) -> i64 {
    Scalar::Int(kind).target_bounds().1 as i64
}

/// Where a local is first assigned — the honest place to blame it.
fn local_origin(mir: &MirBody, local: LocalId, fallback: ExprId) -> ExprId {
    for (_, block) in mir.blocks.iter() {
        for statement in &block.statements {
            let StatementKind::Assign { dest, .. } = &statement.kind else {
                continue;
            };
            if dest.local == local {
                return statement.origin;
            }
        }
    }
    fallback
}

fn raw<T>(idx: impl std::borrow::Borrow<la_arena::Idx<T>>) -> usize {
    u32::from(idx.borrow().into_raw()) as usize
}
