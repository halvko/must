//! Value layout: how a Must type occupies WebAssembly storage.
//!
//! **Locals: the slot model.** In wasm locals every value is a flat
//! sequence of `i64` *slots*. A record is its fields' slots end to end, in
//! MIR's field order, an array is its elements' slots end to end, an enum
//! is one tag slot followed by its payload columns. Function values occupy
//! ZERO slots: monomorphization resolves every callee statically, so a fn
//! value has nothing left to carry at runtime. A safe borrow is ONE slot,
//! the byte address of its referent in linear memory, and a raw pointer is
//! the same one slot. Storage width is not semantics: what the language
//! pins is the *operations* (`u8 + u8` traps outside `0..=255`), and those
//! are right-sized in `emit.rs` whatever holds them. A `u8` lives
//! zero-extended in its slot, an `i8` sign-extended.
//!
//! **Memory: the target's byte layout (#16).** A value whose place is
//! borrowed, and every static, is laid out as [`memory`] says: scalars at
//! natural width and alignment. A load widens each into its slot; a store
//! never touches padding (T25). Any address may cross a foreign signature.
//!
//! **Field order.** Slots follow MIR's name-sorted fields (X14). In memory
//! a plain record's most aligned fields come first; an `ordered` type's
//! layout is the `layout` crate's.
//!
//! **Enums in memory.** The tag, then the payload columns. A whole-enum
//! load or store branches on the tag, since variants put different types
//! in one column.

use base_db::Db;
use std::ops::Range;
use std::sync::Arc;

use hir::{ConstArgValue, GenericArg, IntKind, Ty};

use crate::wasm::{FuncBody, ValType};

/// A construct this backend does not compile (yet). Carries the phrase
/// that names it in the refusal diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsupported(pub String);

impl Unsupported {
    pub fn new(what: impl Into<String>) -> Unsupported {
        Unsupported(what.into())
    }
}

pub type Layout<T> = Result<T, Unsupported>;

/// Types nest, and a `type List = struct { next: List }` would nest
/// forever. Without pointers such a type is uninhabited anyway, so a depth
/// cap is a complete answer.
const MAX_TYPE_DEPTH: u32 = 64;

/// How many `i64` slots a value of this type occupies.
pub fn slots(db: &dyn Db, ty: &Ty) -> Layout<u32> {
    slots_at(db, ty, 0)
}

fn slots_at(db: &dyn Db, ty: &Ty, depth: u32) -> Layout<u32> {
    if depth > MAX_TYPE_DEPTH {
        return Err(Unsupported::new("a recursive type"));
    }
    match ty {
        // Nothing to carry: unit, divergence, and — the point of
        // monomorphization — function values.
        Ty::Unit | Ty::Never | Ty::Fn(_) => Ok(0),
        // `char` is a scalar like the others: one slot holding the
        // Unicode scalar value.
        Ty::Bool | Ty::Int(_) | Ty::Char => Ok(1),
        // (offset, length) into the module's data segment.
        Ty::Str => Ok(2),
        Ty::Record(record) => {
            let mut total = 0;
            for (_, field) in &record.fields {
                total = add_slots(total, slots_at(db, field, depth + 1)?)?;
            }
            Ok(total)
        }
        Ty::Array { elem, len } => {
            let len = array_len(len)?;
            let elem = slots_at(db, elem, depth + 1)?;
            elem.checked_mul(len).ok_or_else(too_many_slots)
        }
        Ty::Named(_) => match nominal(db, ty)? {
            Nominal::Struct(fields) => {
                let mut total = 0;
                for (_, field) in &fields {
                    total = add_slots(total, slots_at(db, field, depth + 1)?)?;
                }
                Ok(total)
            }
            Nominal::Enum(variants) => Ok(enum_layout_at(db, &variants, depth)?.slots),
        },
        // The pointee's byte address.
        Ty::RawPtr { .. } => Ok(1),
        // The referent's byte address. The aliasing contract is not this
        // backend's to check: the static loan check is the fence (M14),
        // and `mir::mir_checked` plants a trap wherever it refused. In an
        // `extern` signature the declaration's `unsafe` vouches for the
        // borrow's contract like the rest of the signature.
        Ty::Borrow { .. } => Ok(1),
        Ty::Param(_) | Ty::Infer(_) | Ty::UnresolvedNumber | Ty::Error => Err(no_layout(ty)),
    }
}

/// Why a type that never became concrete has no layout.
fn no_layout(ty: &Ty) -> Unsupported {
    match ty {
        Ty::Param(param) => Unsupported::new(format!(
            "a value of the unresolved type parameter `{}`",
            param.name
        )),
        Ty::Error => Unsupported::new("a value of an erroneous type"),
        _ => Unsupported::new("a value whose type inference never pinned down"),
    }
}

fn too_many_slots() -> Unsupported {
    Unsupported::new("a value of 2^32 scalars or more")
}

fn add_slots(total: u32, more: u32) -> Layout<u32> {
    total.checked_add(more).ok_or_else(too_many_slots)
}

fn array_len(len: &ConstArgValue) -> Layout<u32> {
    match len {
        ConstArgValue::Int(n) => u32::try_from(*n).map_err(|_| {
            Unsupported::new(format!("an array of {n} elements (too large to flatten)"))
        }),
        other => Err(Unsupported::new(format!(
            "an array whose length `{}` is not a known number",
            other.display()
        ))),
    }
}

