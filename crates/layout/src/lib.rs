//! Layouts: whether a type's layout rule can give it bytes, and what an
//! `ordered` type's rule makes of them on a build target (T25, X19). hir
//! carries the rule a declaration names (G32); the checks, the data model,
//! sizes and offsets live here, above hir and below MIR and the backends.
//! Every type without a fixed layout keeps the backend's own, which stays
//! unobservable.

use base_db::Db;
use hir::item_tree::FixedLayoutDecl;
use hir::layout_rule::{declared_fields, fixed_enum_tag, fixed_layout_of};

mod checks;

pub use checks::{diagnostics, error_owners, field_refusal, range_traps};
use hir::{ConstArgValue, IntKind, ItemLoc, Ty};

/// The sizes a build target gives pointers and `usize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DataModel {
    pub pointer_bytes: u64,
}

impl DataModel {
    /// wasm32: 4-byte pointers and `usize`.
    pub const ILP32: DataModel = DataModel { pointer_bytes: 4 };
    /// x86-64 and aarch64: 8-byte pointers and `usize`.
    pub const LP64: DataModel = DataModel { pointer_bytes: 8 };

    /// The largest size a type may have: the greatest `usize`.
    fn max_size(self) -> u64 {
        u64::MAX >> (64 - 8 * self.pointer_bytes)
    }
}

/// The data model of the program being built (T26).
pub const BUILD_DATA_MODEL: DataModel = DataModel {
    pointer_bytes: hir::POINTER_BITS as u64 / 8,
};

/// Where the bytes of an `ordered` type go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedLayout {
    pub size: u64,
    pub align: u64,
    /// A struct's fields and their offsets, in declared order; empty for
    /// every other type.
    pub offsets: Vec<(String, u64)>,
}

/// The bytes of an integer of `kind`.
pub fn int_bytes(kind: IntKind, model: DataModel) -> u64 {
    match kind {
        IntKind::I8 | IntKind::U8 => 1,
        IntKind::I16 | IntKind::U16 => 2,
        IntKind::I32 | IntKind::U32 => 4,
        IntKind::I64 | IntKind::U64 => 8,
        IntKind::Usize | IntKind::Isize => model.pointer_bytes,
    }
}

/// The layout of `ty` under `model`, or why it has none. Computed once per
/// type and model: a layout call in a loop asks it every time.
pub fn fixed_layout(db: &dyn Db, ty: &Ty, model: DataModel) -> Result<FixedLayout, String> {
    let key = LayoutKey::new(db, ty.clone(), model.pointer_bytes);
    fixed_layout_query(db, key).clone()
}

#[salsa::interned(debug)]
struct LayoutKey<'db> {
    #[returns(ref)]
    ty: Ty,
    pointer_bytes: u64,
}

#[salsa::tracked(returns(ref))]
fn fixed_layout_query<'db>(db: &'db dyn Db, key: LayoutKey<'db>) -> Result<FixedLayout, String> {
    let model = DataModel {
        pointer_bytes: key.pointer_bytes(db),
    };
    layout_in(db, key.ty(db), model, &mut Vec::new())
}

/// Why `ty`, met while measuring, has no fixed layout.
fn refusal(db: &dyn Db, ty: &Ty) -> String {
    let written = ty.display();
    field_refusal(db, ty, &|| written.clone())
        .unwrap_or_else(|| format!("`{written}` has no fixed layout"))
}

fn scalar(bytes: u64) -> FixedLayout {
    FixedLayout {
        size: bytes,
        align: bytes,
        offsets: Vec::new(),
    }
}

fn too_large(ty: &Ty, model: DataModel) -> String {
    format!(
        "`{}` does not fit the {}-bit target's address space",
        ty.display(),
        8 * model.pointer_bytes
    )
}

/// `layout`, if its size fits `model`'s address space.
fn fitting(layout: FixedLayout, ty: &Ty, model: DataModel) -> Result<FixedLayout, String> {
    if layout.size > model.max_size() {
        return Err(too_large(ty, model));
    }
    Ok(layout)
}

