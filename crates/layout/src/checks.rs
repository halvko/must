//! What a declaration must be for its layout rule to give it bytes, judged
//! per declaration and never per instance (T25): no type holds itself by
//! value, an `ordered` struct's fields have fixed layouts, an `ordered`
//! enum's tag numbers its variants, and an `extern` signature takes only
//! machine words by value.

use base_db::{Db, SourceFile};
use hir::item_tree::FixedLayoutDecl;
use hir::layout_rule::{fixed_enum_tag, fixed_layout_of};
use hir::{Diagnostic, IntKind, ItemId, ItemLoc, Severity, Ty};
use syntax::TextRange;
use syntax::ast::{self, AstNode as _};

/// Every layout error of `file`'s declarations.
#[salsa::tracked(returns(ref))]
pub fn diagnostics(db: &dyn Db, file: SourceFile) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for &item in hir::file_item_ids(db, file) {
        if hir::is_extern(db, item) {
            signature_diagnostics(db, item, &mut diagnostics);
            continue;
        }
        let Some(ast::Item::TypeItem(decl)) = hir::item_source(db, item) else {
            continue;
        };
        match decl.body() {
            Some(ast::Expr::RecordExpr(record)) => {
                struct_diagnostics(db, item, &record, &mut diagnostics);
            }
            Some(ast::Expr::EnumExpr(en)) => {
                enum_diagnostics(db, item, &en, &mut diagnostics);
            }
            _ => {}
        }
    }
    diagnostics
}