/// What a `ProjElem::Deref` step lands on: a borrow's referent or a raw
/// pointer's pointee. Compiled code does not check a raw pointer's
/// validity.
pub fn referent(ty: &Ty) -> Layout<Ty> {
    match ty {
        Ty::Borrow { referent, .. } => Ok((**referent).clone()),
        Ty::RawPtr { pointee } => Ok((**pointee).clone()),
        other => Err(Unsupported::new(format!(
            "dereferencing `{}`, which is not a pointer",
            other.display()
        ))),
    }
}

/// What a `Ty::Named` mention projects to.
pub enum Nominal {
    Struct(Vec<(String, Ty)>),
    /// `(name, payload types)` per variant, in declaration order.
    Enum(Vec<(String, Vec<Ty>)>),
}

pub fn nominal(db: &dyn Db, ty: &Ty) -> Layout<Nominal> {
    let Ty::Named(named) = ty else {
        return Err(Unsupported::new("a non-nominal type"));
    };
    if let Some(Ty::Record(record)) = hir::type_underlying_for(db, named) {
        return Ok(Nominal::Struct(record.fields.clone()));
    }
    let item = named.decl.to_id(db);
    if let Some(variants) = hir::enum_variants(db, item).as_ref() {
        let substituted = variants
            .iter()
            .map(|(name, payload)| {
                (
                    name.clone(),
                    payload
                        .iter()
                        .map(|ty| hir::substitute_args(ty, &named.decl, &named.args))
                        .collect(),
                )
            })
            .collect();
        return Ok(Nominal::Enum(substituted));
    }
    Err(Unsupported::new(format!(
        "a value of the broken type `{}`",
        ty.display()
    )))
}

/// The layout of an enum value: slot 0 is the variant index, and
/// payload element *j* of EVERY variant lives at `columns[j]`.
///
/// Column-wise, not variant-wise: element `j`'s column is as wide as the
/// widest variant's element `j`, so a payload read needs the element
/// position only — never the variant. That is what makes
/// `ValueExpr::Field` on an enum value compile to a plain slot copy in an
/// arm, without the backend having to re-derive which variant the arm
/// matched.
pub struct EnumLayout {
    pub slots: u32,
    /// Slot offset of payload element `j`, for every position any variant
    /// declares.
    pub columns: Vec<u32>,
    pub variants: Vec<(String, Vec<Ty>)>,
}

impl EnumLayout {
    /// How many slots payload column `position` spans: up to the next
    /// column, or to the end of the value for the last one.
    pub fn column_width(&self, position: usize) -> u32 {
        let next = self
            .columns
            .get(position + 1)
            .copied()
            .unwrap_or(self.slots);
        next - self.columns[position]
    }
}

pub fn enum_layout(db: &dyn Db, ty: &Ty) -> Layout<EnumLayout> {
    let Nominal::Enum(variants) = nominal(db, ty)? else {
        return Err(Unsupported::new(format!(
            "`{}` is not an enum type",
            ty.display()
        )));
    };
    enum_layout_at(db, &variants, 0)
}

fn enum_layout_at(db: &dyn Db, variants: &[(String, Vec<Ty>)], depth: u32) -> Layout<EnumLayout> {
    let arity = variants
        .iter()
        .map(|(_, payload)| payload.len())
        .max()
        .unwrap_or(0);
    let mut columns = Vec::with_capacity(arity);
    let mut offset = 1; // slot 0 is the tag
    for position in 0..arity {
        columns.push(offset);
        let mut widest = 0;
        for (_, payload) in variants {
            if let Some(ty) = payload.get(position) {
                widest = widest.max(slots_at(db, ty, depth + 1)?);
            }
        }
        offset = add_slots(offset, widest)?;
    }
    Ok(EnumLayout {
        slots: offset,
        columns,
        variants: variants.to_vec(),
    })
}

/// Where field `index` of an aggregate starts, and — where it is
/// knowable — what type it has. Handles every carrier
/// `mir::ValueExpr::Field` / `mir::ProjElem::Field` can name: records, named
/// structs, and enums (positional, through the column layout).
pub fn field(db: &dyn Db, ty: &Ty, index: u32) -> Layout<FieldRead> {
    let position = index as usize;
    match ty {
        Ty::Record(record) => {
            let mut offset = 0;
            for (_, field) in record.fields.iter().take(position) {
                offset += slots(db, field)?;
            }
            let ty = record
                .fields
                .get(position)
                .map(|(_, ty)| ty.clone())
                .ok_or_else(|| {
                    Unsupported::new(format!("field {position} of a record without one"))
                })?;
            Ok(FieldRead::Exact { offset, ty })
        }
        Ty::Named(_) => match nominal(db, ty)? {
            Nominal::Struct(fields) => {
                let mut offset = 0;
                for (_, field) in fields.iter().take(position) {
                    offset += slots(db, field)?;
                }
                let ty = fields
                    .get(position)
                    .map(|(_, ty)| ty.clone())
                    .ok_or_else(|| {
                        Unsupported::new(format!("field {position} of a record without one"))
                    })?;
                Ok(FieldRead::Exact { offset, ty })
            }
            // A payload read out of an enum value. The column layout
            // makes the OFFSET independent of the variant — the TYPE is
            // not: two variants may declare different types at the same
            // position, and MIR's `ValueExpr::Field` carries no variant
            // index, so nothing here can say which one this read landed
            // on. `FieldRead::Column` therefore carries no type at all
            // (X10): a caller must size the read from a fact it already
            // has — the destination the read is bound to — rather than
            // guessing from the first variant that declares the position.
            Nominal::Enum(variants) => {
                let layout = enum_layout_at(db, &variants, 0)?;
                let offset = *layout.columns.get(position).ok_or_else(|| {
                    Unsupported::new(format!("payload element {position} of a value without one"))
                })?;
                Ok(FieldRead::Column { offset })
            }
        },
        other => Err(Unsupported::new(format!(
            "a field of `{}`",
            other.display()
        ))),
    }
}

