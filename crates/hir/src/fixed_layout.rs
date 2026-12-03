//! Fixed layouts: the bytes of an `extern(ordered)` type, which are a
//! contract with foreign code (T25). Every other type's layout belongs to
//! the backend and stays unobservable.

use base_db::Db;
use ena::unify::InPlaceUnificationTable;
use syntax::TextRange;
use syntax::ast::{self, AstNode as _};

use crate::ty::{ConstArgValue, IntKind, NamedTy, Ty};
use crate::{Diagnostic, ItemId, ItemLoc, Severity, TypeRef, item_tree::ExternDecl};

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
}

/// The data model of the program being built.
// TODO: halvko/must#305: the build target picks it; the wasm backend is
// wasm32, whose `usize` and pointers are 4 bytes.
pub const BUILD_DATA_MODEL: DataModel = DataModel::LP64;

/// Where the bytes of an `extern(ordered)` type go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedLayout {
    pub size: u64,
    pub align: u64,
    /// A struct's field offsets, indexed like its fields in [`Ty::Record`]
    /// (name-sorted); empty for every other type.
    pub offsets: Vec<u64>,
}

/// The [`ExternDecl`] of the type `ty` names, when it names an
/// `extern(ordered)` type.
pub fn extern_decl_of<'db>(db: &'db dyn Db, ty: &Ty) -> Option<&'db ExternDecl> {
    let Ty::Named(named) = ty else {
        return None;
    };
    crate::item_tree::extern_decl(db, named.decl.to_id(db)).as_ref()
}

/// Whether `ty` names an `extern(ordered)` enum.
pub fn is_extern_enum(db: &dyn Db, ty: &Ty) -> bool {
    matches!(extern_decl_of(db, ty), Some(ExternDecl::Enum { .. }))
}

/// The tag type an `extern(ordered)` enum declares, lowered.
#[salsa::tracked]
pub fn extern_enum_tag<'db>(db: &'db dyn Db, item: ItemId<'db>) -> Option<Ty> {
    let Some(ExternDecl::Enum { tag: Some(tag) }) = crate::item_tree::extern_decl(db, item) else {
        return None;
    };
    Some(lower_in_decl(db, item, tag))
}