/// Why `ty` (written `written`) may not be a field of an `ordered`
/// struct, or `None` when it may: an integer, `bool`, a raw pointer, an
/// `ordered` type or an array of these, whatever the array's length.
pub fn field_refusal(db: &dyn Db, ty: &Ty, written: &dyn Fn() -> String) -> Option<String> {
    match ty {
        Ty::Int(_) | Ty::Bool | Ty::RawPtr { .. } | Ty::Error => None,
        Ty::Array { elem, .. } => field_refusal(db, elem, &|| elem.display()),
        Ty::Named(_) if fixed_layout_of(db, ty).is_some() => None,
        Ty::Param(param) => Some(format!(
            "`{}` has no fixed layout; a type parameter reaches an `ordered` \
             struct only through a raw pointer",
            param.name
        )),
        _ => Some(format!(
            "`{}` has no fixed layout; a field of an `ordered` struct is an \
             integer, `bool`, a raw pointer, an `ordered` type or an array of them",
            written()
        )),
    }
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

fn holds_itself(me: &ItemLoc, through: &str) -> String {
    format!(
        "`{}` holds itself by value through `{through}`, so it has no size",
        me.display_name()
    )
}

/// The struct `item`: no field holds the struct itself by value, which
/// would leave it no size under any rule; an `ordered` struct's fields all
/// have fixed layouts.
fn struct_diagnostics(
    db: &dyn Db,
    item: ItemId<'_>,
    record: &ast::RecordExpr,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(Ty::Record(fields)) = hir::type_underlying(db, item) else {
        return;
    };
    let ordered = record.layout().is_some();
    let me = hir::item_loc(db, item);
    for field in record.fields() {
        let (Some(name), Some(written)) = (field.name_ref(), field.ty()) else {
            continue;
        };
        let name = name.text();
        let Some((_, ty)) = fields.fields.iter().find(|(field, _)| *field == name) else {
            continue;
        };
        let range = written.syntax().text_range();
        let refusal = ordered
            .then(|| field_refusal(db, ty, &|| written.syntax().text().to_string()))
            .flatten();
        if let Some(message) = refusal {
            diagnostics.push(error(range, message));
        } else if holds_by_value(db, ty, &me) {
            diagnostics.push(error(range, holds_itself(&me, &name)));
        }
    }
}

/// Whether a value of `ty` holds a value of the type `target` declares,
/// through fields, payloads and array elements.
fn holds_by_value(db: &dyn Db, ty: &Ty, target: &ItemLoc) -> bool {
    walk_held(db, ty, &mut Vec::new(), 0, &mut |named| {
        named.decl == *target
    })
}

/// How deep a walk follows types that grow as it goes
/// (`type K = enum::<T> { X(K::<[T; 1]>) }`): such a type holds itself,
/// and its own declaration says so.
const MAX_HELD_DEPTH: u32 = 32;

/// Calls `visit` on every named type a value of `ty` holds by value,
/// through fields, payloads and array elements, until it returns `true`;
/// whether it did. `seen` holds the types already walked, arguments
/// included: one declaration at two arguments holds different things.
fn walk_held(
    db: &dyn Db,
    ty: &Ty,
    seen: &mut Vec<Ty>,
    depth: u32,
    visit: &mut dyn FnMut(&hir::NamedTy) -> bool,
) -> bool {
    match ty {
        Ty::Array { elem, .. } => walk_held(db, elem, seen, depth, visit),
        Ty::Record(record) => {
            (record.fields.iter()).any(|(_, field)| walk_held(db, field, seen, depth, visit))
        }
        Ty::Named(named) => {
            if visit(named) {
                return true;
            }
            if depth >= MAX_HELD_DEPTH || seen.contains(ty) {
                return false;
            }
            seen.push(ty.clone());
            (held_by(db, named).iter()).any(|held| walk_held(db, held, seen, depth + 1, visit))
        }
        _ => false,
    }
}

/// Every payload type of the enum `decl` at `args`; none for any other
/// declaration.
fn enum_payloads(db: &dyn Db, decl: &ItemLoc, args: &[hir::GenericArg]) -> Vec<Ty> {
    let Some(variants) = hir::enum_variants(db, decl.to_id(db)) else {
        return Vec::new();
    };
    (0..variants.len() as u32)
        .flat_map(|index| hir::variant_payload_tys(db, decl, args, index))
        .collect()
}

/// The enum `item`: no payload holds the enum itself by value; an
/// `ordered` enum's tag is an integer type wide enough to number every
/// variant from 0.
fn enum_diagnostics(
    db: &dyn Db,
    item: ItemId<'_>,
    en: &ast::EnumExpr,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let me = hir::item_loc(db, item);
    let variants = hir::enum_variants(db, item).clone().unwrap_or_default();
    for (variant, (name, payloads)) in en.variants().zip(&variants) {
        for (written, ty) in variant.payload_types().zip(payloads) {
            if holds_by_value(db, ty, &me) {
                diagnostics.push(error(
                    written.syntax().text_range(),
                    holds_itself(&me, name),
                ));
            }
        }
    }
    let Some(layout) = en.layout() else {
        return;
    };
    let (Some(written), Some(tag)) = (layout.tag_type(), fixed_enum_tag(db, item)) else {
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
                    "an `ordered` enum's tag is an integer type, and `{}` is not one",
                    other.display()
                ),
            ));
            return;
        }
    };
    let bits = u64::from(tag_bits(kind));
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
/// integer, `bool`, pointer, borrow or `ordered` enum, each one
/// machine word (T25). An aggregate goes by pointer.
fn signature_diagnostics(db: &dyn Db, item: ItemId<'_>, diagnostics: &mut Vec<Diagnostic>) {
    let Some(ast::Item::StaticItem(decl)) = hir::item_source(db, item) else {
        return;
    };
    let Some(ast::Type::FnType(written)) = decl.ty() else {
        return;
    };
    let Ty::Fn(sig) = hir::signature(db, item) else {
        return;
    };
    // The refusal, and whether writing `.&raw` after the type fixes it.
    let crosses = |ty: &Ty| match ty {
        Ty::Int(_) | Ty::Bool | Ty::RawPtr { .. } | Ty::Borrow { .. } | Ty::Error => None,
        Ty::Named(_) => match fixed_layout_of(db, ty) {
            Some(FixedLayoutDecl::Enum { .. }) => None,
            Some(FixedLayoutDecl::Struct { .. }) => Some((
                format!(
                    "an `ordered` struct crosses an `extern` signature by pointer: `{}.&raw`",
                    ty.display()
                ),
                true,
            )),
            None => Some((by_value(ty), false)),
        },
        other => Some((by_value(other), false)),
    };
    let refuse = |written: ast::Type, (message, by_pointer): (String, bool)| {
        let range = written.syntax().text_range();
        Diagnostic {
            fix: by_pointer.then(|| syntax::Fix {
                label: "Pass it by pointer".to_owned(),
                edits: vec![syntax::TextEdit {
                    range: TextRange::empty(range.end()),
                    insert: ".&raw".to_owned(),
                }],
                new_files: Vec::new(),
            }),
            ..error(range, message)
        }
    };
    for (written, ty) in written.params_types().into_iter().zip(&sig.params) {
        if let (Some(written), Some(refusal)) = (written, crosses(ty)) {
            diagnostics.push(refuse(written, refusal));
        }
    }
    if !matches!(sig.ret, Ty::Unit | Ty::Never)
        && let Some(written) = written.ret_type().and_then(|ret| ret.ty())
        && let Some(refusal) = crosses(&sig.ret)
    {
        diagnostics.push(refuse(written, refusal));
    }
}