/// What [`field`] found: an aggregate element whose type is known, or an
/// enum's payload column, whose type is not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldRead {
    /// A record field or a named struct's field: the offset, and the
    /// field's exact type.
    Exact { offset: u32, ty: Ty },
    /// A payload column of an enum. The offset is exact; the width
    /// must come from the READ's destination, and no type is available
    /// (see [`field`]). A payload element always starts at its column
    /// offset, and the column is as wide as the widest variant's element
    /// there, so a destination-sized read is both correct and in bounds.
    Column { offset: u32 },
}

impl FieldRead {
    pub fn offset(&self) -> u32 {
        match self {
            FieldRead::Exact { offset, .. } | FieldRead::Column { offset } => *offset,
        }
    }

    /// The element's type, when it is knowable. `None` for an
    /// enum's payload column — a caller that needs a type there must
    /// refuse rather than guess.
    pub fn ty(&self) -> Option<&Ty> {
        match self {
            FieldRead::Exact { ty, .. } => Some(ty),
            FieldRead::Column { .. } => None,
        }
    }
}

/// The element type of an array type, and how wide one element is.
pub fn element(db: &dyn Db, ty: &Ty) -> Layout<(Ty, u32, u32)> {
    let Ty::Array { elem, len } = ty else {
        return Err(Unsupported::new(format!(
            "indexing into `{}`",
            ty.display()
        )));
    };
    let len = array_len(len)?;
    let width = slots(db, elem)?;
    Ok(((**elem).clone(), width, len))
}

/// How to compare two values of a type slot by slot: one entry per slot,
/// saying whether it is an ordinary value slot or the first half of a
/// `str` (offset, length) pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EqSlot {
    /// Compare with `i64.eq`.
    Value,
    /// This slot and the next hold a `(offset, length)` pair: compare the
    /// bytes.
    StrStart,
    /// The length half of a `str` — consumed by the [`EqSlot::StrStart`]
    /// before it.
    StrLen,
}

/// The slot-by-slot equality plan for a type.
///
/// Enums carrying a `str` payload are the one refusal: with a column
/// layout, two values of *different* variants can put a `str` and a
/// number in the same column, and a byte comparison against a number
/// would be nonsense (and could read outside memory). Every other enum
/// compares slot-wise.
pub fn eq_plan(db: &dyn Db, ty: &Ty) -> Layout<Vec<EqSlot>> {
    let mut plan = Vec::new();
    eq_plan_into(db, ty, &mut plan, 0)?;
    Ok(plan)
}

fn eq_plan_into(db: &dyn Db, ty: &Ty, out: &mut Vec<EqSlot>, depth: u32) -> Layout<()> {
    if depth > MAX_TYPE_DEPTH {
        return Err(Unsupported::new("a recursive type"));
    }
    match ty {
        Ty::Unit | Ty::Never | Ty::Fn(_) => Ok(()),
        // A raw pointer compares by address.
        Ty::Bool | Ty::Int(_) | Ty::Char | Ty::RawPtr { .. } => {
            out.push(EqSlot::Value);
            Ok(())
        }
        Ty::Str => {
            out.push(EqSlot::StrStart);
            out.push(EqSlot::StrLen);
            Ok(())
        }
        Ty::Record(record) => {
            for (_, field) in &record.fields {
                eq_plan_into(db, field, out, depth + 1)?;
            }
            Ok(())
        }
        Ty::Array { elem, len } => {
            for _ in 0..array_len(len)? {
                eq_plan_into(db, elem, out, depth + 1)?;
            }
            Ok(())
        }
        Ty::Named(_) => match nominal(db, ty)? {
            Nominal::Struct(fields) => {
                for (_, field) in &fields {
                    eq_plan_into(db, field, out, depth + 1)?;
                }
                Ok(())
            }
            Nominal::Enum(variants) => {
                if variants
                    .iter()
                    .any(|(_, payload)| payload.iter().any(|ty| mentions_str(db, ty, 0)))
                {
                    return Err(Unsupported::new(format!(
                        "`==` on `{}` (an enum carrying `str` payloads)",
                        ty.display()
                    )));
                }
                let layout = enum_layout_at(db, &variants, depth)?;
                for _ in 0..layout.slots {
                    out.push(EqSlot::Value);
                }
                Ok(())
            }
        },
        other => Err(Unsupported::new(format!("`==` on `{}`", other.display()))),
    }
}