/// `type_ref` written in `item`'s declaration, lowered under its binder.
fn lower_in_decl(db: &dyn Db, item: ItemId<'_>, type_ref: &TypeRef) -> Ty {
    let generics = crate::item_data(db, item)
        .as_ref()
        .map(|data| data.generics.clone())
        .unwrap_or_default();
    let scope = crate::ty::generic_param_scope(db, item, &generics);
    let mut table = InPlaceUnificationTable::new();
    crate::ty::erase_infer(&crate::ty::lower_type_ref_in(
        db,
        item.file(db),
        type_ref,
        &mut table,
        &scope,
    ))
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

/// Why `ty` (written `written`) may not be a field of an `extern(ordered)`
/// struct, or `None` when it may: an integer, `bool`, a raw pointer, an
/// `extern(ordered)` type or an array of these, whatever the array's length.
pub fn field_refusal(db: &dyn Db, ty: &Ty, written: &dyn Fn() -> String) -> Option<String> {
    match ty {
        Ty::Int(_) | Ty::Bool | Ty::RawPtr { .. } | Ty::Error => None,
        Ty::Array { elem, .. } => field_refusal(db, elem, &|| elem.display()),
        Ty::Named(_) if extern_decl_of(db, ty).is_some() => None,
        Ty::Param(param) => Some(format!(
            "`{}` has no fixed layout; a type parameter reaches an `extern(ordered)` \
             struct only through a raw pointer",
            param.name
        )),
        _ => Some(format!(
            "`{}` has no fixed layout; a field of an `extern(ordered)` struct is an \
             integer, `bool`, a raw pointer, an `extern(ordered)` type or an array of them",
            written()
        )),
    }
}

/// The layout of `ty` under `model`, or why it has none.
pub fn fixed_layout(db: &dyn Db, ty: &Ty, model: DataModel) -> Result<FixedLayout, String> {
    layout_in(db, ty, model, &mut Vec::new())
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

fn too_large(ty: &Ty) -> String {
    format!("`{}` is too large to measure", ty.display())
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
            let count = u64::try_from(*count).map_err(|_| too_large(ty))?;
            Ok(FixedLayout {
                size: elem.size.checked_mul(count).ok_or_else(|| too_large(ty))?,
                align: elem.align,
                offsets: Vec::new(),
            })
        }
        Ty::Named(named) => match extern_decl_of(db, ty) {
            Some(ExternDecl::Enum { .. }) => match extern_enum_tag(db, named.decl.to_id(db)) {
                Some(Ty::Int(kind)) => Ok(scalar(int_bytes(kind, model))),
                _ => Err(format!("`{}` has no integer tag", ty.display())),
            },
            Some(ExternDecl::Struct { field_order }) => {
                if outer.contains(&named.decl) {
                    return Err(format!(
                        "`{}` holds itself by value, so it has no size",
                        ty.display()
                    ));
                }
                outer.push(named.decl.clone());
                let layout = struct_layout(db, named, field_order, model, outer);
                outer.pop();
                layout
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
    named: &NamedTy,
    field_order: &[String],
    model: DataModel,
    outer: &mut Vec<ItemLoc>,
) -> Result<FixedLayout, String> {
    let ty = Ty::Named(named.clone());
    let Some(Ty::Record(record)) = crate::ty::type_underlying_for(db, named) else {
        return Err(format!("`{}` has no fixed layout", ty.display()));
    };
    let mut offsets = vec![0; record.fields.len()];
    let mut size: u64 = 0;
    let mut align: u64 = 1;
    for name in field_order {
        let Some(index) = record.fields.iter().position(|(field, _)| field == name) else {
            continue;
        };
        let field = layout_in(db, &record.fields[index].1, model, outer)?;
        size = size
            .checked_next_multiple_of(field.align)
            .ok_or_else(|| too_large(&ty))?;
        offsets[index] = size;
        size = size.checked_add(field.size).ok_or_else(|| too_large(&ty))?;
        align = align.max(field.align);
    }
    Ok(FixedLayout {
        size: size
            .checked_next_multiple_of(align)
            .ok_or_else(|| too_large(&ty))?,
        align,
        offsets,
    })
}

fn error(range: TextRange, message: String) -> Diagnostic {
    Diagnostic {
        range,
        severity: Severity::Error,
        message,
        fix: None,
        related: Vec::new(),
    }
}

/// The `extern(ordered)` struct `item`: every field has a fixed layout, and
/// none holds the struct itself by value, which would leave it no size.
pub(crate) fn struct_diagnostics(
    db: &dyn Db,
    item: ItemId<'_>,
    record: &ast::RecordExpr,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(Ty::Record(fields)) = crate::ty::type_underlying(db, item) else {
        return;
    };
    let me = crate::item_loc(db, item);
    for field in record.fields() {
        let (Some(name), Some(written)) = (field.name_ref(), field.ty()) else {
            continue;
        };
        let name = name.text();
        let Some((_, ty)) = fields.fields.iter().find(|(field, _)| *field == name) else {
            continue;
        };
        let range = written.syntax().text_range();
        if let Some(message) = field_refusal(db, ty, &|| written.syntax().text().to_string()) {
            diagnostics.push(error(range, message));
        } else if holds_by_value(db, ty, &me, &mut Vec::new()) {
            diagnostics.push(error(
                range,
                format!(
                    "`{}` holds itself by value through `{name}`, so it has no size",
                    me.display_name()
                ),
            ));
        }
    }
}

/// Whether a value of `ty` holds a value of the struct `target`, through
/// fields and array elements; `seen` holds the structs already visited.
fn holds_by_value(db: &dyn Db, ty: &Ty, target: &ItemLoc, seen: &mut Vec<ItemLoc>) -> bool {
    match ty {
        Ty::Array { elem, .. } => holds_by_value(db, elem, target, seen),
        Ty::Named(named) => {
            if named.decl == *target {
                return true;
            }
            if seen.contains(&named.decl)
                || !matches!(extern_decl_of(db, ty), Some(ExternDecl::Struct { .. }))
            {
                return false;
            }
            seen.push(named.decl.clone());
            let Some(Ty::Record(record)) = crate::ty::type_underlying_for(db, named) else {
                return false;
            };
            (record.fields.iter()).any(|(_, field)| holds_by_value(db, field, target, seen))
        }
        _ => false,
    }
}

/// The `extern(ordered)` enum `item`: its tag is an integer type wide
/// enough to number every variant from 0.
pub(crate) fn enum_diagnostics(
    db: &dyn Db,
    item: ItemId<'_>,
    en: &ast::EnumExpr,
    layout: &ast::ExternLayout,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let (Some(written), Some(tag)) = (layout.tag_type(), extern_enum_tag(db, item)) else {
        return;
    };
    let range = written.syntax().text_range();
    let kind = match tag {
        Ty::Int(kind) => kind,
        Ty::Error => return,
        other => {
            diagnostics.push(error(
                range,
                format!(
                    "an `extern(ordered)` enum's tag is an integer type, and `{}` is not one",
                    other.display()
                ),
            ));
            return;
        }
    };
    let bits = 8 * int_bytes(kind, BUILD_DATA_MODEL);
    let numbers = 1u128 << (bits - u64::from(kind.is_signed()));
    let count = en.variants().count() as u128;
    if count > numbers {
        diagnostics.push(error(
            range,
            format!(
                "`{}` numbers at most {numbers} variants, and this enum has {count}",
                kind.name()
            ),
        ));
    }
}

/// What crosses the signature of the `extern` item `item` by value: an
/// integer, `bool`, pointer, borrow or `extern(ordered)` enum, each one
/// machine word (T25). An aggregate goes by pointer.
pub(crate) fn signature_diagnostics(
    db: &dyn Db,
    item: ItemId<'_>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(ast::Item::StaticItem(decl)) = crate::item_source(db, item) else {
        return;
    };
    let Some(ast::Type::FnType(written)) = decl.ty() else {
        return;
    };
    let Ty::Fn(sig) = crate::ty::signature(db, item) else {
        return;
    };
    let crosses = |ty: &Ty| match ty {
        Ty::Int(_) | Ty::Bool | Ty::RawPtr { .. } | Ty::Borrow { .. } | Ty::Error => None,
        Ty::Named(_) => match extern_decl_of(db, ty) {
            Some(ExternDecl::Enum { .. }) => None,
            Some(ExternDecl::Struct { .. }) => Some(format!(
                "an `extern(ordered)` struct crosses an `extern` signature by pointer: `{}.&raw`",
                ty.display()
            )),
            None => Some(by_value(ty)),
        },
        other => Some(by_value(other)),
    };
    for (written, ty) in written.params_types().into_iter().zip(&sig.params) {
        if let (Some(written), Some(message)) = (written, crosses(ty)) {
            diagnostics.push(error(written.syntax().text_range(), message));
        }
    }
    if !matches!(sig.ret, Ty::Unit | Ty::Never)
        && let Some(written) = written.ret_type().and_then(|ret| ret.ty())
        && let Some(message) = crosses(&sig.ret)
    {
        diagnostics.push(error(written.syntax().text_range(), message));
    }
}

fn by_value(ty: &Ty) -> String {
    format!(
        "`{}` cannot cross an `extern` signature by value; integers, `bool`, \
         pointers and `extern(ordered)` enums can",
        ty.display()
    )
}
