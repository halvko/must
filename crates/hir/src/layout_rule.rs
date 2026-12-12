//! Layout rules: which rule a type declaration names (G32), and what that
//! rule's declaration says beyond its shape. Whether the rule can give the
//! declaration bytes, and which, is the `layout` crate's (X19).

use base_db::Db;
use ena::unify::InPlaceUnificationTable;

use crate::ty::Ty;
use crate::{ItemId, TypeRef, item_tree::FixedLayoutDecl};

/// The [`FixedLayoutDecl`] of the type `ty` names, when it names an
/// `ordered` type.
pub fn fixed_layout_of<'db>(db: &'db dyn Db, ty: &Ty) -> Option<&'db FixedLayoutDecl> {
    let Ty::Named(named) = ty else {
        return None;
    };
    crate::item_tree::fixed_layout_decl(db, named.decl.to_id(db)).as_ref()
}

/// The tag type an `ordered` enum declares, lowered.
#[salsa::tracked]
pub fn fixed_enum_tag<'db>(db: &'db dyn Db, item: ItemId<'db>) -> Option<Ty> {
    let Some(FixedLayoutDecl::Enum { tag: Some(tag) }) =
        crate::item_tree::fixed_layout_decl(db, item)
    else {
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

/// The fields of the `ordered` struct `ty` names, in declared
/// order, with their types.
pub fn declared_fields(db: &dyn Db, ty: &Ty) -> Option<Vec<(String, Ty)>> {
    let Some(FixedLayoutDecl::Struct { field_order }) = fixed_layout_of(db, ty) else {
        return None;
    };
    let Ty::Named(named) = ty else {
        return None;
    };
    let Some(Ty::Record(record)) = crate::ty::type_underlying_for(db, named) else {
        return None;
    };
    let fields = field_order.iter().filter_map(|name| {
        let (_, ty) = record.fields.iter().find(|(field, _)| field == name)?;
        Some((name.clone(), ty.clone()))
    });
    Some(fields.collect())
}