fn mentions_str(db: &dyn Db, ty: &Ty, depth: u32) -> bool {
    if depth > MAX_TYPE_DEPTH {
        return true;
    }
    match ty {
        Ty::Str => true,
        Ty::Record(record) => record
            .fields
            .iter()
            .any(|(_, field)| mentions_str(db, field, depth + 1)),
        Ty::Array { elem, .. } => mentions_str(db, elem, depth + 1),
        Ty::Named(_) => match nominal(db, ty) {
            Ok(Nominal::Struct(fields)) => fields
                .iter()
                .any(|(_, field)| mentions_str(db, field, depth + 1)),
            Ok(Nominal::Enum(variants)) => variants
                .iter()
                .any(|(_, payload)| payload.iter().any(|ty| mentions_str(db, ty, depth + 1))),
            Err(_) => true,
        },
        _ => false,
    }
}

/// How one slot of an `extern` item's signature crosses the import
/// boundary. Inside the module every value is `i64` slots; a foreign callee
/// takes the target's own widths, so a value of 32 bits or fewer crosses
/// as an `i32` (WASI's `u32`, an `errno`, an address).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ForeignSlot {
    /// An `i64`, as the module holds it.
    Wide,
    /// An `i32`: wrapped on the way out, extended by `signed` on the way
    /// back in.
    Narrow { signed: bool },
}

impl ForeignSlot {
    pub fn val_type(self) -> ValType {
        match self {
            ForeignSlot::Wide => ValType::I64,
            ForeignSlot::Narrow { .. } => ValType::I32,
        }
    }

    /// Turn the module slot on top of the stack into this foreign slot.
    pub fn emit_to_foreign(self, body: &mut FuncBody) {
        if let ForeignSlot::Narrow { .. } = self {
            body.i32_wrap_i64();
        }
    }

    /// Turn this foreign slot on top of the stack into the module's slot:
    /// a signed integer sign-extended, anything else zero-extended.
    pub fn emit_from_foreign(self, body: &mut FuncBody) {
        match self {
            ForeignSlot::Wide => {}
            ForeignSlot::Narrow { signed: true } => body.i64_extend_i32_s(),
            ForeignSlot::Narrow { signed: false } => body.i64_extend_i32_u(),
        }
    }
}

/// The boundary slot of one parameter or result of type `ty`.
///
/// A scalar, an address or an `ordered` enum (its tag) is one slot; `()`
/// and `!` cross as none. Anything else passed by value is refused: it
/// is not one value a foreign callee takes.
pub fn foreign_slot(db: &dyn Db, ty: &Ty) -> Layout<Option<ForeignSlot>> {
    let int = |kind: IntKind| {
        Ok(Some(if kind.target_bits() <= 32 {
            ForeignSlot::Narrow {
                signed: kind.is_signed(),
            }
        } else {
            ForeignSlot::Wide
        }))
    };
    match ty {
        Ty::Int(kind) => int(*kind),
        Ty::Bool | Ty::Char => Ok(Some(ForeignSlot::Narrow { signed: false })),
        // A wasm32 address, to memory in the target's byte layout. What the
        // foreign side may read there is the language's question (T25), not
        // this backend's.
        Ty::RawPtr { .. } | Ty::Borrow { .. } => int(IntKind::Usize),
        Ty::Named(named) if hir::layout_rule::fixed_layout_of(db, ty).is_some() => {
            match hir::layout_rule::fixed_enum_tag(db, named.decl.to_id(db)) {
                Some(Ty::Int(kind)) => int(kind),
                _ => Err(by_value(ty)),
            }
        }
        Ty::Unit | Ty::Never => Ok(None),
        // The checker refuses these first in an `extern` signature (T25);
        // an `export` signature is this backend's call (G33).
        _ => Err(by_value(ty)),
    }
}

fn by_value(ty: &Ty) -> Unsupported {
    Unsupported::new(format!(
        "a value of type `{}` passed by value (a foreign signature takes scalars, \
         addresses and `ordered` enums: pass anything else by pointer)",
        ty.display()
    ))
}

/// A signature as it crosses the module's boundary, as an `extern` import
/// or an `export`: each value is at most one slot ([`foreign_slot`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignSignature {
    /// One entry per parameter, in order.
    pub params: Vec<Option<ForeignSlot>>,
    pub result: Option<ForeignSlot>,
}

impl ForeignSignature {
    pub fn new(db: &dyn Db, params: &[Ty], ret: &Ty) -> Layout<Self> {
        Ok(ForeignSignature {
            params: (params.iter())
                .map(|ty| foreign_slot(db, ty))
                .collect::<Layout<_>>()?,
            result: foreign_slot(db, ret)?,
        })
    }

    pub fn param_types(&self) -> Vec<ValType> {
        self.params
            .iter()
            .flatten()
            .map(|slot| slot.val_type())
            .collect()
    }

    pub fn result_types(&self) -> Vec<ValType> {
        self.result.iter().map(|slot| slot.val_type()).collect()
    }
}

/// How many bytes one element of `pointee` spans in memory: the stride
/// `add`, `offset` and `copy` count in, and the distance between array
/// elements.
pub fn stride(db: &dyn Db, pointee: &Ty) -> Layout<u32> {
    Ok(memory(db, pointee)?.size)
}

