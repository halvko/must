//! What a declaration must be for its layout rule to give it bytes, judged
//! per declaration and never per instance (T25): no type holds itself by
//! value, an `ordered` struct's fields have fixed layouts and the struct
//! fits the build target's address space, an `ordered` enum's tag numbers
//! its variants, and an `extern` signature takes only machine words by
//! value.

use base_db::{Db, SourceFile};
use hir::item_tree::FixedLayoutDecl;
use hir::layout_rule::{fixed_enum_tag, fixed_layout_of};
use hir::{Diagnostic, IntKind, ItemId, ItemLoc, Severity, Ty};
use rustc_hash::{FxHashMap, FxHashSet};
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
/// have fixed layouts, and the struct fits the build target's address
/// space (T26).
fn struct_diagnostics(
    db: &dyn Db,
    item: ItemId<'_>,
    record: &ast::RecordExpr,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(Ty::Record(fields)) = hir::type_underlying(db, item) else {
        return;
    };
    let ordered = record.layout();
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
            .is_some()
            .then(|| field_refusal(db, ty, &|| written.syntax().text().to_string()))
            .flatten()
            .or_else(|| holds_by_value(db, ty, &me).then(|| holds_itself(&me, &name)));
        if let Some(message) = refusal {
            diagnostics.push(error(range, message));
            continue;
        }
        if ordered.is_none() {
            continue;
        }
        if let Err(too_large @ crate::LayoutError::TooLarge { .. }) =
            crate::fixed_layout(db, ty, crate::BUILD_DATA_MODEL)
            && !refused_where_declared(db, ty)
        {
            diagnostics.push(error(range, too_large.to_string()));
        }
    }
    // The error names the struct itself only when every field fits and
    // their sum does not; a field that does not fit is refused already,
    // here or where its type is declared.
    let me_ty = Ty::Named(hir::NamedTy::plain(me));
    if let Some(layout) = ordered
        && let Err(too_large @ crate::LayoutError::TooLarge { ty, .. }) =
            crate::fixed_layout(db, &me_ty, crate::BUILD_DATA_MODEL)
        && *ty == me_ty
    {
        diagnostics.push(error(layout.syntax().text_range(), too_large.to_string()));
    }
}

/// Whether `ty` is too large because of an argument-free `ordered` type,
/// which its own declaration already refuses. A generic instance is
/// refused on the field that wrote its arguments.
fn refused_where_declared(db: &dyn Db, ty: &Ty) -> bool {
    match ty {
        Ty::Array { elem, .. } => refused_where_declared(db, elem),
        Ty::Named(named) => {
            named.args.is_empty()
                && matches!(
                    crate::fixed_layout(db, ty, crate::BUILD_DATA_MODEL),
                    Err(crate::LayoutError::TooLarge { .. })
                )
        }
        _ => false,
    }
}

/// Whether a value of `ty` holds a value of the type `target` declares,
/// through fields, payloads and array elements.
fn holds_by_value(db: &dyn Db, ty: &Ty, target: &ItemLoc) -> bool {
    holds(
        ty,
        target,
        held_summaries(db, hir::library::library_of(db, target.file)),
    )
}

/// Whether the type `decl` declares holds itself by value, whatever its
/// arguments (the declaration is already an error).
pub fn is_self_holding(db: &dyn Db, decl: &ItemLoc) -> bool {
    held_summaries(db, hir::library::library_of(db, decl.file))
        .get(decl)
        .is_some_and(|summary| summary.decls.contains(decl))
}

/// [`holds_by_value`], read off `summaries`.
fn holds(ty: &Ty, target: &ItemLoc, summaries: &FxHashMap<ItemLoc, Held>) -> bool {
    match ty {
        Ty::Array { elem, .. } => holds(elem, target, summaries),
        Ty::Record(record) => {
            (record.fields.iter()).any(|(_, field)| holds(field, target, summaries))
        }
        Ty::Named(named) => {
            let Some(summary) = summaries.get(&named.decl) else {
                // Every declaration `held_in` reaches is summarized, and
                // `holds` steps only where `held_in` does.
                debug_assert!(false, "no summary for `{}`", named.decl.display_name());
                return named.decl == *target;
            };
            named.decl == *target
                || summary.decls.contains(target)
                || (summary.params.iter()).any(|&index| match named.args.get(index as usize) {
                    Some(hir::GenericArg::Ty(arg)) => holds(arg, target, summaries),
                    _ => false,
                })
        }
        _ => false,
    }
}

/// What a value of a type holds by value: the declarations, and, for a
/// type written in a declaration, which of that declaration's parameters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Held {
    decls: FxHashSet<ItemLoc>,
    params: Vec<u32>,
}

impl Held {
    fn add(&mut self, other: Held) {
        self.decls.extend(other.decls);
        for param in other.params {
            if !self.params.contains(&param) {
                self.params.push(param);
            }
        }
    }
}