/// [`fixed_layout`], with the structs being measured on `outer`: one met
/// again holds itself, which its declaration already reports.
fn layout_in(
    db: &dyn Db,
    ty: &Ty,
    model: DataModel,
    outer: &mut Vec<ItemLoc>,
) -> Result<FixedLayout, String> {
    match ty {
        Ty::Int(kind) => Ok(scalar(int_bytes(*kind, model))),
        Ty::Bool => Ok(scalar(1)),
        Ty::RawPtr { .. } => Ok(scalar(model.pointer_bytes)),
        Ty::Array { elem, len } => {
            let ConstArgValue::Int(count) = len else {
                return Err(format!(
                    "`{}` has a length only an instance knows, `{}`",
                    ty.display(),
                    len.display()
                ));
            };
            let elem = layout_in(db, elem, model, outer)?;
            let size = u64::try_from(*count)
                .ok()
                .and_then(|count| elem.size.checked_mul(count))
                .ok_or_else(|| too_large(ty, model))?;
            let layout = FixedLayout {
                size,
                align: elem.align,
                offsets: Vec::new(),
            };
            fitting(layout, ty, model)
        }
        Ty::Named(named) => match fixed_layout_of(db, ty) {
            Some(FixedLayoutDecl::Enum { .. }) => match fixed_enum_tag(db, named.decl.to_id(db)) {
                Some(Ty::Int(kind)) => Ok(scalar(int_bytes(kind, model))),
                _ => Err(format!("`{}` has no integer tag", ty.display())),
            },
            Some(FixedLayoutDecl::Struct { .. }) => {
                if outer.contains(&named.decl) {
                    return Err(format!(
                        "`{}` holds itself by value, so it has no size",
                        ty.display()
                    ));
                }
                outer.push(named.decl.clone());
                let layout = struct_layout(db, ty, model, outer);
                outer.pop();
                fitting(layout?, ty, model)
            }
            None => Err(refusal(db, ty)),
        },
        _ => Err(refusal(db, ty)),
    }
}

/// Declaration order, each field at the next offset its alignment allows,
/// the size rounded up to the largest alignment.
fn struct_layout(
    db: &dyn Db,
    ty: &Ty,
    model: DataModel,
    outer: &mut Vec<ItemLoc>,
) -> Result<FixedLayout, String> {
    let Some(fields) = declared_fields(db, ty) else {
        return Err(format!("`{}` has no fixed layout", ty.display()));
    };
    let mut offsets = Vec::with_capacity(fields.len());
    let mut size: u64 = 0;
    let mut align: u64 = 1;
    for (name, field_ty) in fields {
        let field = layout_in(db, &field_ty, model, outer)?;
        size = size
            .checked_next_multiple_of(field.align)
            .ok_or_else(|| too_large(ty, model))?;
        offsets.push((name, size));
        size = size
            .checked_add(field.size)
            .ok_or_else(|| too_large(ty, model))?;
        align = align.max(field.align);
    }
    Ok(FixedLayout {
        size: size
            .checked_next_multiple_of(align)
            .ok_or_else(|| too_large(ty, model))?,
        align,
        offsets,
    })
}

/// What a layout call asks, answered for `ty` under `model`: only an
/// `ordered` type is measured (T25).
pub fn answer(
    db: &dyn Db,
    question: &hir::LayoutQuestion,
    ty: &Ty,
    model: DataModel,
) -> Result<u64, String> {
    if fixed_layout_of(db, ty).is_none() {
        return Err(format!(
            "`{}` measures an `ordered` type, and `{}` is not one",
            question.name(),
            ty.display()
        ));
    }
    let layout = fixed_layout(db, ty, model)?;
    match question {
        hir::LayoutQuestion::Size => Ok(layout.size),
        hir::LayoutQuestion::Align => Ok(layout.align),
        hir::LayoutQuestion::Offset(field) => (layout.offsets.iter())
            .find(|(name, _)| **name == **field)
            .map(|(_, offset)| *offset)
            .ok_or_else(|| format!("`{}` has no field `{field}`", ty.display())),
    }
}

#[cfg(test)]
mod tests;