/// The alignment of every shadow-stack frame: the largest any value
/// needs, a 64-bit integer's.
pub const STACK_ALIGN: u32 = 8;

/// How one slot is held in memory: its width, and how a load widens it
/// back into its `i64` slot (a signed value sign-extended, anything else
/// zero-extended, which is how the slot holds it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemScalar {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    /// Both 64-bit integers: the slot is the bit pattern.
    I64,
}

impl MemScalar {
    pub fn bytes(self) -> u32 {
        match self {
            MemScalar::I8 | MemScalar::U8 => 1,
            MemScalar::I16 | MemScalar::U16 => 2,
            MemScalar::I32 | MemScalar::U32 => 4,
            MemScalar::I64 => 8,
        }
    }

    pub fn of_int(kind: IntKind) -> MemScalar {
        match (kind.target_bits(), kind.is_signed()) {
            (8, true) => MemScalar::I8,
            (8, false) => MemScalar::U8,
            (16, true) => MemScalar::I16,
            (16, false) => MemScalar::U16,
            (32, true) => MemScalar::I32,
            (32, false) => MemScalar::U32,
            _ => MemScalar::I64,
        }
    }

    /// The memory bytes of a slot holding `slot`: its low bytes, little
    /// endian, as a store writes them.
    fn encode(self, slot: i64, out: &mut [u8]) {
        let width = self.bytes() as usize;
        out[..width].copy_from_slice(&slot.to_le_bytes()[..width]);
    }

    fn scalar(self) -> MemLayout {
        MemLayout {
            size: self.bytes(),
            align: self.bytes(),
            pieces: vec![Piece::Scalar {
                offset: 0,
                scalar: self,
            }],
            offsets: Vec::new(),
        }
    }
}

/// Where a value of some type sits in memory: the target's byte layout
/// (#16), which is what a foreign callee reads.
///
/// Padding is never written: it is poison, and belongs to the value (T25).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemLayout {
    pub size: u32,
    pub align: u32,
    /// What fills the value's slots, in slot order, each with its byte
    /// offset from the value's address.
    pub pieces: Vec<Piece>,
    /// Byte offset of each field (MIR's index) of a record, or of each
    /// payload column of an enum; empty for anything else.
    pub offsets: Vec<u32>,
}

impl MemLayout {
    /// How many slots the value fills ([`slots`]).
    pub fn slots(&self) -> u32 {
        self.pieces.iter().map(Piece::slots).sum()
    }

    /// Visit every scalar of a value whose slots start at `slot` and whose
    /// bytes start at `offset`.
    pub fn walk(&self, slot: u32, offset: u32, visitor: &mut impl VisitScalars) {
        walk_pieces(&self.pieces, slot, offset, visitor);
    }
}

/// What a load, a store and [`encode`] each do along [`MemLayout::walk`].
pub trait VisitScalars {
    fn scalar(&mut self, slot: u32, offset: u32, scalar: MemScalar);

    /// An enum's payload slots, before any variant's elements.
    fn payload(&mut self, _slots: Range<u32>) {}

    /// Enter the elements of variant `index` of the enum whose tag is in
    /// slot `tag`; `false` skips them.
    fn enter_variant(&mut self, tag: u32, index: usize) -> bool;

    fn leave_variant(&mut self) {}
}

fn walk_pieces(pieces: &[Piece], mut slot: u32, base: u32, visitor: &mut impl VisitScalars) {
    for piece in pieces {
        match piece {
            Piece::Scalar { offset, scalar } => visitor.scalar(slot, base + offset, *scalar),
            Piece::Enum { offset, layout } => {
                visitor.scalar(slot, base + offset, layout.tag);
                visitor.payload(slot + 1..slot + layout.slots);
                for (index, elements) in layout.variants.iter().enumerate() {
                    if elements.is_empty() || !visitor.enter_variant(slot, index) {
                        continue;
                    }
                    for (start, pieces) in elements {
                        walk_pieces(pieces, slot + start, base + offset, visitor);
                    }
                    visitor.leave_variant();
                }
            }
            Piece::Array {
                offset,
                stride,
                len,
                slots,
                elem,
            } => {
                for i in 0..*len {
                    walk_pieces(elem, slot + i * slots, base + offset + i * stride, visitor);
                }
            }
        }
        slot += piece.slots();
    }
}

/// One run of a value's slots as memory holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// One slot, `offset` bytes in.
    Scalar { offset: u32, scalar: MemScalar },
    /// An enum with payloads: its tag and payload columns. Variants put
    /// different types in one column, so a load or store follows the tag.
    Enum {
        offset: u32,
        layout: Arc<EnumMemory>,
    },
    /// An array: `len` elements `stride` bytes apart, each filling
    /// `slots` slots with `elem`.
    Array {
        offset: u32,
        stride: u32,
        len: u32,
        slots: u32,
        elem: Arc<[Piece]>,
    },
}

impl Piece {
    /// How many slots this piece fills.
    pub fn slots(&self) -> u32 {
        match self {
            Piece::Scalar { .. } => 1,
            Piece::Enum { layout, .. } => layout.slots,
            Piece::Array { len, slots, .. } => len * slots,
        }
    }