/// What `ty` holds by value: for `D::<args>`, `D`, whatever `D` holds, and
/// what the arguments hold in the positions `D` holds by value.
fn held_in(ty: &Ty, summaries: &FxHashMap<ItemLoc, Held>) -> Held {
    let mut held = Held::default();
    match ty {
        Ty::Param(param) => held.params.push(param.index),
        Ty::Array { elem, .. } => held.add(held_in(elem, summaries)),
        Ty::Record(record) => {
            for (_, field) in record.fields.iter() {
                held.add(held_in(field, summaries));
            }
        }
        Ty::Named(named) => {
            // Read off the summary, never expanded: a type that grows
            // (`K::<[T; 1]>`) is answered like any other.
            held.decls.insert(named.decl.clone());
            if let Some(summary) = summaries.get(&named.decl) {
                held.decls.extend(summary.decls.iter().cloned());
                for &index in &summary.params {
                    if let Some(hir::GenericArg::Ty(arg)) = named.args.get(index as usize) {
                        held.add(held_in(arg, summaries));
                    }
                }
            }
        }
        _ => {}
    }
    held
}

/// The fields of the struct, or the payloads of the enum, `decl` declares,
/// as written (its parameters unsubstituted).
fn declared_holds(db: &dyn Db, decl: &ItemLoc) -> Vec<Ty> {
    let item = decl.to_id(db);
    match hir::type_underlying(db, item) {
        Some(Ty::Record(record)) => record.fields.iter().map(|(_, ty)| ty.clone()).collect(),
        _ => (hir::enum_variants(db, item).iter().flatten())
            .flat_map(|(_, payloads)| payloads.iter().cloned())
            .collect(),
    }
}

/// What each declaration `library`'s types reach holds by value, whatever
/// its arguments, and which of its parameters it holds.
#[salsa::tracked(returns(ref))]
fn held_summaries<'db>(
    db: &'db dyn Db,
    library: hir::library::LibraryId<'db>,
) -> FxHashMap<ItemLoc, Held> {
    let mut decls: Vec<(ItemLoc, Vec<Ty>)> = Vec::new();
    let mut pending: Vec<ItemLoc> = Vec::new();
    for file in library.files(db) {
        for &item in hir::file_item_ids(db, file) {
            if matches!(hir::item_source(db, item), Some(ast::Item::TypeItem(_))) {
                pending.push(hir::item_loc(db, item));
            }
        }
    }
    let mut summaries: FxHashMap<ItemLoc, Held> = FxHashMap::default();
    loop {
        for decl in pending.drain(..) {
            if !summaries.contains_key(&decl) {
                summaries.insert(decl.clone(), Held::default());
                let holds = declared_holds(db, &decl);
                decls.push((decl, holds));
            }
        }
        // A least fixpoint over the declaration graph, which is finite:
        // every round only adds, so the loop ends.
        loop {
            let mut changed = false;
            for (decl, holds) in &decls {
                let mut held = Held::default();
                for ty in holds {
                    held.add(held_in(ty, &summaries));
                }
                let entry = summaries.entry(decl.clone()).or_default();
                let before = (entry.decls.len(), entry.params.len());
                entry.add(held);
                changed |= before != (entry.decls.len(), entry.params.len());
            }
            if !changed {
                break;
            }
        }
        // A declaration some summary holds but none covers (another
        // library's, or one only an argument brings in) is summarized
        // next, and the fixpoint reruns.
        pending.extend(
            (summaries.values())
                .flat_map(|held| held.decls.iter())
                .filter(|decl| !summaries.contains_key(*decl))
                .cloned()
                .collect::<FxHashSet<_>>(),
        );
        if pending.is_empty() {
            return summaries;
        }
    }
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
    // Nothing to spread.
    if own.decls.is_empty() {
        return own;
    }
    let summaries = held_summaries(db, library);
    let mut errors = own.clone();
    for file in library.files(db) {
        for &item in hir::file_item_ids(db, file) {
            if !matches!(hir::item_source(db, item), Some(ast::Item::TypeItem(_))) {
                continue;
            }
            let decl = hir::item_loc(db, item);
            // The declaration itself comes first, so its own errors lead;
            // the rest in a fixed order, whatever the set's.
            let mut others: Vec<&ItemLoc> = (summaries.get(&decl).iter())
                .flat_map(|summary| &summary.decls)
                .filter(|other| **other != decl && own.decls.contains_key(*other))
                .collect();
            others.sort_by_key(|other| (other.file.path(db).clone(), other.display_name()));
            let held = std::iter::once(&decl).chain(others);
            let mut messages: Vec<String> = Vec::new();
            for message in held.flat_map(|other| own.decls.get(other).into_iter().flatten()) {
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