fn by_value(ty: &Ty) -> String {
    format!(
        "`{}` cannot cross an `extern` signature by value; integers, `bool`, \
         pointers and `ordered` enums can",
        ty.display()
    )
}

/// The bits of an integer tag: `usize` and `isize` count at 32, the
/// narrowest pointer of any target, so the check needs none.
fn tag_bits(kind: IntKind) -> u32 {
    kind.bits().unwrap_or(32)
}

/// The owners of `file`'s layout errors.
#[salsa::tracked(returns(ref))]
pub fn error_owners(db: &dyn Db, file: SourceFile) -> hir::ErrorOwners {
    hir::owners_of(db, file, diagnostics(db, file))
}

/// The layout errors of `library` that trap in another file than their own.
/// A type that holds another by value has no layout when that one has
/// none, so its mentions trap with the other's errors too.
#[salsa::tracked(returns(ref))]
fn library_errors<'db>(
    db: &'db dyn Db,
    library: hir::library::LibraryId<'db>,
) -> hir::LibraryErrors {
    let own = hir::LibraryErrors::merged(
        (library.files(db).into_iter()).map(|member| (member, error_owners(db, member))),
    );
    // Nothing to spread: the walk below is a cost of the error case only.
    if own.decls.is_empty() {
        return own;
    }
    let mut errors = own.clone();
    for file in library.files(db) {
        for &item in hir::file_item_ids(db, file) {
            if !matches!(hir::item_source(db, item), Some(ast::Item::TypeItem(_))) {
                continue;
            }
            let decl = hir::item_loc(db, item);
            // The declaration itself comes first, so its own errors lead.
            let mut held = vec![decl.clone()];
            let ty = Ty::Named(hir::NamedTy::plain(decl.clone()));
            walk_held(db, &ty, &mut Vec::new(), 0, &mut |named| {
                if !held.contains(&named.decl) {
                    held.push(named.decl.clone());
                }
                false
            });
            let mut messages: Vec<String> = Vec::new();
            for message in held
                .iter()
                .flat_map(|other| own.decls.get(other).into_iter().flatten())
            {
                if !messages.contains(message) {
                    messages.push(message.clone());
                }
            }
            if !messages.is_empty() {
                errors.decls.insert(decl, messages);
            }
        }
    }
    errors
}

/// The fields of the struct, or the payloads of the enum, `named` names.
fn held_by(db: &dyn Db, named: &hir::NamedTy) -> Vec<Ty> {
    match hir::type_underlying_for(db, named) {
        Some(Ty::Record(record)) => record.fields.iter().map(|(_, ty)| ty.clone()).collect(),
        _ => enum_payloads(db, &named.decl, &named.args),
    }
}

/// Where layout errors trap in `item`, as [`hir::range_traps`] places hir's:
/// a declaration's error wherever the declaration is named.
#[salsa::tracked(returns(ref))]
pub fn range_traps<'db>(db: &'db dyn Db, item: ItemId<'db>) -> Vec<(hir::TrapSite, String)> {
    let file = item.file(db);
    let library = hir::library::library_of(db, file);
    hir::traps_in(
        db,
        item,
        error_owners(db, file),
        library_errors(db, library),
    )
}