    fn shifted(&self, by: u32) -> Piece {
        match self {
            Piece::Scalar { offset, scalar } => Piece::Scalar {
                offset: offset + by,
                scalar: *scalar,
            },
            Piece::Enum { offset, layout } => Piece::Enum {
                offset: offset + by,
                layout: layout.clone(),
            },
            Piece::Array {
                offset,
                stride,
                len,
                slots,
                elem,
            } => Piece::Array {
                offset: offset + by,
                stride: *stride,
                len: *len,
                slots: *slots,
                elem: elem.clone(),
            },
        }
    }
}

/// An enum with payloads in memory: the tag at offset 0, then payload
/// column `j` at `offsets[j]` ([`MemLayout::offsets`]), as wide and as aligned
/// as the widest and most aligned of the variants' elements there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumMemory {
    pub tag: MemScalar,
    /// The enum's slots ([`EnumLayout::slots`]).
    pub slots: u32,
    /// Per variant, each payload element: the slot it starts at within
    /// the enum (its column, [`EnumLayout::columns`]), and its pieces at
    /// their offsets from the enum's address.
    pub variants: Vec<Vec<(u32, Vec<Piece>)>>,
}

/// The memory layout of `ty`.
pub fn memory(db: &dyn Db, ty: &Ty) -> Layout<MemLayout> {
    memory_at(db, ty, 0)
}

fn too_large() -> Unsupported {
    Unsupported::new("a value of more than 4GiB")
}

fn align_up(offset: u32, align: u32) -> Layout<u32> {
    offset.checked_next_multiple_of(align).ok_or_else(too_large)
}

fn memory_at(db: &dyn Db, ty: &Ty, depth: u32) -> Layout<MemLayout> {
    if depth > MAX_TYPE_DEPTH {
        return Err(Unsupported::new("a recursive type"));
    }
    match ty {
        Ty::Unit | Ty::Never | Ty::Fn(_) => Ok(MemLayout {
            size: 0,
            align: 1,
            pieces: Vec::new(),
            offsets: Vec::new(),
        }),
        Ty::Bool => Ok(MemScalar::U8.scalar()),
        Ty::Int(kind) => Ok(MemScalar::of_int(*kind).scalar()),
        // A Unicode scalar value.
        Ty::Char => Ok(MemScalar::U32.scalar()),
        // A wasm32 address.
        Ty::RawPtr { .. } | Ty::Borrow { .. } => Ok(address().scalar()),
        // (offset, length), each a `usize`.
        Ty::Str => Ok(MemLayout {
            size: 2 * address().bytes(),
            align: address().bytes(),
            pieces: vec![
                Piece::Scalar {
                    offset: 0,
                    scalar: address(),
                },
                Piece::Scalar {
                    offset: address().bytes(),
                    scalar: address(),
                },
            ],
            offsets: Vec::new(),
        }),
        Ty::Record(record) => record_memory(db, &record.fields, None, depth),
        Ty::Array { elem, len } => {
            let len = array_len(len)?;
            let elem = memory_at(db, elem, depth + 1)?;
            let size = elem.size.checked_mul(len).ok_or_else(too_large)?;
            // Every slot takes a byte or more, so `size` bounds the slots.
            let slots = elem.slots();
            let pieces = if slots == 0 {
                Vec::new()
            } else {
                vec![Piece::Array {
                    offset: 0,
                    stride: elem.size,
                    len,
                    slots,
                    elem: elem.pieces.into(),
                }]
            };
            Ok(MemLayout {
                size,
                align: elem.align,
                pieces,
                offsets: Vec::new(),
            })
        }
        Ty::Named(_) => match nominal(db, ty)? {
            Nominal::Struct(fields) => {
                let fixed = match hir::layout_rule::fixed_layout_of(db, ty) {
                    Some(_) => Some(ordered_layout(db, ty)?),
                    None => None,
                };
                record_memory(db, &fields, fixed.as_ref(), depth)
            }
            Nominal::Enum(variants) => enum_memory(db, ty, &variants, depth),
        },
        Ty::Param(_) | Ty::Infer(_) | Ty::UnresolvedNumber | Ty::Error => Err(no_layout(ty)),
    }
}

/// How memory holds an address, a `usize` and an `isize`'s bits.
fn address() -> MemScalar {
    MemScalar::of_int(IntKind::Usize)
}

/// The `layout` crate's layout of the `ordered` type `ty` on the build target.
fn ordered_layout(db: &dyn Db, ty: &Ty) -> Layout<::layout::FixedLayout> {
    ::layout::fixed_layout(db, ty, ::layout::BUILD_DATA_MODEL)
        .cloned()
        .map_err(|err| Unsupported::new(err.to_string()))
}

/// Each field's byte offset, in MIR's (name-sorted) field order, and the
/// record's size and alignment. An `ordered` struct's offsets are `fixed`'s;
/// any other record's fields are placed most aligned first, which leaves
/// the least padding (their order is unspecified, M25).
fn field_offsets(
    db: &dyn Db,
    fields: &[(String, Ty)],
    fixed: Option<&::layout::FixedLayout>,
    depth: u32,
) -> Layout<(Vec<u32>, Vec<MemLayout>, u32, u32)> {
    let layouts = fields
        .iter()
        .map(|(_, ty)| memory_at(db, ty, depth + 1))
        .collect::<Layout<Vec<_>>>()?;
    if let Some(fixed) = fixed {
        let offsets = fields
            .iter()
            .map(|(name, _)| {
                let (_, offset) = fixed
                    .offsets
                    .iter()
                    .find(|(field, _)| field == name)
                    .ok_or_else(|| Unsupported::new(format!("the field `{name}`'s offset")))?;
                u32::try_from(*offset).map_err(|_| too_large())
            })
            .collect::<Layout<Vec<_>>>()?;
        let size = u32::try_from(fixed.size).map_err(|_| too_large())?;
        let align = u32::try_from(fixed.align).map_err(|_| too_large())?;
        return Ok((offsets, layouts, size, align));
    }
    let mut order: Vec<usize> = (0..fields.len()).collect();
    order.sort_by_key(|&index| std::cmp::Reverse(layouts[index].align));
    let mut offsets = vec![0; fields.len()];
    let mut size = 0;
    let mut align = 1;
    for index in order {
        let field = &layouts[index];
        size = align_up(size, field.align)?;
        offsets[index] = size;
        size = size.checked_add(field.size).ok_or_else(too_large)?;
        align = align.max(field.align);
    }
    Ok((offsets, layouts, align_up(size, align)?, align))
}

fn record_memory(
    db: &dyn Db,
    fields: &[(String, Ty)],
    fixed: Option<&::layout::FixedLayout>,
    depth: u32,
) -> Layout<MemLayout> {
    let (offsets, layouts, size, align) = field_offsets(db, fields, fixed, depth)?;
    let pieces = (offsets.iter().zip(&layouts))
        .flat_map(|(&offset, field)| field.pieces.iter().map(move |piece| piece.shifted(offset)))
        .collect();
    Ok(MemLayout {
        size,
        align,
        pieces,
        offsets,
    })
}

/// The tag of an enum in memory: an `ordered` enum's declared integer, or
/// the narrowest unsigned integer that numbers a plain enum's variants.
fn enum_tag(db: &dyn Db, ty: &Ty, variants: usize) -> Layout<MemScalar> {
    if let Ty::Named(named) = ty
        && hir::layout_rule::fixed_layout_of(db, ty).is_some()
    {
        return match hir::layout_rule::fixed_enum_tag(db, named.decl.to_id(db)) {
            Some(Ty::Int(kind)) => Ok(MemScalar::of_int(kind)),
            _ => Err(Unsupported::new(format!(
                "the `ordered` enum `{}` without an integer tag",
                ty.display()
            ))),
        };
    }
    Ok(match variants {
        0..=0x100 => MemScalar::U8,
        0x101..=0x1_0000 => MemScalar::U16,
        _ => MemScalar::U32,
    })
}

fn enum_memory(
    db: &dyn Db,
    ty: &Ty,
    variants: &[(String, Vec<Ty>)],
    depth: u32,
) -> Layout<MemLayout> {
    let tag = enum_tag(db, ty, variants.len())?;
    let slots = enum_layout_at(db, variants, depth)?;
    if slots.columns.is_empty() {
        return Ok(tag.scalar());
    }
    let elements = variants
        .iter()
        .map(|(_, payload)| {
            payload
                .iter()
                .map(|ty| memory_at(db, ty, depth + 1))
                .collect::<Layout<Vec<_>>>()
        })
        .collect::<Layout<Vec<_>>>()?;
    let mut size = tag.bytes();
    let mut align = tag.bytes();
    let mut columns = Vec::with_capacity(slots.columns.len());
    for position in 0..slots.columns.len() {
        let in_column = elements.iter().filter_map(|payload| payload.get(position));
        let column_align = in_column.clone().map(|e| e.align).max().unwrap_or(1);
        let column_size = in_column.map(|e| e.size).max().unwrap_or(0);
        size = align_up(size, column_align)?;
        columns.push(size);
        size = size.checked_add(column_size).ok_or_else(too_large)?;
        align = align.max(column_align);
    }
    let variants = elements
        .iter()
        .map(|payload| {
            (payload.iter().enumerate())
                .map(|(position, element)| {
                    let pieces = (element.pieces.iter())
                        .map(|piece| piece.shifted(columns[position]))
                        .collect();
                    (slots.columns[position], pieces)
                })
                .collect()
        })
        .collect();
    Ok(MemLayout {
        size: align_up(size, align)?,
        align,
        pieces: vec![Piece::Enum {
            offset: 0,
            layout: Arc::new(EnumMemory {
                tag,
                slots: slots.slots,
                variants,
            }),
        }],
        offsets: columns,
    })
}

/// The bytes a value's slots are in memory, as stores would write them;
/// padding is zero. What bakes a `static` into the module's data.
pub fn encode(layout: &MemLayout, slots: &[i64]) -> Vec<u8> {
    assert_eq!(slots.len(), layout.slots() as usize, "one value per slot");
    let mut out = vec![0; layout.size as usize];
    layout.walk(
        0,
        0,
        &mut Encode {
            slots,
            out: &mut out,
        },
    );
    out
}

struct Encode<'a> {
    slots: &'a [i64],
    out: &'a mut [u8],
}

impl VisitScalars for Encode<'_> {
    fn scalar(&mut self, slot: u32, offset: u32, scalar: MemScalar) {
        scalar.encode(self.slots[slot as usize], &mut self.out[offset as usize..]);
    }

    fn enter_variant(&mut self, tag: u32, index: usize) -> bool {
        self.slots[tag as usize] == index as i64
    }
}

/// Substitute an instance's generic arguments through a type — the step
/// that turns MIR's decl-keyed (erased) types into the concrete types a
/// layout can be computed from.
pub fn substitute(ty: &Ty, item: &hir::ItemLoc, args: &[GenericArg]) -> Ty {
    if args.is_empty() {
        return ty.clone();
    }
    hir::substitute_args(ty, item, args)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use base_db::RootDatabase;
    use hir::{ConstArgValue, IntKind, Region, Ty};

    use super::*;

    /// A borrow is one address slot at any depth, in an `extern` signature
    /// too.
    // TODO(#286): source cannot write a borrow in an `extern`
    // signature, so only this test reaches that layout.
    #[test]
    fn a_borrow_is_one_address_slot_at_any_depth() {
        let db = RootDatabase::default();
        let borrow = Ty::Borrow {
            mutable: true,
            region: Region::Erased,
            referent: Arc::new(Ty::Int(IntKind::I64)),
        };
        let in_record = Ty::record(vec![("at".to_owned(), borrow.clone())]);
        let in_array = Ty::Array {
            elem: Arc::new(borrow.clone()),
            len: ConstArgValue::Int(2),
        };
        assert_eq!(slots(&db, &borrow), Ok(1));
        assert_eq!(slots(&db, &in_record), Ok(1));
        assert_eq!(slots(&db, &in_array), Ok(2));
    }

    /// A borrow crossing an `extern` signature is one `i32` address, as a
    /// raw pointer is, whatever it points to: memory is in the target's
    /// byte layout.
    // TODO(#286): source cannot write a borrow in an `extern`
    // signature, so only this test reaches it.
    #[test]
    fn a_borrow_crosses_an_extern_signature_as_an_address() {
        let db = RootDatabase::default();
        let borrow = |referent: Ty| Ty::Borrow {
            mutable: true,
            region: Region::Erased,
            referent: Arc::new(referent),
        };
        let bytes = borrow(Ty::Array {
            elem: Arc::new(Ty::Int(IntKind::U8)),
            len: ConstArgValue::Int(4),
        });
        let address = Ok(Some(ForeignSlot::Narrow { signed: false }));
        assert_eq!(foreign_slot(&db, &bytes), address);
        assert_eq!(foreign_slot(&db, &borrow(Ty::Int(IntKind::U64))), address);
    }

    /// Scalars take their natural width and alignment; a plain record
    /// puts its most aligned fields first.
    #[test]
    fn memory_holds_scalars_at_their_natural_width() {
        let db = RootDatabase::default();
        let size = |ty: &Ty| memory(&db, ty).map(|memory| (memory.size, memory.align));
        assert_eq!(size(&Ty::Bool), Ok((1, 1)));
        assert_eq!(size(&Ty::Int(IntKind::I16)), Ok((2, 2)));
        assert_eq!(size(&Ty::Int(IntKind::Usize)), Ok((4, 4)));
        assert_eq!(size(&Ty::Int(IntKind::U64)), Ok((8, 8)));
        assert_eq!(size(&Ty::Str), Ok((8, 4)));
        let bytes = Ty::Array {
            elem: Arc::new(Ty::Int(IntKind::U8)),
            len: ConstArgValue::Int(3),
        };
        assert_eq!(size(&bytes), Ok((3, 1)));
        // `a: u8, b: u64, c: u16` would take 24 bytes in declared order.
        let record = Ty::record(vec![
            ("a".to_owned(), Ty::Int(IntKind::U8)),
            ("b".to_owned(), Ty::Int(IntKind::U64)),
            ("c".to_owned(), Ty::Int(IntKind::U16)),
        ]);
        assert_eq!(size(&record), Ok((16, 8)));
        assert_eq!(
            memory(&db, &record).map(|memory| memory.offsets),
            Ok(vec![10, 0, 8])
        );
    }

    /// A slot count or size past `u32` is refused, not wrapped, and an
    /// array is one piece however long it is.
    #[test]
    fn huge_types_are_counted_not_wrapped() {
        let db = RootDatabase::default();
        let array = |elem: Ty, len: u128| Ty::Array {
            elem: Arc::new(elem),
            len: ConstArgValue::Int(len),
        };
        let row = array(Ty::Int(IntKind::U8), 65536);
        let half = array(row.clone(), 32768);
        assert_eq!(slots(&db, &half), Ok(1 << 31));
        assert_eq!(stride(&db, &half), Ok(1 << 31));
        assert_eq!(memory(&db, &half).map(|memory| memory.pieces.len()), Ok(1));

        let full = array(row, 65536);
        assert_eq!(slots(&db, &full), Err(too_many_slots()));
        assert_eq!(stride(&db, &full), Err(too_large()));
        let halves = Ty::record(vec![("a".to_owned(), half.clone()), ("b".to_owned(), half)]);
        assert_eq!(slots(&db, &halves), Err(too_many_slots()));
        assert_eq!(stride(&db, &halves), Err(too_large()));
    }
}
