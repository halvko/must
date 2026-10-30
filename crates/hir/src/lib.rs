//! Semantic layer: item tree, body lowering, name resolution, type inference.
//!
//! Query layering (the incrementality firewall): everything range-carrying
//! is split from everything range-free, and items see each other only
//! through range-free, value-comparable data. An edit inside one body can
//! therefore only reach other items if a *value* on that path changes.

pub mod body;
pub mod capability;
pub mod const_check;
pub mod constraint;
pub mod conversion_check;
pub mod diag;
pub mod dot_chains;
pub mod groups;
pub mod infer;
pub mod inferred_signature;
pub mod item_tree;
pub mod layout_rule;
pub mod library;
pub mod linear_check;
pub mod links;
pub mod names;
pub mod outlives;
pub mod scopes;
pub mod suggest;
pub mod traits;
pub mod trap_sites;
pub mod ty;
pub mod unsafe_check;
mod usefulness;

#[cfg(test)]
mod tests;

use base_db::{Db, SourceFile, parse};
use syntax::ast::{self, AstNode as _};
use syntax::{TextRange, TextSize};

pub use body::{
    BindingId, Body, BodySourceMap, ExprId, PatId, PlaceChain, PlaceRoot, body_with_source_map,
};
pub use const_check::ConstCheckDiagnostic;
pub use constraint::Cause;
pub use constraint::{RegionConstraint, RegionConstraintReason};
pub use conversion_check::ConversionCheckDiagnostic;
pub use infer::{InferenceDiagnostic, InferenceResult, LayoutQuestion, Missing, TurbofishList};
pub use inferred_signature::{
    InferredSignature, SignaturePart, inferred_signature, insert_inferred_signature,
};
pub use item_tree::{
    Constness, ExternLink, FixedLayoutDecl, ItemKind, ItemTree, MemberHome, TypeDeclData, TypeRef,
    fixed_layout_decl, item_source, trait_requirements, type_decl,
};
pub use outlives::{OutlivesDiagnostic, outlives_check};
pub use scopes::{
    ALLOC_RESULT_NAME, Builtin, ConstLegality, ExprScopes, FileScope, NEXT_CHAR_NAME,
    OUT_OF_RANGE_NAME, READ_LINE_RESULT_NAME, RESULT_NAME, Resolution, SyntheticDecl, TypeScope,
    UTF8_RESULT_NAME, alloc_result_loc, conversion_result, expr_scopes, file_scope,
    index_is_a_call, next_char_loc, out_of_range, prelude_check_index_loc, prelude_index_loc,
    read_line_result_loc, resolutions, result_loc, synthetic_decl_loc, synthetic_decl_named,
    synthetic_decls, type_scope, utf8_result_loc,
};
pub use traits::{
    BoundSlot, MemberDotOffer, bound_dot_offers, bound_slots, builtin_can_implement,
    builtin_dot_members, concrete_dot_offers, dict_param_count, trait_can_be_bound,
    trait_can_be_implemented, type_item_can_implement,
};
pub use trap_sites::{
    BodyError, ErrorOwners, LibraryErrors, TrapSite, error_owners, owners_of, range_traps,
    trap_sites_for_pats, traps_in,
};
pub use ty::{
    ConstArgValue, DerefReceiver, DotOffer, DotReach, Fit, FnTy, GenericArg, IntKind, IntValue,
    NamedTy, ReceiverShape, RecordTy, Region, RegionVar, ResolvedVariant, Safety, Scalar,
    SelfPosition, Ty, annotation_text, deref_receiver, dispatches_on, dot_offer, dot_reach,
    enum_variants, holds_shared_mut, is_shared_mut_field, member_self_position, member_self_ty,
    receiver_takes, render_variant, signature, substitute_args, type_underlying,
    type_underlying_for, value_fit, variant_payload_tys, variant_payloads_for, widens_to,
};
pub use unsafe_check::UnsafeCheckDiagnostic;

/// Stable identity of a top-level item — or of one MEMBER of a type
/// item's attachment chain (`impl Self { ... }`), when [`Self::member`] is
/// set: survives edits to other items, reordering of unrelated code, and
/// any edit inside its own body.
///
/// Used as a *query key*. Inside query *values* use [`ItemLoc`], which is
/// lifetime-free (salsa values holding `'db` ids would need `salsa::Update`).
#[salsa::interned(debug)]
pub struct ItemId<'db> {
    pub file: SourceFile,
    #[returns(ref)]
    pub name: String,
    /// Which occurrence of `name` in the file (0-based); keeps duplicates
    /// and unnamed (broken) items distinct.
    pub disambiguator: u32,
    /// `Some((member name, member disambiguator))` for a member of the
    /// item's `with`-chain (`impl Self { ... }`) — NAME-KEYED, never
    /// positional, so editing a sibling member never changes this
    /// identity. `None` for the item itself.
    pub member: Option<(String, u32)>,
}

/// Lifetime-free reference to an item, carrying the same identity as
/// [`ItemId`] (name + disambiguator, *not* a positional index): inserting an
/// unrelated item above doesn't change any `ItemLoc`, so query values that
/// embed one — resolutions, MIR constants, eval origins — backdate across
/// item reordering.
///
/// One pointer wide: it is embedded in nearly every type (`Ty::Named`,
/// `Ty::Param`, `Region::Param`), MIR constant and runtime value, so its
/// fields live behind a shared [`ItemLocData`] and a clone is a count bump.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ItemLoc(std::sync::Arc<ItemLocData>);

/// The fields of an [`ItemLoc`], read through its `Deref`.
#[derive(PartialEq, Eq, Hash)]
pub struct ItemLocData {
    pub file: SourceFile,
    pub name: std::sync::Arc<str>,
    pub disambiguator: u32,
    /// The member half of a member identity (see [`ItemId::member`]);
    /// `None` for top-level items.
    pub member: Option<(std::sync::Arc<str>, u32)>,
}

impl std::ops::Deref for ItemLoc {
    type Target = ItemLocData;

    fn deref(&self) -> &ItemLocData {
        &self.0
    }
}

/// Prints the fields as the location's own, under the name `ItemLoc`.
impl std::fmt::Debug for ItemLoc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ItemLocData {
            file,
            name,
            disambiguator,
            member,
        } = &*self.0;
        f.debug_struct("ItemLoc")
            .field("file", file)
            .field("name", name)
            .field("disambiguator", disambiguator)
            .field("member", member)
            .finish()
    }
}

impl ItemLoc {
    fn new(
        file: SourceFile,
        name: std::sync::Arc<str>,
        disambiguator: u32,
        member: Option<(std::sync::Arc<str>, u32)>,
    ) -> ItemLoc {
        ItemLoc(std::sync::Arc::new(ItemLocData {
            file,
            name,
            disambiguator,
            member,
        }))
    }

    /// The item's name, or `this item` when it has none.
    pub fn name_or_this_item(&self) -> &str {
        if self.name.is_empty() {
            "this item"
        } else {
            &self.name
        }
    }

    /// A top-level (non-member) location.
    pub fn top_level(file: SourceFile, name: std::sync::Arc<str>, disambiguator: u32) -> ItemLoc {
        ItemLoc::new(file, name, disambiguator, None)
    }

    /// One inherent member of `owner`, name-keyed. The only way to build a
    /// member location: the owner half is copied wholesale, so a caller can
    /// never pair one owner's file with another's name.
    pub fn member(owner: &ItemLoc, name: &str, disambiguator: u32) -> ItemLoc {
        ItemLoc::new(
            owner.file,
            owner.name.clone(),
            owner.disambiguator,
            Some((std::sync::Arc::from(name), disambiguator)),
        )
    }

    /// The item a member location belongs to; `None` for a top-level one.
    pub fn owner(&self) -> Option<ItemLoc> {
        self.member.as_ref()?;
        Some(ItemLoc::top_level(
            self.file,
            self.name.clone(),
            self.disambiguator,
        ))
    }

    /// Always succeeds (interning): an `ItemLoc` held across an edit that
    /// deleted the item yields an id whose queries all answer the empty/
    /// error case — total, never a panic.
    pub fn to_id<'db>(&self, db: &'db dyn Db) -> ItemId<'db> {
        ItemId::new(
            db,
            self.file,
            self.name.to_string(),
            self.disambiguator,
            self.member
                .as_ref()
                .map(|(name, dis)| (name.to_string(), *dis)),
        )
    }

    /// The name for messages — a member's own name for member locations;
    /// unnamed (broken) items render as `?`.
    pub fn display_name(&self) -> &str {
        if let Some((member, _)) = &self.member {
            return member;
        }
        if self.name.is_empty() {
            "?"
        } else {
            &self.name
        }
    }
}

pub fn item_loc(db: &dyn Db, item: ItemId<'_>) -> ItemLoc {
    ItemLoc::new(
        item.file(db),
        std::sync::Arc::from(item.name(db).as_str()),
        item.disambiguator(db),
        item.member(db)
            .map(|(name, dis)| (std::sync::Arc::from(name.as_str()), dis)),
    )
}

/// Whether `item` has a generic binder (an inherent member counts its
/// owner's). Its body sees rigid params, so its calls never fill an
/// inference group's holes (T11).
pub fn is_generic_body(db: &dyn Db, item: ItemId<'_>) -> bool {
    item_data(db, item)
        .as_ref()
        .is_some_and(|data| !data.generics.is_empty())
}

/// The owning type item of a member id (`None` for top-level items).
pub fn member_owner<'db>(db: &'db dyn Db, item: ItemId<'db>) -> Option<ItemId<'db>> {
    item.member(db)?;
    Some(ItemId::new(
        db,
        item.file(db),
        item.name(db).clone(),
        item.disambiguator(db),
        None,
    ))
}

/// The checkable unit owning `node`: the enclosing top-level item — or the
/// enclosing MEMBER id when `node` sits inside an `impl Self` member of a
/// type item's `with`-chain (member bodies are checkable units of their
/// own). The IDE layer's one way from syntax to the id whose
/// body/inference queries know about the node.
pub fn checkable_item_at<'db>(
    db: &'db dyn Db,
    file: SourceFile,
    node: &syntax::SyntaxNode,
) -> Option<ItemId<'db>> {
    let item_node = node.ancestors().find(|n| ast::Item::can_cast(n.kind()))?;
    let root = parse(db, file).syntax_node();
    let index = root
        .children()
        .filter(|n| ast::Item::can_cast(n.kind()))
        .position(|n| n == item_node)?;
    let item = *file_item_ids(db, file).get(index)?;
    if let Some(member_node) = node.ancestors().find_map(ast::Member::cast)
        && let Some(decl) = item_source(db, item)
        && let Some(source) = item_tree::semantic_member_sources(&decl)
            .into_iter()
            .find(|source| source.member.syntax() == member_node.syntax())
    {
        return Some(ItemId::new(
            db,
            file,
            item.name(db).clone(),
            item.disambiguator(db),
            Some((source.name, source.disambiguator)),
        ));
    }
    Some(item)
}

/// The item's position in its file (= its index in [`item_tree`]). `None`
/// for a stale `ItemId` held across an edit that removed the item.
pub fn item_index(db: &dyn Db, item: ItemId<'_>) -> Option<usize> {
    file_item_ids(db, item.file(db))
        .iter()
        .position(|&it| it == item)
}

/// The compiler-provided declaration `item` is, if any — the declarations
/// that exist without source (see [`scopes::synthetic_decls`]). Their
/// item-tree-level queries ([`item_data`], [`type_decl`]) answer the builtin
/// shape; source-level queries ([`item_source`], [`item_index`]) answer the
/// empty case, exactly like a stale id.
///
/// The name is enough because the prelude file holds nothing else
/// ([`scopes::prelude_loc`]), and a file that declares the name itself never
/// gets the builtin into its scope in the first place — that is where
/// shadowing happens.
pub fn synthetic_decl(db: &dyn Db, item: ItemId<'_>) -> Option<&'static scopes::SyntheticDecl> {
    if item.file(db) != base_db::prelude_file(db) {
        return None;
    }
    scopes::synthetic_decl_named(item.name(db))
}

/// Whether `item` is declared `extern`.
#[salsa::tracked]
pub fn is_extern<'db>(db: &'db dyn Db, item: ItemId<'db>) -> bool {
    // Tracked rather than inlined: `item_data` changes on any edit to the
    // declaration, this bit almost never does, so callers get early cutoff.
    item_data(db, item)
        .as_ref()
        .is_some_and(|data| data.is_extern)
}

/// The name the host calls an `export` item by. `None` for every other item.
#[salsa::tracked(returns(ref))]
pub fn export_name<'db>(db: &'db dyn Db, item: ItemId<'db>) -> Option<String> {
    item_data(db, item)
        .as_ref()
        .and_then(|data| data.export_name.clone())
}

/// The `export` items of `library`, in item order, each with its name.
#[salsa::tracked(returns(ref))]
pub fn library_exports<'db>(
    db: &'db dyn Db,
    library: library::LibraryId<'db>,
) -> Vec<(String, ItemLoc)> {
    library::library_item_ids(db, library)
        .iter()
        .filter_map(|&item| Some((export_name(db, item).clone()?, item_loc(db, item))))
        .collect()
}

/// The `export` items of `library` whose name another of its `export` items
/// also takes, each paired with the first such other item. In item order.
#[salsa::tracked(returns(ref))]
pub fn export_name_clashes<'db>(
    db: &'db dyn Db,
    library: library::LibraryId<'db>,
) -> Vec<(ItemLoc, ItemLoc)> {
    let exports = library_exports(db, library);
    let mut by_name: rustc_hash::FxHashMap<&str, Vec<&ItemLoc>> = Default::default();
    for (name, item) in exports {
        by_name.entry(name).or_default().push(item);
    }
    let mut clashes = Vec::new();
    for (name, item) in exports {
        let namesakes = &by_name[name.as_str()];
        if let Some(&other) = namesakes.iter().find(|&&other| other != item) {
            clashes.push((item.clone(), other.clone()));
        }
    }
    clashes
}

/// What is wrong with `item` as an `export`, on any host: the host calls
/// one function, so the value must be a function and not generic. Which
/// types its signature may hold is the backend's call (P05), unlike an
/// `extern`'s (T25).
// TODO(#330): check export signatures by T25's by-value rule.
fn export_problem(db: &dyn Db, item: ItemId<'_>) -> Option<String> {
    if is_generic_body(db, item) {
        return Some(diag::EXPORT_NOT_GENERIC.to_owned());
    }
    match ty::signature(db, item) {
        Ty::Fn(_) => None,
        ty if ty.contains_error() => None,
        _ => Some(diag::EXPORT_IS_A_FN.to_owned()),
    }
}

/// The `extern` items of `library` that declare a link (E6) another of its
/// `extern` items also declares with a different type, each paired with
/// the first such other item. In item order.
#[salsa::tracked(returns(ref))]
pub fn extern_link_clashes<'db>(
    db: &'db dyn Db,
    library: library::LibraryId<'db>,
) -> Vec<(ItemLoc, ItemLoc)> {
    let mut by_link: Vec<(&item_tree::ExternLink, Vec<ItemId<'db>>)> = Vec::new();
    for &item in library::library_item_ids(db, library) {
        let Some(Ok(link)) = links::extern_link_resolution(db, item) else {
            continue;
        };
        match by_link.iter_mut().find(|(known, _)| *known == link) {
            Some((_, items)) => items.push(item),
            None => by_link.push((link, vec![item])),
        }
    }
    let mut clashes = Vec::new();
    for (_, items) in by_link.iter().filter(|(_, items)| items.len() > 1) {
        for &item in items {
            let ty = ty::signature(db, item);
            // A broken type carries its own error.
            if ty.contains_error() {
                continue;
            }
            let other = items.iter().find(|&&other| {
                let other_ty = ty::signature(db, other);
                !other_ty.contains_error() && other_ty != ty
            });
            if let Some(&other) = other {
                clashes.push((item_loc(db, item), item_loc(db, other)));
            }
        }
    }
    clashes
}

/// The item-tree entry for `item` (its contract, constness, name).
/// Tracked so that consumers (`signature`, `infer`) depend on this item's
/// *entry* rather than on the whole positional item list — inserting an
/// unrelated item above re-executes only this cheap lookup, and its
/// unchanged value backdates everything downstream.
#[salsa::tracked(returns(ref))]
pub fn item_data<'db>(db: &'db dyn Db, item: ItemId<'db>) -> Option<item_tree::ItemData> {
    // A MEMBER of a type item's `with`-chain: name-level facts synthesized
    // from the range-free [`item_tree::type_members`] — its signature is
    // its fn literal's annotations (like a generic item's scheme), and the
    // OWNER's binder is its binder (the type's params flow into member
    // signatures and bodies).
    if let Some((member_name, member_dis)) = item.member(db) {
        let owner = member_owner(db, item)?;
        let data = item_tree::type_members(db, owner)
            .iter()
            .find(|m| m.name == member_name && m.disambiguator == member_dis)?;
        // An INHERENT member's binder is the owner's (the type's params
        // flow into member signatures and bodies) PLUS its own REGION and
        // TYPE params, APPENDED. The owner's params keep indices `0..arity`,
        // which is what [`crate::ty::member_self_ty`] relies on when it
        // re-spells the owner's binder at the MEMBER's `ItemLoc`, and what
        // lets a dot-call read the owner's substitution straight off the
        // receiver's argument list. A member-own region therefore lands at
        // `arity + i` and is a universal of the member like any signature
        // region — including to `outlives_check`, which indexes universals
        // by binder position and leaves a hole at every non-region param.
        //
        // A TRAIT-IMPL member carries its OWN binder alone (a requirement
        // may be a generic fn) — its owner is non-generic by the
        // non-generic-trait rules, so there is nothing to prepend.
        let generics = match &data.home {
            item_tree::MemberHome::Inherent => {
                let mut generics = item_data(db, owner)
                    .as_ref()
                    .map(|owner_data| owner_data.generics.clone())
                    .unwrap_or_default();
                generics.extend(data.generics.iter().cloned());
                generics
            }
            item_tree::MemberHome::TraitImpl { .. } => data.generics.clone(),
        };
        return Some(item_tree::ItemData {
            name: data.name.clone(),
            kind: item_tree::ItemKind::Member,
            type_ref: data.type_ref.clone(),
            generics,
            // A member is a value item; only a `type` declaration writes a
            // ceiling.
            only_move: false,
            // A member is DEFINED where it is declared; an `extern` item is the
            // one value in the language that is not.
            is_extern: false,
            export_name: None,
        });
    }
    if let Some(decl) = synthetic_decl(db, item) {
        return Some(item_tree::ItemData {
            name: decl.name.to_owned(),
            kind: item_tree::ItemKind::Type,
            type_ref: None,
            generics: decl.generics.clone(),
            // No compiler-provided declaration caps itself: every one of
            // them can be dropped on the floor.
            only_move: false,
            is_extern: false,
            export_name: None,
        });
    }
    item_tree::item_tree(db, item.file(db))
        .items
        .get(item_index(db, item)?)
        .cloned()
}

/// The member ids of a type item's `with`-chain, in source order — the
/// checkable-units extension of [`file_item_ids`] (members are inference/
/// MIR/eval units of their own, keyed like items). Empty for non-type
/// items.
pub fn member_item_ids<'db>(db: &'db dyn Db, owner: ItemId<'db>) -> Vec<ItemId<'db>> {
    item_tree::type_members(db, owner)
        .iter()
        .map(|m| {
            ItemId::new(
                db,
                owner.file(db),
                owner.name(db).clone(),
                owner.disambiguator(db),
                Some((m.name.clone(), m.disambiguator)),
            )
        })
        .collect()
}

/// The INHERENT members of a type item (`impl Self { ... }`): the ones a
/// dot-call resolves by their own name. A trait impl's members (`impl Ord`
/// in the type's chain) are named `Ord::ord` and are reached through the
/// trait instead ([`concrete_dot_offers`]).
pub(crate) fn inherent_member_ids<'db>(db: &'db dyn Db, owner: ItemId<'db>) -> Vec<ItemId<'db>> {
    member_item_ids(db, owner)
        .into_iter()
        .filter(|id| {
            id.member(db)
                .as_ref()
                .is_some_and(|(name, _)| !name.contains("::"))
        })
        .collect()
}

/// Every unit of `file` that checks like an item: the top-level items plus
/// every type item's inherent members. The diagnostics aggregator (and
/// anything else that wants "all bodies") iterates this; positional
/// consumers (groups, indexes) keep using [`file_item_ids`].
pub fn all_checkable_items<'db>(db: &'db dyn Db, file: SourceFile) -> Vec<ItemId<'db>> {
    let mut items = Vec::new();
    for &item in file_item_ids(db, file) {
        items.push(item);
        items.extend(member_item_ids(db, item));
    }
    items
}

#[salsa::tracked(returns(ref))]
pub fn file_item_ids<'db>(db: &'db dyn Db, file: SourceFile) -> Vec<ItemId<'db>> {
    let tree = item_tree::item_tree(db, file);
    let mut seen: rustc_hash::FxHashMap<&str, u32> = rustc_hash::FxHashMap::default();
    tree.items
        .iter()
        .map(|item| {
            let disambiguator = seen.entry(item.name.as_str()).or_insert(0);
            let id = ItemId::new(db, file, item.name.clone(), *disambiguator, None);
            *disambiguator += 1;
            id
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub range: TextRange,
    pub severity: Severity,
    pub message: String,
    pub fix: Option<syntax::Fix>,
    /// Other locations that explain this diagnostic (e.g. "first defined
    /// here" on a duplicate definition). Each carries its own file, which is
    /// not necessarily the one diagnosed (see [`RelatedInfo::file`]).
    pub related: Vec<RelatedInfo>,
}

/// Severity of a [`Diagnostic`]. `ide` maps this onto its own richer
/// `Severity` (which additionally has `Info`, synthesized only at the ide
/// layer for related-location companions — hir never produces those).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedInfo {
    /// The file `range` lives in — *not* necessarily the diagnosed file
    /// (e.g. "first defined here" will cross files once imports exist).
    /// Consumers must resolve positions through this file's own line index.
    pub file: SourceFile,
    pub range: TextRange,
    pub message: String,
}

/// The findings of the per-item checkers: inference, const, unsafe, outlives,
/// linearity and conversions. [`file_diagnostics`] reports them and MIR lowering traps on
/// them; both destructure this without `..`, so a checker added here fails
/// to compile until both handle it.
#[derive(Clone, Copy)]
pub struct BodyFindings<'db> {
    pub inference: &'db [InferenceDiagnostic],
    pub const_check: &'db [ConstCheckDiagnostic],
    pub unsafe_check: &'db [UnsafeCheckDiagnostic],
    pub outlives: &'db [OutlivesDiagnostic],
    pub linear: &'db [linear_check::LinearDiagnostic],
    pub conversions: &'db [ConversionCheckDiagnostic],
}

pub fn body_findings<'db>(db: &'db dyn Db, item: ItemId<'db>) -> BodyFindings<'db> {
    BodyFindings {
        inference: &infer::infer(db, item).diagnostics,
        const_check: const_check::const_check(db, item),
        unsafe_check: unsafe_check::unsafe_check(db, item),
        outlives: outlives::outlives_check(db, item),
        linear: linear_check::linear_check(db, item),
        conversions: conversion_check::conversion_check(db, item),
    }
}

/// Where an unresolved `name` could come from: each other module of the
/// file's library that declares a `name` of a kind that `fits` where the
/// name is written, and, when exactly one does, the `use` that imports it.
fn import_hints(
    db: &dyn Db,
    file: SourceFile,
    name: &str,
    fits: fn(ItemKind) -> bool,
) -> (Option<syntax::Fix>, Vec<RelatedInfo>) {
    let declarations = library::library_declarations(db, library::library_of(db, file));
    let Some(declarations) = declarations.get(name) else {
        return (None, Vec::new());
    };
    let elsewhere: Vec<&library::Declaration> = (declarations.iter())
        .filter(|declaration| declaration.loc.file != file && fits(declaration.kind))
        .collect();
    let related = (elsewhere.iter())
        .filter_map(|declaration| {
            let item = item_source(db, declaration.loc.to_id(db))?.name()?;
            Some(RelatedInfo {
                file: declaration.loc.file,
                range: item.syntax().text_range(),
                message: format!("`{}` declares `{name}`", declaration.module),
            })
        })
        .collect();
    let fix = match elsewhere.as_slice() {
        [declaration] => Some(syntax::Fix {
            label: format!("Import `{name}` from `{}`", declaration.module),
            edits: vec![use_items_edit([(declaration.module.as_str(), name)])],
            new_files: Vec::new(),
        }),
        _ => None,
    };
    (fix, related)
}

/// The edit adding `use module::name;` for each `(module, name)`, at the
/// top of the file.
fn use_items_edit<'a>(items: impl IntoIterator<Item = (&'a str, &'a str)>) -> syntax::TextEdit {
    syntax::TextEdit {
        range: TextRange::empty(0.into()),
        insert: (items.into_iter())
            .map(|(module, name)| format!("use {module}::{name};\n"))
            .collect(),
    }
}

/// An error at a name, with [`import_hints`] when the file has no such name.
struct NameError {
    message: String,
    fix: Option<syntax::Fix>,
    related: Vec<RelatedInfo>,
}

impl NameError {
    fn new(message: String) -> Self {
        NameError {
            message,
            fix: None,
            related: Vec::new(),
        }
    }

    /// The file has no `name`: `message`, and the modules that declare a
    /// `name` that `fits`.
    fn unknown(
        db: &dyn Db,
        file: SourceFile,
        name: &str,
        message: String,
        fits: fn(ItemKind) -> bool,
    ) -> Self {
        let (fix, related) = import_hints(db, file, name, fits);
        NameError {
            message,
            fix,
            related,
        }
    }

    fn at(self, range: TextRange) -> Diagnostic {
        Diagnostic {
            range,
            severity: Severity::Error,
            message: self.message,
            fix: self.fix,
            related: self.related,
        }
    }
}

fn is_value_or_type(kind: ItemKind) -> bool {
    matches!(kind, ItemKind::Value(_) | ItemKind::Type)
}

fn is_value(kind: ItemKind) -> bool {
    matches!(kind, ItemKind::Value(_))
}

fn is_type_or_trait(kind: ItemKind) -> bool {
    matches!(kind, ItemKind::Type | ItemKind::Trait)
}

fn is_type(kind: ItemKind) -> bool {
    matches!(kind, ItemKind::Type)
}

fn is_trait(kind: ItemKind) -> bool {
    matches!(kind, ItemKind::Trait)
}

/// Where a block-shaped expression's value comes from: a block's tail, else
/// the `;` that drops its last expression statement, else its closing brace;
/// for an `if` without a final `else`, the last branch's closing brace.
/// `None` for an `if` with `else`, other expressions and unclosed blocks.
fn value_range(node: &syntax::SyntaxNode) -> Option<TextRange> {
    let end = |block: ast::BlockExpr| {
        // Only a dropped value's `;` is to blame; a `let`'s is its own.
        let semicolon = (block.statements().last())
            .filter(|stmt| matches!(stmt, ast::Stmt::ExprStmt(_)))
            .and_then(|stmt| stmt.syntax().last_token())
            .filter(|t| t.kind() == syntax::SyntaxKind::SEMICOLON);
        semicolon
            .or_else(|| block.r_brace_token())
            .map(|t| t.text_range())
    };
    if let Some(block) = ast::BlockExpr::cast(node.clone()) {
        // Blocks are transparent, as in `infer::peel_blocks`.
        return match block.tail_expr() {
            Some(tail) => Some(value_range(tail.syntax()).unwrap_or(tail.syntax().text_range())),
            None if block.r_brace_token().is_none() => None,
            None => end(block),
        };
    }
    let mut if_expr = ast::IfExpr::cast(node.clone())?;
    loop {
        match if_expr.else_branch() {
            None => {
                return ast::BlockExpr::cast(if_expr.then_branch()?.syntax().clone())
                    .and_then(|block| block.r_brace_token())
                    .map(|t| t.text_range());
            }
            Some(ast::Expr::IfExpr(else_if)) => if_expr = else_if,
            Some(_) => return None,
        }
    }
}

/// The keyword of a joining construct (`if`, `match`, `loop`): a mismatch
/// every branch shares squiggles it, not the whole construct.
fn join_keyword(node: &syntax::SyntaxNode) -> Option<TextRange> {
    let token = match ast::Expr::cast(node.clone())? {
        ast::Expr::IfExpr(it) => it.if_token(),
        ast::Expr::MatchExpr(it) => it.match_token(),
        ast::Expr::LoopExpr(it) => it.loop_token(),
        _ => None,
    };
    token.map(|t| t.text_range())
}

/// All semantic diagnostics for a file. This is the one place that converts
/// range-free facts back into text ranges (via the source maps).
pub fn file_diagnostics(db: &dyn Db, file: SourceFile) -> Vec<Diagnostic> {
    let mut diagnostics: Vec<Diagnostic> = parse(db, file)
        .errors()
        .iter()
        .map(|err| Diagnostic {
            range: err.range,
            severity: Severity::Error,
            message: err.message.clone(),
            fix: err.fix.clone(),
            related: Vec::new(),
        })
        .collect();
    diagnostics.extend(range_diagnostics(db, file).iter().cloned());
    let item_name = |loc: &ItemLoc| item_source(db, loc.to_id(db)).and_then(|it| it.name());
    let defined_here = |loc: &ItemLoc| {
        item_name(loc).map(|n| RelatedInfo {
            file: loc.file,
            range: n.syntax().text_range(),
            message: format!("`{}` is defined here", loc.name),
        })
    };

    let syntax_root = parse(db, file).syntax_node();
    // The record field an undecided field's deciding name (`other` in
    // `x: other`) was written in.
    let undecided_field = |ptr: &syntax::SyntaxNodePtr| {
        ptr.to_node(&syntax_root)
            .ancestors()
            .find_map(ast::RecordExprField::cast)
    };
    for item in all_checkable_items(db, file) {
        let BodyFindings {
            inference,
            const_check,
            unsafe_check,
            outlives,
            linear,
            conversions,
        } = body_findings(db, item);
        let (body, source_map) = body_with_source_map(db, item);
        let resolutions = resolutions(db, item);
        // The base of a `::` path names a type or a trait (`Shape::Dot`,
        // `Size::size(x)`). Any other name in a body names a value or a
        // type (`Pair(..)` constructs one).
        let path_bases: rustc_hash::FxHashSet<ExprId> = (body.exprs.iter())
            .filter_map(|(_, data)| match data {
                body::ExprData::VariantPath { base, .. } => Some(*base),
                _ => None,
            })
            .collect();
        for (expr, data) in body.exprs.iter() {
            let error = match data {
                // An undecided field naming a type (`x: usize`, `x: T`) is
                // an annotation with no value, which inference reports.
                body::ExprData::NameRef(name)
                    if resolutions.get(expr).is_none()
                        && !inference.iter().any(|diag| {
                            matches!(diag, InferenceDiagnostic::FieldTypeNoValue { expr: e } if *e == expr)
                        }) =>
                {
                    let fits = if path_bases.contains(&expr) {
                        is_type_or_trait
                    } else {
                        is_value_or_type
                    };
                    NameError::unknown(db, file, name, diag::unresolved_name(name), fits)
                }
                // A literal too large for every integer type. MIR lowering
                // traps on it with this message, and this reports it.
                body::ExprData::Literal(body::LiteralData::Int(None)) => {
                    NameError::new(diag::INT_LITERAL_TOO_LARGE.to_owned())
                }
                _ => continue,
            };
            let Some(ptr) = source_map.node_for_expr(expr) else {
                continue;
            };
            diagnostics.push(error.at(ptr.text_range()));
        }

        for diag in inference {
            let Some(ptr) = source_map.node_for_expr(diag.expr()) else {
                continue;
            };
            let range = ptr.text_range();
            // Field diagnostics squiggle the field *name*, not the whole
            // expression (which may span a long receiver or initializer):
            // the name is the thing that's wrong.
            let range = match diag {
                InferenceDiagnostic::NoSuchField { .. } => {
                    ast::FieldExpr::cast(ptr.to_node(&syntax_root))
                        .and_then(|it| it.name_ref())
                        .map(|n| n.syntax().text_range())
                        .unwrap_or(range)
                }
                InferenceDiagnostic::ConversionTargetNotScalar { .. } => {
                    member_and_turbofish_range(&ptr.to_node(&syntax_root)).unwrap_or(range)
                }
                // Reported on the extra field's value expression; the name
                // sits on the enclosing record-field node. (A shorthand
                // field's value *is* its name, so this is a no-op there.)
                InferenceDiagnostic::RecordLitExtraField { .. } => ptr
                    .to_node(&syntax_root)
                    .ancestors()
                    .find_map(ast::RecordExprField::cast)
                    .and_then(|f| f.name_ref())
                    .map(|n| n.syntax().text_range())
                    .unwrap_or(range),
                // The variant name is the wrong part, not the (correct)
                // enum name in front of it.
                InferenceDiagnostic::NoSuchVariant { .. } => {
                    ast::PathExpr::cast(ptr.to_node(&syntax_root))
                        .and_then(|it| it.variant_name_ref())
                        .map(|n| n.syntax().text_range())
                        .unwrap_or(range)
                }
                // The written region is the wrong part, not the mention it
                // sits in — the same range the annotation mirror squiggles
                // for the same mistake.
                InferenceDiagnostic::UnexpectedRegionArg { index, .. } => {
                    ast::PathExpr::cast(ptr.to_node(&syntax_root))
                        .and_then(|path| path.generic_arg_list())
                        .and_then(|list| list.args().nth(*index as usize))
                        .map(|arg| arg.syntax().text_range())
                        .unwrap_or(range)
                }
                // The same narrowing for the elision rule's own refusal.
                // The diagnostic is keyed on the node its list hangs off,
                // so only WHICH list is left to choose.
                InferenceDiagnostic::RegionArgAtMention { index, list, .. } => {
                    let node = ptr.to_node(&syntax_root);
                    let list = match list {
                        TurbofishList::Item => {
                            ast::PathExpr::cast(node).and_then(|path| path.generic_arg_list())
                        }
                        TurbofishList::Member => member_generic_arg_list(node),
                    };
                    list.and_then(|list| list.args().nth(*index as usize))
                        .map(|arg| arg.syntax().text_range())
                        .unwrap_or(range)
                }
                // Reported on the `match` keyword: the construct as a whole
                // is what fails to cover — no single arm is the culprit.
                InferenceDiagnostic::NonExhaustiveMatch { .. } => {
                    ast::MatchExpr::cast(ptr.to_node(&syntax_root))
                        .and_then(|it| it.match_token())
                        .map(|t| t.text_range())
                        .unwrap_or(range)
                }
                // Squiggle where the value comes from (see `value_range`),
                // since the whole expression would hide the diagnostics
                // inside it.
                InferenceDiagnostic::TypeMismatch { .. } => {
                    value_range(&ptr.to_node(&syntax_root)).unwrap_or(range)
                }
                // Every branch agrees, so no one branch is to blame.
                InferenceDiagnostic::AllBranchesMismatch { .. } => {
                    join_keyword(&ptr.to_node(&syntax_root)).unwrap_or(range)
                }
                // The `:` that should be `=`, or the whole value-less field.
                InferenceDiagnostic::FieldColonValue { .. } => undecided_field(&ptr)
                    .and_then(|field| field.colon_token())
                    .map(|colon| colon.text_range())
                    .unwrap_or(range),
                InferenceDiagnostic::FieldTypeNoValue { .. } => undecided_field(&ptr)
                    .map(|field| field.syntax().text_range())
                    .unwrap_or(range),
                _ => range,
            };
            // Pattern diagnostics squiggle the pattern; `diag.expr()` (the
            // enclosing match, where MIR traps) is only the fallback.
            let range = match diag.pat().and_then(|pat| source_map.node_for_pat(pat)) {
                Some(pat_ptr) => pat_ptr.text_range(),
                None => range,
            };
            // Messages render in `InferenceDiagnostic::message` (shared with
            // MIR's traps); only ranges and related locations attach here.
            let mut enum_note = None;
            let mut related = match diag {
                // The definition, then each disagreeing caller.
                InferenceDiagnostic::NeedsAnnotation {
                    item, disagreement, ..
                } => {
                    let defined = item_name(item).map(|n| RelatedInfo {
                        file: item.file,
                        range: n.syntax().text_range(),
                        message: "defined here".to_owned(),
                    });
                    let others = disagreement
                        .iter()
                        .flat_map(|d| d.named())
                        .filter(|other| *other != item)
                        .filter_map(defined_here);
                    defined.into_iter().chain(others).collect()
                }
                // Each body that decided the member's type, else the member.
                InferenceDiagnostic::OutvotedUse { item, outvoted, .. } => {
                    match &outvoted.deciders[..] {
                        [] => defined_here(item).into_iter().collect(),
                        deciders => deciders.iter().filter_map(defined_here).collect(),
                    }
                }
                InferenceDiagnostic::CannotInferGenericParam { item, .. } => item_name(item)
                    .map(|n| {
                        vec![RelatedInfo {
                            file: item.file,
                            range: n.syntax().text_range(),
                            message: "defined here".to_owned(),
                        }]
                    })
                    .unwrap_or_default(),
                // The binder (arity, param kinds) is one click away.
                InferenceDiagnostic::GenericArgCount { item, .. }
                | InferenceDiagnostic::MissingConstArgs { item, .. } => item_name(item)
                    .map(|n| {
                        vec![RelatedInfo {
                            file: item.file,
                            range: n.syntax().text_range(),
                            message: "declared here".to_owned(),
                        }]
                    })
                    .unwrap_or_default(),
                InferenceDiagnostic::TypeMismatch {
                    reasons,
                    expected,
                    actual,
                    ..
                }
                | InferenceDiagnostic::AllBranchesMismatch {
                    reasons,
                    expected,
                    actual,
                    ..
                } => {
                    let mut operand = None;
                    // Resolve an expression to its AST node for hints that
                    // point at a sub-element (a return type, an operator
                    // token) rather than the whole expression.
                    let ast_for_expr = |expr: body::ExprId| {
                        Some(source_map.node_for_expr(expr)?.to_node(&syntax_root))
                    };
                    let render_reason = |r: &Cause| -> Vec<RelatedInfo> {
                        match r {
                            Cause::Binding(binding) => source_map
                                .annotation_for_binding(*binding, &syntax_root)
                                .map(|ptr| RelatedInfo {
                                    file,
                                    range: ptr.text_range(),
                                    message: format!(
                                        "expected `{}` because of this annotation",
                                        expected.display()
                                    ),
                                })
                                .or_else(|| {
                                    // No annotation to point at: the type
                                    // was inferred, so blame the binding's
                                    // name — that's where the decision
                                    // became attached.
                                    source_map
                                        .node_for_binding(*binding)
                                        .map(|ptr| RelatedInfo {
                                            file,
                                            range: ptr.text_range(),
                                            message: format!(
                                                "`{}` was inferred to have type `{}` \
                                             from its initializer",
                                                body.bindings[*binding].name(),
                                                expected.display()
                                            ),
                                        })
                                })
                                .into_iter()
                                .collect(),
                            Cause::LetAnnotation(pat) => source_map
                                .node_for_pat(*pat)
                                .and_then(|ptr| ptr.to_node(&syntax_root).parent())
                                .and_then(ast::LetStmt::cast)
                                .and_then(|let_stmt| let_stmt.ty())
                                .map(|ty| RelatedInfo {
                                    file,
                                    range: ty.syntax().text_range(),
                                    message: format!(
                                        "expected `{}` because of this annotation",
                                        expected.display()
                                    ),
                                })
                                .into_iter()
                                .collect(),
                            Cause::ItemAnnotation => item_source(db, item)
                                .and_then(|it| it.ty())
                                .map(|ty| RelatedInfo {
                                    file,
                                    range: ty.syntax().text_range(),
                                    message: format!(
                                        "expected `{}` because of this annotation",
                                        expected.display()
                                    ),
                                })
                                .into_iter()
                                .collect(),
                            Cause::ReturnAnnotation(fn_expr) => ast_for_expr(*fn_expr)
                                .and_then(ast::FnLiteral::cast)
                                .and_then(|f| f.ret_type())
                                .map(|ret| RelatedInfo {
                                    file,
                                    range: ret.syntax().text_range(),
                                    message: format!(
                                        "expected `{}` because of this return type",
                                        expected.display()
                                    ),
                                })
                                .into_iter()
                                .collect(),
                            Cause::Operator(op_expr) => ast_for_expr(*op_expr)
                                .and_then(|node| {
                                    ast::BinExpr::cast(node.clone())
                                        .and_then(|bin| bin.op_token())
                                        .or_else(|| {
                                            ast::NegExpr::cast(node)
                                                .and_then(|neg| neg.minus_token())
                                        })
                                })
                                .map(|op| RelatedInfo {
                                    file,
                                    range: op.text_range(),
                                    message: format!(
                                        "`{}` requires `{}` operands",
                                        op.text(),
                                        expected.display()
                                    ),
                                })
                                .into_iter()
                                .collect(),
                            Cause::Condition(if_expr) => ast_for_expr(*if_expr)
                                .and_then(ast::IfExpr::cast)
                                .and_then(|it| it.if_token())
                                .map(|token| RelatedInfo {
                                    file,
                                    range: token.text_range(),
                                    message: "this `if` requires a `bool` condition".to_owned(),
                                })
                                .into_iter()
                                .collect(),
                            Cause::MissingElse(if_expr) => ast_for_expr(*if_expr)
                                .and_then(ast::IfExpr::cast)
                                .and_then(|it| it.if_token())
                                .map(|token| RelatedInfo {
                                    file,
                                    range: token.text_range(),
                                    message: "this `if` has no `else`, so its value is `()`"
                                        .to_owned(),
                                })
                                .into_iter()
                                .collect(),
                            Cause::Operand(operand_expr) => source_map
                                .node_for_expr(*operand_expr)
                                .map(|ptr| {
                                    operand.get_or_insert(ptr.text_range());
                                    RelatedInfo {
                                        file,
                                        range: ptr.text_range(),
                                        message: format!(
                                            "this operand has type `{}`",
                                            expected.display()
                                        ),
                                    }
                                })
                                .into_iter()
                                .collect(),
                            Cause::Branch(branch_expr) => source_map
                                .node_for_expr(*branch_expr)
                                .map(|ptr| RelatedInfo {
                                    file,
                                    range: ptr.text_range(),
                                    message: format!(
                                        "this branch has type `{}`",
                                        expected.display()
                                    ),
                                })
                                .into_iter()
                                .collect(),
                            Cause::Constructor(call) => {
                                // Blame the *declaration*: the mismatching
                                // field's declared type when the diagnosed
                                // expression sits in a record-literal field,
                                // the declaration's name otherwise.
                                let callee = match &body.exprs[*call] {
                                    body::ExprData::Call { callee, .. } => *callee,
                                    _ => *call,
                                };
                                let Some(Resolution::TypeItem(loc)) = resolutions.get(callee)
                                else {
                                    return Vec::new();
                                };
                                let Some(ast::Item::TypeItem(decl)) =
                                    item_source(db, loc.to_id(db))
                                else {
                                    return Vec::new();
                                };
                                let field_decl = ptr
                                    .to_node(&syntax_root)
                                    .ancestors()
                                    .find_map(ast::RecordExprField::cast)
                                    .and_then(|f| f.name_ref())
                                    .map(|n| n.text())
                                    .and_then(|name| match decl.body()? {
                                        ast::Expr::RecordExpr(record) => {
                                            record.fields().find(|f| {
                                                f.name_ref().is_some_and(|n| n.text() == name)
                                            })
                                        }
                                        _ => None,
                                    });
                                match field_decl {
                                    Some(field) => vec![RelatedInfo {
                                        file: loc.file,
                                        range: field.syntax().text_range(),
                                        message: format!(
                                            "expected `{}` because of this field declaration",
                                            expected.display()
                                        ),
                                    }],
                                    None => decl
                                        .name()
                                        .map(|n| RelatedInfo {
                                            file: loc.file,
                                            range: n.syntax().text_range(),
                                            message: format!(
                                                "expected `{}` because of `{}`'s declaration",
                                                expected.display(),
                                                loc.display_name()
                                            ),
                                        })
                                        .into_iter()
                                        .collect(),
                                }
                            }
                            Cause::CallSite { call, arg } => {
                                // Self-evident when the mismatch sits inside
                                // the call itself; skip the hints then. (The
                                // generic containment filter below no longer
                                // catches this once the hints point at the
                                // callee and argument instead of the whole
                                // call.)
                                let Some(call_ptr) = source_map.node_for_expr(*call) else {
                                    return Vec::new();
                                };
                                if call_ptr.text_range().contains_range(range) {
                                    return Vec::new();
                                }
                                // Point at the function name and the argument
                                // the requirement travels through, not the
                                // whole call expression.
                                let callee = match &body.exprs[*call] {
                                    body::ExprData::Call { callee, .. } => *callee,
                                    _ => *call,
                                };
                                let callee_hint =
                                    source_map.node_for_expr(callee).map(|ptr| RelatedInfo {
                                        file,
                                        range: ptr.text_range(),
                                        message: format!(
                                            "this call requires `{}`",
                                            expected.display()
                                        ),
                                    });
                                let arg_hint =
                                    source_map.node_for_expr(*arg).map(|ptr| RelatedInfo {
                                        file,
                                        range: ptr.text_range(),
                                        message: format!(
                                            "this argument needs to be `{}`",
                                            expected.display()
                                        ),
                                    });
                                callee_hint.into_iter().chain(arg_hint).collect()
                            }
                            Cause::GenericArg {
                                mention,
                                index,
                                param,
                            } => {
                                // Point at the turbofish argument that
                                // instantiated the param. The param is READ
                                // off the cause, never re-derived: `index`
                                // is a position in the WRITTEN list, and
                                // recovering a binder position from it would
                                // mean knowing which kinds the producer
                                // elided — a fn item elides its regions, a
                                // type mention elides nothing.
                                let Some(node) = ast_for_expr(*mention) else {
                                    return Vec::new();
                                };
                                let Some(arg) = ast::PathExpr::cast(node)
                                    .and_then(|path| path.generic_arg_list())
                                    .and_then(|list| list.args().nth(*index as usize))
                                else {
                                    return Vec::new();
                                };
                                let param_name = match &body.exprs[*mention] {
                                    body::ExprData::GenericApp { base, .. } => {
                                        match resolutions.get(*base) {
                                            Some(Resolution::Item(loc))
                                            | Some(Resolution::TypeItem(loc)) => {
                                                item_data(db, loc.to_id(db)).as_ref().and_then(
                                                    |data| {
                                                        data.generics
                                                            .get(*param as usize)
                                                            .map(|p| p.name.clone())
                                                    },
                                                )
                                            }
                                            _ => None,
                                        }
                                    }
                                    _ => None,
                                };
                                let Some(param_name) = param_name else {
                                    return Vec::new();
                                };
                                let range = arg.syntax().text_range();
                                vec![RelatedInfo {
                                    file,
                                    range,
                                    message: format!(
                                        "because `{param_name}` was instantiated to `{}` \
                                         by this argument",
                                        expected.display()
                                    ),
                                }]
                            }
                            // The callee whose fn bound the argument must
                            // satisfy, with the bound spelled as written.
                            Cause::FnBound { callee, param } => {
                                let Some(callee_node) = ast_for_expr(*callee) else {
                                    return Vec::new();
                                };
                                // A dot-call's callee spans its receiver:
                                // point at the member's name.
                                let range = ast::FieldExpr::cast(callee_node.clone())
                                    .and_then(|field| field.name_ref())
                                    .map(|name| name.syntax().text_range())
                                    .unwrap_or_else(|| callee_node.text_range());
                                let bound = fn_bound_display(expected);
                                let named = infer::infer(db, item)
                                    .fn_bound_item_of_expr
                                    .get(*callee)
                                    .and_then(|loc| {
                                        let data = item_data(db, loc.to_id(db)).as_ref()?;
                                        let name = &data.generics.get(*param as usize)?.name;
                                        Some(format!(
                                            "required by the bound `{name}: {bound}` on `{}`",
                                            loc.display_name()
                                        ))
                                    });
                                vec![RelatedInfo {
                                    file,
                                    range,
                                    message: named.unwrap_or_else(|| {
                                        format!("required by this call's bound `{bound}`")
                                    }),
                                }]
                            }
                            // The MEMBER's own list. Deliberately NOT folded
                            // into the arm above: that one reads the OWNER's
                            // list off the same node, so a shared arm would
                            // point at `Option::<usize>`'s argument when
                            // the member's was written.
                            Cause::MemberGenericArg { mention, index } => {
                                let Some(node) = ast_for_expr(*mention) else {
                                    return Vec::new();
                                };
                                let Some(arg) = member_generic_arg_list(node)
                                    .and_then(|list| list.args().nth(*index as usize))
                                else {
                                    return Vec::new();
                                };
                                vec![RelatedInfo {
                                    file,
                                    range: arg.syntax().text_range(),
                                    message: format!(
                                        "because this member argument instantiated the \
                                         parameter to `{}`",
                                        expected.display()
                                    ),
                                }]
                            }
                        }
                    };
                    let related = reasons.iter().flat_map(render_reason).collect();
                    // `==` between an enum and something else: say how to
                    // look inside the enum, on whichever operand is one.
                    if let Some(lhs) = operand {
                        enum_note = match enum_comparison_note(db, expected, actual) {
                            Some(note) => Some((lhs, note)),
                            None => enum_comparison_note(db, actual, expected).map(|n| (range, n)),
                        }
                        .map(|(range, message)| RelatedInfo {
                            file,
                            range,
                            message,
                        });
                    }
                    related
                }
                InferenceDiagnostic::IfBranchMismatch {
                    then_expr, then_ty, ..
                } => source_map
                    .node_for_expr(*then_expr)
                    .map(|ptr| {
                        vec![RelatedInfo {
                            file,
                            range: ptr.text_range(),
                            message: format!("this branch has type `{}`", then_ty.display()),
                        }]
                    })
                    .unwrap_or_default(),
                InferenceDiagnostic::ArgCountMismatch { expr, .. } => {
                    // Show where the function is defined, so its parameter
                    // list is one click away.
                    let callee_loc = match &body.exprs[*expr] {
                        body::ExprData::Call { callee, .. } => match resolutions.get(*callee) {
                            Some(Resolution::Item(loc)) => Some(loc),
                            _ => None,
                        },
                        _ => None,
                    };
                    callee_loc
                        .and_then(|loc| {
                            let name = item_name(loc)?;
                            Some(vec![RelatedInfo {
                                file: loc.file,
                                range: name.syntax().text_range(),
                                message: format!("`{}` is defined here", loc.display_name()),
                            }])
                        })
                        .unwrap_or_default()
                }
                InferenceDiagnostic::AssignToImmutable { binding, name, .. }
                | InferenceDiagnostic::BorrowMutImmutable { binding, name, .. } => {
                    // Where `mut` is missing — also the anchor for the
                    // insert-`mut` quick fix (assignments and `.&mut`
                    // judge the same transitive root).
                    source_map
                        .node_for_binding(*binding)
                        .map(|ptr| {
                            vec![RelatedInfo {
                                file,
                                range: ptr.text_range(),
                                message: format!("`{name}` is declared without `mut` here"),
                            }]
                        })
                        .unwrap_or_default()
                }
                InferenceDiagnostic::AssignToItem { item: target, .. }
                | InferenceDiagnostic::BorrowMutItem { item: target, .. } => item_name(target)
                    .map(|name| {
                        vec![RelatedInfo {
                            file: target.file,
                            range: name.syntax().text_range(),
                            message: format!("`{}` is defined here", target.display_name()),
                        }]
                    })
                    .unwrap_or_default(),
                // Same shape as `ArgCountMismatch`: the constructor's
                // declaration is one click away.
                InferenceDiagnostic::TypeCtorArgCount { item: target, .. } => item_name(target)
                    .map(|name| {
                        vec![RelatedInfo {
                            file: target.file,
                            range: name.syntax().text_range(),
                            message: format!("`{}` is defined here", target.display_name()),
                        }]
                    })
                    .unwrap_or_default(),
                // The declaration explains what variants (or fields) do
                // exist — one click away.
                InferenceDiagnostic::NoSuchVariant { item: target, .. }
                | InferenceDiagnostic::NoVariantsOnStruct { item: target, .. }
                | InferenceDiagnostic::QualifiedPathIsField { item: target, .. }
                | InferenceDiagnostic::EnumCtorIsVariant { item: target, .. }
                | InferenceDiagnostic::PatNoSuchVariant { item: target, .. }
                | InferenceDiagnostic::PatWrongEnum { item: target, .. }
                | InferenceDiagnostic::BindShadowsVariant { item: target, .. } => item_name(target)
                    .map(|name| {
                        vec![RelatedInfo {
                            file: target.file,
                            range: name.syntax().text_range(),
                            message: format!("`{}` is defined here", target.display_name()),
                        }]
                    })
                    .unwrap_or_default(),
                // The message names the nominal type only; where its shape
                // is declared is the hint (an enum has variants, not
                // fields — say so instead of promising fields).
                // G13's opt-out, made discoverable: a module-level static
                // of the wanted name exists — say how to call it.
                InferenceDiagnostic::NoSuchMember { name, .. } => {
                    match file_scope(db, file).resolve(name) {
                        Some(Resolution::Item(loc)) => item_name(&loc)
                            .map(|n| {
                                vec![RelatedInfo {
                                    file: loc.file,
                                    range: n.syntax().text_range(),
                                    message: format!(
                                        "a module-level `{name}` is defined here — statics are \
                                         never dot-callable; call `{name}(...)` instead"
                                    ),
                                }]
                            })
                            .unwrap_or_default(),
                        _ => Vec::new(),
                    }
                }
                // Every colliding candidate, one click away: the whole
                // point of the G13 error is that the competitors may be
                // nowhere near the call (a trait impl lives in the TRAIT's
                // chain just as legally as in the type's).
                InferenceDiagnostic::MemberCallAmbiguity {
                    name, candidates, ..
                } => candidates
                    .iter()
                    .filter_map(|candidate| {
                        let (def, message) = candidate.related(name)?;
                        // A member candidate points at its own definition;
                        // a bound-directed one at the requirement.
                        if def.member.is_none() {
                            return requirement_related(db, def, name).into_iter().next();
                        }
                        let range = item_tree::member_source(db, def.to_id(db))?
                            .name()?
                            .syntax()
                            .text_range();
                        Some(RelatedInfo {
                            file: def.file,
                            range,
                            message,
                        })
                    })
                    .collect(),
                // The member's definition (its first parameter) is what
                // makes it not dot-callable — one click away. The two
                // receiver-shape refusals point at the same place for the
                // same reason: the `Self` parameter is what disagrees.
                InferenceDiagnostic::NotDotCallable { member, .. }
                | InferenceDiagnostic::MemberWantsBorrowReceiver { member, .. }
                | InferenceDiagnostic::MemberWantsExclusiveReceiver { member, .. } => {
                    item_tree::member_source(db, member.to_id(db))
                        .and_then(|m| m.name())
                        .map(|n| {
                            vec![RelatedInfo {
                                file: member.file,
                                range: n.syntax().text_range(),
                                message: format!("`{}` is defined here", member.display_name()),
                            }]
                        })
                        .unwrap_or_default()
                }
                InferenceDiagnostic::NoSuchField {
                    receiver_ty: Ty::Named(named),
                    ..
                } => item_source(db, named.decl.to_id(db))
                    .and_then(|it| it.body())
                    .map(|decl_body| {
                        let message = if ty::enum_variants(db, named.decl.to_id(db)).is_some() {
                            format!(
                                "`{}` is an `enum`, declared here — it has variants, not fields",
                                named.decl.display_name()
                            )
                        } else {
                            format!(
                                "the fields of `{}` are declared here",
                                named.decl.display_name()
                            )
                        };
                        vec![RelatedInfo {
                            file: named.decl.file,
                            range: decl_body.syntax().text_range(),
                            message,
                        }]
                    })
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            // A hint enclosing the squiggle adds nothing — the user is
            // already looking at it (e.g. "this call requires `str`" on the
            // very call whose argument carries the mismatch).
            related.retain(|r| !(r.file == file && r.range.contains_range(range)));
            // Added after the filter above, since the enum operand may be
            // the squiggled one.
            related.extend(enum_note);
            // A pattern's type name (`Name(..)`, `Name::Variant`) that the
            // file does not have: where it could be imported from. Inference
            // reads only `type_scope`, so a value item of that name is not
            // seen there; ask `file_scope` here.
            let (hint_fix, hint_related) = match diag {
                InferenceDiagnostic::PatUnknownType { name, .. }
                | InferenceDiagnostic::PatPathError { name, .. }
                    if file_scope(db, file).resolve(name).is_none()
                        && ty::builtin_type_by_name(name).is_none() =>
                {
                    import_hints(db, file, name, is_type)
                }
                _ => (None, Vec::new()),
            };
            related.extend(hint_related);
            let fix = match diag {
                // Write the definition's inferred signature in. Fixes here
                // edit the diagnosed file only, so a definition elsewhere
                // gets none.
                InferenceDiagnostic::NeedsAnnotation { item: target, .. }
                    if target.file == file =>
                {
                    insert_inferred_signature(db, target.to_id(db), None)
                }
                // Insert `mut ` where the grammar has a slot for it before
                // this binding — a `let`, a parameter, or a record-pattern
                // field (before the FIELD name, which for a rename is not
                // the name the related note points at). A match-arm bind, a
                // variant payload and a newtype's inner bind have no such
                // slot, so no fix is offered there. A hole has one
                // (`let mut _` parses) but never reaches here: a hole is
                // not an assignment target, and `mut` on one is its own
                // diagnostic.
                InferenceDiagnostic::AssignToImmutable { binding, .. }
                | InferenceDiagnostic::BorrowMutImmutable { binding, .. } => source_map
                    .node_for_binding(*binding)
                    .and_then(|ptr| ast::Name::cast(ptr.to_node(&syntax_root)))
                    .and_then(|decl| decl.insert_mut_fix()),
                // "Add missing match arms" — one generated arm per missing
                // pattern. An empty arm list and a partially-covered one
                // both fall out of the same path with no special-casing (see
                // `match_arms_fix`'s doc comment).
                InferenceDiagnostic::NonExhaustiveMatch { expr, missing, .. } => {
                    match_arms_fix(db, item, &syntax_root, source_map, *expr, missing)
                }
                // Write the borrow the message asks for: `.&` (or `.&mut`)
                // right before the dot-call's own `.`, so `c.get()` becomes
                // `c.&.get()` — a postfix chain whatever the receiver is.
                InferenceDiagnostic::MemberWantsBorrowReceiver { name, mutable, .. } => {
                    ast::CallExpr::cast(ptr.to_node(&syntax_root))
                        .and_then(|call| match call.callee()? {
                            ast::Expr::FieldExpr(field) => field.dot_token(),
                            _ => None,
                        })
                        .map(|dot| {
                            insert_before_dot(&dot, if *mutable { ".&mut" } else { ".&" }, name)
                        })
                }
                InferenceDiagnostic::FieldColonValue { .. } => (undecided_field(&ptr))
                    .and_then(|field| field.colon_token())
                    .map(|colon| syntax::Fix {
                        label: syntax::RETIRED_FIELD_COLON_FIX.to_owned(),
                        edits: vec![syntax::TextEdit {
                            range: colon.text_range(),
                            insert: " =".to_owned(),
                        }],
                        new_files: Vec::new(),
                    }),
                // `P::m` through the one trait that provides it, keeping
                // `P` as the implementer: `D::<Self = P>::m`. With several
                // providers the choice is the user's.
                InferenceDiagnostic::QualifiedTraitMemberOnType {
                    expr,
                    member,
                    traits,
                    ..
                } => match traits.as_slice() {
                    [trait_] => trait_.written.as_ref().and_then(|trait_name| {
                        source_map
                            .node_for_expr(*expr)
                            .and_then(|ptr| ast::PathExpr::cast(ptr.to_node(&syntax_root)))
                            .filter(|path| path.generic_arg_list().is_none())
                            .and_then(|path| path.name_ref())
                            .filter(|owner| owner.text() != "Self")
                            .map(|owner| {
                                // The implementer as the user wrote it.
                                let qualified = format!("{trait_name}::<Self = {}>", owner.text());
                                syntax::Fix {
                                    label: format!("Write `{qualified}::{member}`"),
                                    edits: vec![syntax::TextEdit {
                                        range: owner.syntax().text_range(),
                                        insert: qualified,
                                    }],
                                    new_files: Vec::new(),
                                }
                            })
                    }),
                    _ => None,
                },
                // `::` in front of the name turns the binding into the
                // variant it shadows; the short spelling, since the
                // scrutinee's type already names the enum.
                InferenceDiagnostic::BindShadowsVariant {
                    pat,
                    name,
                    payload_must_consume,
                    ..
                } => source_map
                    .node_for_pat(*pat)
                    .and_then(|ptr| ast::BindPat::cast(ptr.to_node(&syntax_root)))
                    .filter(|bind| bind.mut_token().is_none())
                    .map(|bind| {
                        let range = bind.syntax().text_range();
                        let (payload, _) =
                            suggest::variant_payload_pattern(name, payload_must_consume);
                        let mut edits = vec![syntax::TextEdit {
                            range: TextRange::empty(range.start()),
                            insert: "::".to_owned(),
                        }];
                        if !payload.is_empty() {
                            edits.push(syntax::TextEdit {
                                range: TextRange::empty(range.end()),
                                insert: payload.clone(),
                            });
                        }
                        syntax::Fix {
                            label: format!("Match the variant `::{name}{payload}`"),
                            edits,
                            new_files: Vec::new(),
                        }
                    }),
                // Binds the fields that must be consumed by name (`..` may
                // not skip them) and ends with `..` for the rest.
                InferenceDiagnostic::PatMissingFields {
                    pat,
                    fields,
                    must_consume,
                    ..
                } => source_map
                    .node_for_pat(*pat)
                    .and_then(|ptr| ast::RecordPat::cast(ptr.to_node(&syntax_root)))
                    .and_then(|record| {
                        let (bind, rest) = suggest::missing_fields_plan(fields, must_consume);
                        let mut added = bind.clone();
                        if rest {
                            added.push("..");
                        }
                        let edit = match record.fields().last() {
                            // Behind the last field's trailing comma if it
                            // has one, else behind the field with a comma
                            // of our own.
                            Some(last) => match std::iter::successors(
                                last.syntax().next_sibling_or_token(),
                                |it| it.next_sibling_or_token(),
                            )
                            .find(|it| !it.kind().is_trivia())
                            .filter(|it| it.kind() == syntax::SyntaxKind::COMMA)
                            {
                                Some(comma) => syntax::TextEdit {
                                    range: TextRange::empty(comma.text_range().end()),
                                    insert: format!(" {}", added.join(", ")),
                                },
                                None => syntax::TextEdit {
                                    range: TextRange::empty(last.syntax().text_range().end()),
                                    insert: format!(", {}", added.join(", ")),
                                },
                            },
                            None => syntax::TextEdit {
                                range: TextRange::empty(record.l_brace_token()?.text_range().end()),
                                insert: format!(" {} ", added.join(", ")),
                            },
                        };
                        let bound = (bind.iter())
                            .map(|name| format!("`{name}`"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let label = match (bound.is_empty(), rest) {
                            (true, _) => "Add `..`".to_owned(),
                            (false, false) => format!("Bind {bound}"),
                            (false, true) => format!("Bind {bound} and add `..`"),
                        };
                        Some(syntax::Fix {
                            label,
                            edits: vec![edit],
                            new_files: Vec::new(),
                        })
                    }),
                // Moves the member's turbofish onto the owner:
                // `Pair::first::<usize>` becomes `Pair::<usize>::first`.
                InferenceDiagnostic::NotGeneric {
                    expr,
                    owner_list_hint: Some(owner),
                    ..
                }
                | InferenceDiagnostic::VariantOwnGenericArgs {
                    expr,
                    owner,
                    suggest_owner_list: true,
                    ..
                } => source_map
                    .node_for_expr(*expr)
                    .and_then(|ptr| ast::PathExpr::cast(ptr.to_node(&syntax_root)))
                    .and_then(|path| owner_args_fix(&path, owner)),
                // A record where a named type over a record is wanted: wrap
                // it in the type's constructor.
                InferenceDiagnostic::TypeMismatch {
                    expr,
                    construct: Some(named),
                    ..
                } => {
                    let name = named.written.clone();
                    name.zip(source_map.node_for_expr(*expr))
                        .map(|(name, ptr)| {
                            let range = ptr.text_range();
                            syntax::Fix {
                                label: format!("Construct a `{name}`"),
                                edits: vec![
                                    syntax::TextEdit {
                                        range: TextRange::empty(range.start()),
                                        insert: format!("{name}("),
                                    },
                                    syntax::TextEdit {
                                        range: TextRange::empty(range.end()),
                                        insert: ")".to_owned(),
                                    },
                                ],
                                new_files: Vec::new(),
                            }
                        })
                }
                InferenceDiagnostic::TypeMismatch {
                    expected,
                    actual: Ty::Borrow { referent, .. },
                    ..
                } if referent.as_ref() == expected => {
                    let found = ptr.to_node(&syntax_root);
                    match ast::Expr::cast(found.clone()) {
                        Some(found) => read_through_fix(found),
                        None => shorthand_read_through_fix(found),
                    }
                }
                InferenceDiagnostic::DotThroughBorrow { name, .. } => {
                    ast::FieldExpr::cast(ptr.to_node(&syntax_root))
                        .and_then(|field| field.dot_token())
                        .map(|dot| insert_before_dot(&dot, ".*", name))
                }
                _ => hint_fix,
            };
            diagnostics.push(Diagnostic {
                range,
                severity: diag.severity(),
                message: diag.message(),
                fix,
                related,
            });
        }

        // The outlives module — the borrow checker's first shipped stage.
        // Aggregated exactly like every other analysis: findings travel
        // with the query value, only ranges attach here.
        for diag in outlives {
            let Some(ptr) = source_map.node_for_expr(diag.expr()) else {
                continue;
            };
            let OutlivesDiagnostic::UndeclaredOutlives {
                longer, shorter, ..
            } = diag;
            diagnostics.push(Diagnostic {
                range: ptr.text_range(),
                severity: Severity::Error,
                message: diag.message(),
                fix: outlives_bound_fix(&ptr.to_node(&syntax_root), longer, shorter),
                related: Vec::new(),
            });
        }

        // Unsafe-check findings: the two operation families that need an
        // `unsafe { ... }` block — a raw-pointer deref, and a CALL whose
        // callee is an unsafe builtin, an `extern` item, or any value of
        // `unsafe fn` type. Messages render in
        // `UnsafeCheckDiagnostic::message` (shared with MIR's traps).
        let unsafe_ranges: Vec<TextRange> = (unsafe_check.iter())
            .filter_map(|diag| Some(source_map.node_for_expr(diag.expr())?.text_range()))
            .collect();
        for diag in unsafe_check {
            let Some(ptr) = source_map.node_for_expr(diag.expr()) else {
                continue;
            };
            diagnostics.push(Diagnostic {
                range: ptr.text_range(),
                severity: Severity::Error,
                message: diag.message(),
                fix: unsafe_block_fix(ptr.to_node(&syntax_root), &unsafe_ranges),
                related: Vec::new(),
            });
        }

        // A refused `into`: the member and its turbofish, with the fix to
        // `try_into().unwrap()`.
        for diag in conversions {
            let Some(ptr) = source_map.node_for_expr(diag.expr()) else {
                continue;
            };
            let callee = ptr.to_node(&syntax_root);
            diagnostics.push(Diagnostic {
                range: member_and_turbofish_range(&callee).unwrap_or(ptr.text_range()),
                severity: Severity::Error,
                message: diag.message(),
                fix: ast::FieldExpr::cast(callee).and_then(try_into_unwrap_fix),
                related: Vec::new(),
            });
        }

        for diag in const_check {
            let Some(ptr) = source_map.node_for_expr(diag.expr()) else {
                continue;
            };
            // Messages render in `ConstCheckDiagnostic::message` (via
            // `diag`, shared with MIR's traps); only ranges and related
            // locations attach here.
            let mut related = match diag {
                ConstCheckDiagnostic::NonConstFnCall { item: target, .. } => item_name(target)
                    .map(|name| {
                        vec![RelatedInfo {
                            file: target.file,
                            range: name.syntax().text_range(),
                            message: format!("`{}` is defined here", target.display_name()),
                        }]
                    })
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            // Every const-check finding fires *at* a call inside a const
            // context; a second hint explains *why* that location is one —
            // the enclosing `const { ... }` block's keyword, the enclosing
            // `const fn`'s marker, or (neither found climbing from the
            // callee) the item's own initializer.
            related.extend(const_context_reason(
                db,
                item,
                file,
                ptr.to_node(&syntax_root),
            ));
            // `NonConstFnCall` names exactly the fix: the callee item's
            // initializer is (by construction of the diagnostic — see
            // `root_fn_is_const`) a plain `fn` literal; inserting `const `
            // right before it is always well-typed. Offered only when the
            // declaration is edited in the same file as the fix's range
            // (`Fix`/`TextEdit` carry no file of their own).
            let fix = match diag {
                ConstCheckDiagnostic::NonConstFnCall { item: target, .. }
                    if target.file == file =>
                {
                    item_source(db, target.to_id(db))
                        .and_then(|it| it.body())
                        .and_then(|body| match body {
                            ast::Expr::FnLiteral(fn_lit) if !fn_lit.is_const() => Some(fn_lit),
                            _ => None,
                        })
                        .map(|fn_lit| syntax::Fix {
                            label: format!("Mark `{}` as `const fn`", target.display_name()),
                            edits: vec![syntax::TextEdit {
                                range: TextRange::empty(fn_lit.syntax().text_range().start()),
                                insert: "const ".to_owned(),
                            }],
                            new_files: Vec::new(),
                        })
                }
                _ => None,
            };
            diagnostics.push(Diagnostic {
                range: ptr.text_range(),
                severity: Severity::Error,
                message: diag.message(),
                fix,
                related,
            });
        }

        // Must-consume findings that need no path: a value whose type has
        // no `forget` capability copied, dropped, or skipped by what one
        // expression or pattern does. The path-sensitive half — leaks and
        // uses after a move — is `mir::moves`, reported by `ide`.
        for diag in linear {
            let node = match (diag.expr(), diag.pat()) {
                (Some(expr), _) => source_map
                    .node_for_expr(expr)
                    .map(|ptr| ptr.to_node(&syntax_root)),
                (None, Some(pat)) => source_map
                    .node_for_pat(pat)
                    .map(|ptr| ptr.to_node(&syntax_root)),
                _ => None,
            };
            let Some(node) = node else {
                continue;
            };
            let fix =
                (diag.forget_param(db, item)).and_then(|param| forget_bound_fix(&node, &param));
            diagnostics.push(Diagnostic {
                range: node.text_range(),
                severity: Severity::Error,
                message: diag.render(db, item),
                fix,
                related: Vec::new(),
            });
        }
    }

    // Tripwire (rustc's "delayed bug" pattern): the invariant is that every
    // `{error}` in the file is downstream of at least one diagnostic above —
    // that's what makes "no diagnostics" mean "lowerable". If types are
    // broken but the file looks clean, a diagnostic is missing somewhere;
    // say so loudly instead of leaving hover-only weirdness. Warnings
    // (unreachable arms) don't justify an `{error}`, so they don't disarm it.
    if !diagnostics.iter().any(|d| d.severity == Severity::Error) {
        'items: for item in all_checkable_items(db, file) {
            let (_, source_map) = body_with_source_map(db, item);
            for (expr, ty) in infer::infer(db, item).type_of_expr.iter() {
                if !ty.contains_error() {
                    continue;
                }
                let Some(ptr) = source_map.node_for_expr(expr) else {
                    continue;
                };
                diagnostics.push(Diagnostic {
                    range: ptr.text_range(),
                    severity: Severity::Error,
                    message: "internal error: this expression has type `{error}` but no \
                              error was reported — this is a bug in the Must language server"
                        .to_owned(),
                    fix: None,
                    related: Vec::new(),
                });
                break 'items;
            }
        }
    }

    // Hole-named items (`static _ = ...` / `const _ = ...`) bind nothing, so
    // their value can never be referenced — but they are still evaluated at
    // check time (statics and consts evaluate eagerly; see
    // `eval::const_value`/`const_block_values`, driven from `ide`), so a
    // panicking initializer still reports its own error alongside this
    // warning. A broken item with no name at all (a parse error, already
    // reported above) gets nothing: `_` is a real, distinct token from an
    // absent name (see `ast::Name::is_hole`), so this never fires for it.
    // Runs after the tripwire above so a hole item alone never masks it.
    for &item in file_item_ids(db, file) {
        let Some(name) = item_source(db, item).and_then(|it| it.name()) else {
            continue;
        };
        // An `export` item is used by the host, under its export name, so
        // `export("_start") static _` is the natural spelling of one this
        // side never calls.
        if !name.is_hole() || export_name(db, item).is_some() {
            continue;
        }
        diagnostics.push(Diagnostic {
            range: name.syntax().text_range(),
            severity: Severity::Warning,
            message: "this item binds nothing and its value cannot be used".to_owned(),
            fix: None,
            related: Vec::new(),
        });
    }

    diagnostics.extend(groups::big_group_diagnostics(db, file));
    diagnostics.sort_by_key(|d| (d.range.start(), d.range.end()));
    diagnostics
}

/// Whether the deciding name at `range` in `file` (`other` in a
/// construction field's `x: other…`) names a type, by the rule inference
/// reads the field with. `None` when no body expression sits there.
pub fn deciding_name_names_type(db: &dyn Db, file: SourceFile, range: TextRange) -> Option<bool> {
    let root = parse(db, file).syntax_node();
    let name_ref = root
        .covering_element(range)
        .ancestors()
        .find_map(ast::NameRef::cast)
        .filter(|name_ref| name_ref.syntax().text_range() == range)?;
    let item = checkable_item_at(db, file, name_ref.syntax())?;
    let (_, source_map) = body_with_source_map(db, item);
    let expr = source_map
        .expr_for_node(syntax::SyntaxNodePtr::new(name_ref.syntax()))
        .or_else(|| {
            let path = name_ref
                .syntax()
                .parent()
                .filter(|p| ast::PathExpr::can_cast(p.kind()))?;
            source_map.expr_for_node(syntax::SyntaxNodePtr::new(&path))
        })?;
    let type_params = infer::body_param_scope(db, item);
    let reading = infer::deciding_name_reading(
        resolutions(db, item).get(expr),
        &name_ref.text(),
        &type_params,
    );
    Some(reading == Some(false))
}

/// Whether `node` is in a construction field's operand that may be a value
/// (`x: other`, `x: a.&`); inference judges it by its deciding name, with
/// the body's names in hand. The walk climbs only the type nodes and record
/// type fields [`ast::RecordExprField::deciding_name`] descends through, so
/// a generic argument (`Foo` in `x: Vec::<Foo>`) keeps its own diagnostics.
fn in_undecided_operand(node: &syntax::SyntaxNode) -> bool {
    for ancestor in node.ancestors() {
        if let Some(field) = ast::RecordExprField::cast(ancestor.clone()) {
            return field.deciding_name().is_some();
        }
        let kind = ancestor.kind();
        if !(ast::Type::can_cast(kind) || kind == syntax::SyntaxKind::RECORD_TYPE_FIELD) {
            return false;
        }
    }
    false
}

/// The semantic diagnostics whose fact is a source range rather than a body
/// node: annotation and declaration rules, and the member and trait/impl
/// checks. [`range_traps`] turns their errors into trap sites.
#[salsa::tracked(returns(ref))]
pub fn range_diagnostics(db: &dyn Db, file: SourceFile) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();

    let item_name = |loc: &ItemLoc| item_source(db, loc.to_id(db)).and_then(|it| it.name());

    // ---- regions: signatures elide nothing, and the type-decl reserve ----
    //
    // Both are SYNTACTIC judgements, so they live here rather than in
    // inference: what is wrong with `T.&` is that a token is missing, and
    // no amount of type information changes that. Lowering stays permissive
    // (a region-less borrow gets `Region::Error` and checking continues),
    // which is the house split — recovery in the lowerer, the story here.
    //
    // These are the TYPE-position judgements. The expression-position twin
    // (`x.&::<@a>`, a region written on an operation) needs no binder at
    // all — the whole list is refused whatever it holds — so it lives one
    // layer out, in `syntax::validation`.
    for borrow in parse(db, file)
        .syntax_node()
        .descendants()
        .filter_map(ast::BorrowType::cast)
    {
        if in_undecided_operand(borrow.syntax()) {
            continue;
        }
        let anchor = borrow
            .amp_token()
            .map(|token| token.text_range())
            .unwrap_or_else(|| borrow.syntax().text_range());
        let Some(list) = borrow.generic_arg_list() else {
            // NO turbofish at all. Elision is deferred, not absent by
            // oversight: every region is hand-written until a corpus says
            // which rule earns its keep, so this reports rather than
            // guesses.
            diagnostics.push(Diagnostic {
                range: anchor,
                severity: Severity::Error,
                message: diag::BORROW_NEEDS_REGION.to_owned(),
                fix: None,
                related: Vec::new(),
            });
            continue;
        };
        let args: Vec<ast::GenericArg> = list.args().collect();
        if args.len() != 1 {
            diagnostics.push(Diagnostic {
                range: list.syntax().text_range(),
                severity: Severity::Error,
                message: diag::borrow_region_arity(args.len()),
                fix: None,
                related: Vec::new(),
            });
            continue;
        }
        let ast::GenericArg::RegionArg(region) = &args[0] else {
            diagnostics.push(Diagnostic {
                range: args[0].syntax().text_range(),
                severity: Severity::Error,
                message: diag::BORROW_REGION_KIND.to_owned(),
                fix: None,
                related: Vec::new(),
            });
            continue;
        };
        // Every NAMED region must be declared by an enclosing binder. This
        // is a syntactic question with a syntactic answer, and it has to be
        // asked here: signature lowering resolves an unknown name to
        // `Region::Error` and carries on, which without a diagnostic
        // surfaced as the compiler accusing ITSELF ("this expression has
        // type `{error}` but no error was reported") for a one-character
        // typo. Inside a join it was worse — silently accepted, the
        // obligation dropped.
        let binder = enclosing_binder_info(borrow.syntax());
        for token in region.regions() {
            let text = token.text();
            if text != "@_" && !binder.names_region(text) {
                diagnostics.push(Diagnostic {
                    range: token.text_range(),
                    severity: Severity::Error,
                    message: diag::unknown_region(text),
                    fix: None,
                    related: Vec::new(),
                });
            }
        }
        // `@_` says "there is a region here, infer it" — an answer a BODY
        // can give and a SIGNATURE cannot, because a signature's regions
        // are parameters, and a parameter needs the binder name that its
        // outlives clauses and its other mentions refer to. The positions
        // are told apart syntactically (`region_position`).
        let message = match region_position(borrow.syntax()) {
            RegionPosition::Body => continue,
            RegionPosition::Signature => diag::WILDCARD_REGION_IN_SIGNATURE,
            RegionPosition::ItemType => diag::WILDCARD_REGION_IN_ITEM_TYPE,
            RegionPosition::TypeDeclaration => diag::WILDCARD_REGION_IN_TYPE_DECL,
        };
        for token in region.regions() {
            if token.text() == "@_" {
                diagnostics.push(Diagnostic {
                    range: token.text_range(),
                    severity: Severity::Error,
                    message: message.to_owned(),
                    fix: None,
                    related: Vec::new(),
                });
            }
        }
    }

    // Region parameters on a TYPE declaration (`struct::<@a, T>`). Reserved,
    // not rejected: a region-carrying declaration needs variance and
    // well-formedness rulings this arc does not own. Reported at the
    // declaration so a user learns it once, where they wrote it.
    for param in parse(db, file)
        .syntax_node()
        .descendants()
        .filter_map(ast::RegionParam::cast)
    {
        if !region_param_on_type_declaration(param.syntax()) {
            continue;
        }
        diagnostics.push(Diagnostic {
            range: param.syntax().text_range(),
            severity: Severity::Error,
            message: diag::REGION_ON_TYPE_DECL.to_owned(),
            fix: None,
            related: Vec::new(),
        });
    }

    // ---- the cross-line block-tail lint ---------------------------------
    //
    // A statement whose expression ends in `}` closes itself (the grammar's
    // brace rule), and the expression grammar stays GREEDY across that
    // brace: `if c { } - 1` is one subtraction, not a statement and a
    // negation. That is the accepted price of never guessing — but when the
    // continuing token sits on a LATER LINE than the `}` it continues, the
    // text reads as two statements and parses as one expression, and only
    // the author knows which was meant. So: a warning, and the two ways out.
    // A match arm is the same trap with `,` for `;` — see `SplitPoint`.
    //
    // It lives here rather than in `syntax::validation` for one reason —
    // validation speaks only errors, and this is not an error. It needs
    // nothing else this layer has: no item tree, no types, only trivia.
    for node in parse(db, file).syntax_node().descendants() {
        let Some((brace, op, split)) = cross_line_block_tail(&node) else {
            continue;
        };
        diagnostics.push(Diagnostic {
            range: op.text_range(),
            severity: Severity::Warning,
            message: diag::block_tail_continued(op.text(), split),
            // ONE machine-applicable fix, the likelier intent: split — and
            // only where the split reading IS a program. A `.` or a `*`
            // cannot begin a statement, and only `- <integer> =>` begins an
            // arm, so inserting the separator anywhere else would take a
            // file that compiles to one that does not parse. The warning
            // still stands (both readings genuinely exist); what is withheld
            // is the button, and the message's affirm route is then the
            // whole answer. See `SplitPoint::could_begin_one`.
            //
            // The other way out — affirming the expression by moving the
            // operator up or parenthesizing — is named in the message
            // rather than offered, because a `Diagnostic` carries one fix.
            fix: split.could_begin_one(&op).then(|| syntax::Fix {
                label: format!("Insert `{}` after `}}`", split.separator()),
                edits: vec![syntax::TextEdit {
                    range: TextRange::empty(brace.text_range().end()),
                    insert: split.separator().to_owned(),
                }],
                new_files: Vec::new(),
            }),
            related: Vec::new(),
        });
    }

    // Imports: a path naming no module of the library, a name the module
    // does not declare or declares more than once, and a name this file
    // already declares or imports. The analyses are `file_imports` and
    // `file_scope`; only ranges attach here.
    let root = ast::SourceFile::cast(parse(db, file).syntax_node()).expect("a source file");
    let imported: Vec<(ast::UseName, ast::NameRef)> = root
        .use_items()
        .flat_map(|use_item| library::imported_names(&use_item))
        .collect();
    let imports = library::file_imports(db, file);
    for (use_item, error) in root.use_items().zip(&imports.paths) {
        let Some(library::PathError::NoModule { path }) = error else {
            continue;
        };
        let (message, fix) = match file.membership(db) {
            base_db::Membership::Library(_) => (
                format!("no module `{path}` in this project to import from"),
                None,
            ),
            // No library to import from: the fix makes the file's
            // directory one.
            base_db::Membership::Standalone => (
                format!(
                    "this file isn't in a project (no `must.toml` above it), \
                     so it cannot import from `{path}`"
                ),
                Some(create_manifest_fix()),
            ),
            // Loaded without its library: the library may well have
            // `path`, but nothing loaded it.
            base_db::Membership::Unknown => (
                format!("this file is loaded on its own, so it cannot import from `{path}`"),
                None,
            ),
        };
        let mut segments = use_item.segments().map(|s| s.syntax().text_range());
        let first = segments.next().expect("a path error has a path");
        diagnostics.push(Diagnostic {
            range: first.cover(segments.last().unwrap_or(first)),
            severity: Severity::Error,
            message,
            fix,
            related: Vec::new(),
        });
    }
    for ((_, name_ref), import) in imported.iter().zip(&imports.names) {
        let (message, related) = match &import.target {
            library::ImportTarget::NoItem { path, name } => {
                (format!("`{path}` declares no `{name}`"), Vec::new())
            }
            library::ImportTarget::Ambiguous { path, name, items } => {
                let related = (items.iter())
                    .filter_map(|(loc, _)| {
                        Some(RelatedInfo {
                            file: loc.file,
                            range: item_name(loc)?.syntax().text_range(),
                            message: "declared here".to_owned(),
                        })
                    })
                    .collect();
                (
                    format!("`{path}` declares `{name}` more than once"),
                    related,
                )
            }
            library::ImportTarget::Item { .. } | library::ImportTarget::NoPath => continue,
        };
        diagnostics.push(Diagnostic {
            range: name_ref.syntax().text_range(),
            severity: Severity::Error,
            message,
            fix: None,
            related,
        });
    }
    // A name declared or imported more than once, from `file_scope`: every
    // place it comes from carries the error and points at the others.
    let import_range = |index: usize| {
        imported
            .get(index)
            .map(|(use_name, name_ref)| match use_name.rename() {
                Some(rename) => rename.syntax().text_range(),
                None => name_ref.syntax().text_range(),
            })
    };
    for clash in &file_scope(db, file).clashes {
        let sites: Vec<(TextRange, &str)> = (clash.origins.iter())
            .filter_map(|origin| match origin {
                scopes::NameOrigin::Item(loc) => {
                    item_name(loc).map(|item| (item.syntax().text_range(), "also defined here"))
                }
                scopes::NameOrigin::Import(index) => {
                    import_range(*index).map(|range| (range, "also imported here"))
                }
            })
            .collect();
        for &(range, _) in &sites {
            let related = (sites.iter())
                .filter(|(other, _)| *other != range)
                .map(|&(other, message)| RelatedInfo {
                    file,
                    range: other,
                    message: message.to_owned(),
                })
                .collect();
            diagnostics.push(Diagnostic {
                range,
                severity: Severity::Error,
                message: diag::defined_multiple_times(&clash.name),
                fix: None,
                related,
            });
        }
    }

    // A provider that names no record (a name the file lacks, a static,
    // a record with an unknown field, ...). Syntax errors are validation's.
    for &item in file_item_ids(db, file) {
        let Some(Err(problem)) = links::extern_link_resolution(db, item) else {
            continue;
        };
        if problem.syntax {
            continue;
        }
        let error = match &problem.unknown_name {
            Some(name) => NameError::unknown(db, file, name, problem.message.clone(), is_value),
            None => NameError::new(problem.message.clone()),
        };
        let mut diagnostic = error.at(problem.range);
        diagnostic.related.extend(problem.related.iter().cloned());
        diagnostic.fix = (problem.remove_abi)
            .map(|range| syntax::Fix::removal("Remove `abi`".to_owned(), range));
        diagnostics.push(diagnostic);
    }

    // One foreign function declared with two types (E6): each declaration
    // carries the error and points at the other.
    for (item, other) in extern_link_clashes(db, library::library_of(db, file)) {
        if item.file != file {
            continue;
        }
        let (Some(name), Some(Ok(link))) = (
            item_name(item),
            links::extern_link_resolution(db, item.to_id(db)),
        ) else {
            continue;
        };
        let other_id = other.to_id(db);
        let message =
            diag::extern_link_clash(&link.to_string(), &ty::signature(db, other_id).display());
        diagnostics.push(Diagnostic {
            range: name.syntax().text_range(),
            severity: Severity::Error,
            message,
            fix: None,
            related: item_name(other)
                .map(|n| RelatedInfo {
                    file: other.file,
                    range: n.syntax().text_range(),
                    message: "also declared here".to_owned(),
                })
                .into_iter()
                .collect(),
        });
    }

    for &item in file_item_ids(db, file) {
        if export_name(db, item).is_none() {
            continue;
        }
        let (Some(message), Some(name)) =
            (export_problem(db, item), item_name(&item_loc(db, item)))
        else {
            continue;
        };
        diagnostics.push(Diagnostic {
            range: name.syntax().text_range(),
            severity: Severity::Error,
            message,
            fix: None,
            related: Vec::new(),
        });
    }

    // One host name exported twice: the host would have two answers to one
    // name, so each export carries the error and points at the other.
    for (item, other) in export_name_clashes(db, library::library_of(db, file)) {
        if item.file != file {
            continue;
        }
        let (Some(name), Some(item_name_node)) =
            (export_name(db, item.to_id(db)).as_deref(), item_name(item))
        else {
            continue;
        };
        diagnostics.push(Diagnostic {
            range: item_name_node.syntax().text_range(),
            severity: Severity::Error,
            message: diag::export_name_clash(name, other.display_name()),
            fix: None,
            related: item_name(other)
                .map(|n| RelatedInfo {
                    file: other.file,
                    range: n.syntax().text_range(),
                    message: "also exported here".to_owned(),
                })
                .into_iter()
                .collect(),
        });
    }

    // Bad type names, in any annotation position: unknown, naming a value
    // item, a `::` path that names no variant, or a generic mention whose
    // turbofish is wrong (arity, kinds, unrepresentable const args).
    // Without this, a typo'd type lowers to a silent `{error}` — this pass
    // is the diagnostic MIRROR of `ty`'s annotation lowering, which stays
    // purely syntactic (const eval never runs there) and silent. Type
    // params of an enclosing generic binder are real type names here (they
    // lower to rigid `Ty::Param`s), EXCEPT inside the binder itself: a
    // const param's declared type naming a type param is a dependent
    // param, deferred (TR06) — it lowers to a silent `{error}` with the
    // diagnostic below.
    for path_type in parse(db, file)
        .syntax_node()
        .descendants()
        .filter_map(ast::PathType::cast)
    {
        let Some(name_ref) = path_type.name_ref() else {
            continue;
        };
        let name = name_ref.text();
        // Inside a `with`-chain, only the semantic member contexts are
        // judged — everything else is parse-and-reserve territory whose
        // single reservation diagnostic already tells the story.
        if in_reserved_with_region(path_type.syntax()) {
            continue;
        }
        // Bound positions, supertrait clauses and alias RHS name TRAITS,
        // not types — judged by the trait definition diagnostics, skipped
        // by the type mirror.
        if path_type.syntax().parent().is_some_and(|p| {
            ast::TypeParam::can_cast(p.kind())
                || ast::RequiresClause::can_cast(p.kind())
                || ast::TraitAlias::can_cast(p.kind())
        }) {
            continue;
        }
        // A PathType sitting in a CONST-argument position of an enclosing
        // turbofish (`Buf::<N>`'s `N` parses as a type arg) is judged by
        // the owner's argument checks — inference for expression-position
        // mentions, [`apply_position_diagnostics`] for annotations — never
        // as a type of its own.
        if in_const_arg_position(db, file, &path_type) {
            continue;
        }
        if in_undecided_operand(path_type.syntax()) {
            continue;
        }
        let binder = enclosing_binder_info(path_type.syntax());
        if path_type.generic_arg_list().is_some() || binder.names_const_param(&name) {
            // A turbofish (or a const-param name in plain type position):
            // the generic-mention checks own the whole judgement here — a
            // binder param with args, a non-generic target with args, and
            // every per-argument problem.
            apply_position_diagnostics(
                db,
                file,
                path_type.syntax(),
                &name,
                path_type.generic_arg_list().as_ref(),
                &binder,
                &mut diagnostics,
            );
            continue;
        }
        let message = match type_param_binding(&path_type, &name) {
            // In scope and rigid: a use is fine, but a type param has no
            // variants to name through `::`.
            TypeParamBinding::Bound => path_type.variant_name_ref().map(|_| {
                NameError::new(format!("`{name}` has no variants (it is a type parameter)"))
            }),
            TypeParamBinding::InOwnBinder => Some(NameError::new(
                "a const parameter's type cannot mention a type parameter".to_owned(),
            )),
            TypeParamBinding::NotBound => match path_type.variant_name_ref() {
                Some(variant) => variant_position_error(db, file, &path_type, &name, &variant),
                None => type_position_error(db, file, &name),
            },
        };
        if let Some(error) = message {
            diagnostics.push(error.at(path_type.syntax().text_range()));
            continue;
        }
        // A GENERIC type item mentioned bare: annotation lowering is
        // syntactic, so the arity must always be spelled in type position
        // (`Pair::<usize>`, `_` holes allowed where inference can fill
        // them).
        if path_type.variant_name_ref().is_none()
            && !matches!(
                type_param_binding(&path_type, &name),
                TypeParamBinding::Bound | TypeParamBinding::InOwnBinder
            )
            && let Some(Resolution::TypeItem(loc)) = type_scope(db, file).resolve(&name)
        {
            let arity = decl_generics_len(db, &loc);
            if arity > 0 {
                diagnostics.push(Diagnostic {
                    range: path_type.syntax().text_range(),
                    severity: Severity::Error,
                    message: diag::generic_arg_count(&name, arity, 0),
                    fix: None,
                    related: declared_here(db, &loc),
                });
            }
        }
    }

    // Array-type LENGTHS in annotation position: the diagnostic MIRROR of
    // `ty`'s array lowering, which reads the length off the syntax
    // (eval-free, like every const arg) and stays silent about anything it
    // can't represent. Same judgement as a turbofish's const argument
    // against a `usize`-declared param: literals type-check by literal
    // kind, a bare name must be an in-scope `usize` const param, and a
    // `const { ... }` block is outside the annotation domain entirely.
    for array_type in parse(db, file)
        .syntax_node()
        .descendants()
        .filter_map(ast::ArrayType::cast)
    {
        let Some(len) = array_type.len() else {
            // No length at all: the parse error covers it.
            continue;
        };
        if in_reserved_with_region(array_type.syntax()) {
            continue;
        }
        let binder = enclosing_binder_info(array_type.syntax());
        if let Some(message) = array_len_annotation_error(db, file, &len, &binder) {
            diagnostics.push(Diagnostic {
                range: len.syntax().text_range(),
                severity: Severity::Error,
                message,
                fix: None,
                related: Vec::new(),
            });
        }
    }

    // One binder, one name per parameter, whatever the kind: a rigid
    // `Ty::Param` is positional and a const param's mention resolves to the
    // LAST declaration of the name, so a repeat leaves the earlier
    // parameter unnameable rather than ambiguous. Reported at the second
    // occurrence, pointing at the first. Per LIST, not per item: two
    // binders are two namespaces, whoever owns them — which is what leaves
    // a member's own `T` free to shadow its owner's.
    let named = |name: ast::Name| (name.text(), name.syntax().text_range());
    for list in parse(db, file)
        .syntax_node()
        .descendants()
        .filter_map(ast::GenericParamList::cast)
    {
        let mut seen: Vec<(String, TextRange)> = Vec::new();
        for param in list.params() {
            let declared = match &param {
                ast::GenericParam::TypeParam(it) => it.name().map(named),
                ast::GenericParam::ConstParam(it) => it.name().map(named),
                // A region's name carries its `@` sigil, so it collides
                // only with another region's — except `@_`, which is the
                // elision sigil and not a name at all. Refused here, and
                // left out of the collision bookkeeping so a second one
                // gets the same true answer instead of "duplicate".
                ast::GenericParam::RegionParam(it) => match it.region_token() {
                    Some(token) if token.text() == "@_" => {
                        diagnostics.push(Diagnostic {
                            range: token.text_range(),
                            severity: Severity::Error,
                            message: diag::WILDCARD_REGION_IN_BINDER.to_owned(),
                            fix: None,
                            related: Vec::new(),
                        });
                        continue;
                    }
                    token => token.map(|token| (token.text().to_owned(), token.text_range())),
                },
            };
            let Some((text, range)) = declared.filter(|(text, _)| !text.is_empty()) else {
                continue;
            };
            match seen.iter().find(|(seen, _)| *seen == text) {
                Some(&(_, first)) => diagnostics.push(Diagnostic {
                    range,
                    severity: Severity::Error,
                    message: format!("duplicate generic parameter `{text}`"),
                    fix: None,
                    related: vec![RelatedInfo {
                        file,
                        range: first,
                        message: "first declared here".to_owned(),
                    }],
                }),
                None => seen.push((text, range)),
            }
        }
    }

    // The item-level generic rule (TR06): a generic fn literal's binder
    // signature IS the item's contract, so every param and the return type
    // must be written — the fact is range-free (`generics` non-empty,
    // synthesized `type_ref` absent), only the range attaches here. Const-
    // param declared types get the enum-payload treatment: real type
    // syntax, but nothing to infer a hole from.
    for &item in file_item_ids(db, file) {
        let Some(data) = item_data(db, item).as_ref() else {
            continue;
        };
        if data.generics.is_empty() {
            continue;
        }
        let fn_literal =
            item_source(db, item)
                .and_then(|it| it.body())
                .and_then(|body| match body {
                    ast::Expr::FnLiteral(fn_lit) => Some(fn_lit),
                    _ => None,
                });
        let Some(fn_literal) = fn_literal else {
            continue;
        };
        if data.type_ref.is_none() {
            let range = fn_literal
                .generic_param_list()
                .map(|list| list.syntax().text_range())
                .unwrap_or_else(|| fn_literal.syntax().text_range());
            diagnostics.push(Diagnostic {
                range,
                severity: Severity::Error,
                message: diag::GENERIC_FN_NEEDS_FULL_ANNOTATION.to_owned(),
                fix: None,
                related: Vec::new(),
            });
        }
        for param in fn_literal
            .generic_param_list()
            .into_iter()
            .flat_map(|list| list.params())
        {
            let ast::GenericParam::ConstParam(const_param) = param else {
                continue;
            };
            let Some(ty) = const_param.ty() else {
                // No declared type at all: the parse error covers it.
                continue;
            };
            let type_ref = TypeRef::from_ast(ty.clone());
            // Fn values are outside the const-arg domain (TR06: concrete
            // data types only): their identity is a `BodyId` arena index,
            // which renumbers under body edits — instance identity built
            // on one would churn.
            // Rejected here at the source (the declaration); inference
            // repeats the same text at any mention that would pass one.
            if type_ref.mentions_fn() {
                diagnostics.push(Diagnostic {
                    range: ty.syntax().text_range(),
                    severity: Severity::Error,
                    message: diag::FN_CONST_ARG.to_owned(),
                    fix: None,
                    related: Vec::new(),
                });
                continue;
            }
            // Array values stay outside the const-arg domain too (the
            // ruled domain is builtins + records + variants) — same
            // declaration-site rejection, same belt at mentions.
            if type_ref.mentions_array() {
                diagnostics.push(Diagnostic {
                    range: ty.syntax().text_range(),
                    severity: Severity::Error,
                    message: diag::ARRAY_CONST_ARG.to_owned(),
                    fix: None,
                    related: Vec::new(),
                });
                continue;
            }
            if type_ref.is_fully_typed() {
                continue;
            }
            diagnostics.push(Diagnostic {
                range: ty.syntax().text_range(),
                severity: Severity::Error,
                message: "a const parameter's type must be a fully written type; \
                          a declaration has nothing to infer `_` from"
                    .to_owned(),
                fix: None,
                related: Vec::new(),
            });
        }
    }

    // `type` declarations: the RHS must be a `struct` or `enum` literal
    // whose field values / variant payloads are types. `type_decl` reads
    // the same shape syntactically; every `TypeRef::Error` (and every
    // erased inference variable) it can produce has a diagnostic from here.
    for &item in file_item_ids(db, file) {
        let Some(ast::Item::TypeItem(decl)) = item_source(db, item) else {
            continue;
        };
        let Some(rhs) = decl.body() else {
            // No RHS at all: the parse errors cover it.
            continue;
        };
        match rhs {
            ast::Expr::RecordExpr(record) => {
                type_decl_field_diagnostics(&record, &mut diagnostics);
            }
            ast::Expr::EnumExpr(en) => {
                enum_decl_payload_diagnostics(&en, &mut diagnostics);
            }
            other => diagnostics.push(Diagnostic {
                range: other.syntax().text_range(),
                severity: Severity::Error,
                message: "only a `struct` or `enum` literal can declare a type".to_owned(),
                fix: None,
                related: Vec::new(),
            }),
        }
    }

    // Inherent members: definition-site rules that live on the range-free
    // member facts, with only the range attached here.
    member_definition_diagnostics(db, file, &mut diagnostics);

    // Traits: requirement rules, bound-name resolution, impl-head
    // resolution, coherence (duplicate impls) and impl-vs-requirement
    // matching.
    trait_definition_diagnostics(db, file, &mut diagnostics);

    diagnostics
}

/// The fix for a standalone file: an empty `must.toml` beside it makes its
/// directory a library.
pub fn create_manifest_fix() -> syntax::Fix {
    syntax::Fix {
        label: "Create `must.toml` here, making this directory a project".to_owned(),
        edits: Vec::new(),
        new_files: vec!["must.toml".to_owned()],
    }
}

/// "Insert `{text}` before `.{name}`", at a field access's or dot-call's
/// own `dot`, so the rest of the chain keeps its layout.
fn insert_before_dot(dot: &syntax::SyntaxToken, text: &str, name: &str) -> syntax::Fix {
    syntax::Fix {
        label: format!("Insert `{text}` before `.{name}`"),
        edits: vec![syntax::TextEdit {
            range: TextRange::empty(dot.text_range().start()),
            insert: text.to_owned(),
        }],
        new_files: Vec::new(),
    }
}

/// The `param: forget` bound a leak's message offers, written into the
/// binder of the enclosing `fn` that declares `param`, after any bounds it
/// already has. None when no `fn` declares it (the owning `type` does) or
/// the binder must match a trait's requirement.
pub fn forget_bound_fix(node: &syntax::SyntaxNode, param: &str) -> Option<syntax::Fix> {
    let declared = declaring_param(node, |generic| match generic {
        ast::GenericParam::TypeParam(type_param)
            if type_param.name().is_some_and(|name| name.text() == param) =>
        {
            Some(type_param)
        }
        _ => None,
    })?;
    append_bound(
        declared
            .bounds()
            .last()
            .map(|bound| bound.syntax().text_range()),
        declared.name()?.syntax().text_range(),
        "forget",
        format!("Require `{param}: forget`"),
    )
}

/// The `longer: shorter` clause an outlives error asks for, written into
/// the binder of the enclosing `fn` that declares `longer`, after any
/// bounds it already has. None for an overlap (any one member would do,
/// so the choice is the user's), and where [`forget_bound_fix`] has none.
fn outlives_bound_fix(
    node: &syntax::SyntaxNode,
    longer: &str,
    shorter: &[String],
) -> Option<syntax::Fix> {
    let [shorter] = shorter else {
        return None;
    };
    let declared = declaring_param(node, |generic| match generic {
        ast::GenericParam::RegionParam(region) if region.name().as_deref() == Some(longer) => {
            Some(region)
        }
        _ => None,
    })?;
    append_bound(
        declared.bounds().last().map(|bound| bound.text_range()),
        declared.region_token()?.text_range(),
        shorter,
        format!("Declare `{longer}: {shorter}`"),
    )
}

/// The parameter `pick` accepts in the binder of the innermost `fn`
/// around `node` that declares one. None when that `fn` is a trait-impl
/// member: its binder must match the requirement's, so a bound written
/// into it alone trades one error for another, and changing the trait's
/// contract is the user's call.
fn declaring_param<T>(
    node: &syntax::SyntaxNode,
    pick: impl Fn(ast::GenericParam) -> Option<T>,
) -> Option<T> {
    let (fn_lit, param) = node
        .ancestors()
        .filter_map(ast::FnLiteral::cast)
        .find_map(|fn_lit| {
            let param = fn_lit.generic_param_list()?.params().find_map(&pick)?;
            Some((fn_lit, param))
        })?;
    let in_trait_impl = (fn_lit.syntax().parent())
        .and_then(|member| member.parent())
        .and_then(ast::ImplElement::cast)
        .is_some_and(|impl_| !impl_.is_self_head());
    (!in_trait_impl).then_some(param)
}

/// The child of `parent` that continues its place: a field's receiver, an
/// index base, the operand of a deref, borrow, address-of or parentheses,
/// or the callee of a dot-call. The unsafe wrap climbs and reads places
/// through this one table.
fn place_child(parent: &ast::Expr) -> Option<ast::Expr> {
    match parent {
        ast::Expr::FieldExpr(field) => field.receiver(),
        ast::Expr::IndexExpr(index) => index.base(),
        ast::Expr::DerefExpr(_)
        | ast::Expr::BorrowExpr(_)
        | ast::Expr::AddrOfExpr(_)
        | ast::Expr::ParenExpr(_) => parent.syntax().children().find_map(ast::Expr::cast),
        ast::Expr::CallExpr(call) => call
            .callee()
            .filter(|callee| matches!(callee, ast::Expr::FieldExpr(_))),
        _ => None,
    }
}

/// The ranges of the place expressions `expr` is built on, read down from
/// it through `place_child`. A call at the top is the operation itself, and
/// it reads its whole callee, however that is written; a call below the
/// top ends the place, since its result is a new value. Calls themselves
/// are left out.
fn place_spine(expr: &ast::Expr) -> Vec<TextRange> {
    std::iter::successors(Some(expr.clone()), |current| match current {
        ast::Expr::CallExpr(call) if current == expr => call.callee(),
        ast::Expr::CallExpr(_) => None,
        _ => place_child(current),
    })
    .filter(|current| !matches!(current, ast::Expr::CallExpr(_)))
    .map(|current| current.syntax().text_range())
    .collect()
}

/// A fix adding `bound` to a binder parameter: ` + bound` after its last
/// bound, else `: bound` after its name.
fn append_bound(
    last_bound: Option<TextRange>,
    name: TextRange,
    bound: &str,
    label: String,
) -> Option<syntax::Fix> {
    let (at, insert) = match last_bound {
        Some(last) => (last.end(), format!(" + {bound}")),
        None => (name.end(), format!(": {bound}")),
    };
    Some(syntax::Fix {
        label,
        edits: vec![syntax::TextEdit {
            range: TextRange::empty(at),
            insert,
        }],
        new_files: Vec::new(),
    })
}

/// The `unsafe { ... }` block the message asks for, around the operation
/// at `node` and nothing else, so the block vouches for that operation
/// alone. A place is wrapped whole, since a block's value would copy out of
/// it; an assigned place is wrapped with its whole statement. None when
/// that would also swallow another unsafe operation (`others`), which
/// needs its own look.
fn unsafe_block_fix(node: syntax::SyntaxNode, others: &[TextRange]) -> Option<syntax::Fix> {
    let operation = node.text_range();
    let mut expr = ast::Expr::cast(node)?;
    // Climb while the operation is part of a place or the callee of a
    // dot-call. A call's result is a value of its own, so the climb ends at
    // the call: a deref above it is another operation.
    while let Some(parent) = expr.syntax().parent().and_then(ast::Expr::cast) {
        if matches!(expr, ast::Expr::CallExpr(_)) || place_child(&parent).as_ref() != Some(&expr) {
            break;
        }
        expr = parent;
    }
    let assigned = (expr.syntax().parent())
        .and_then(ast::AssignStmt::cast)
        .filter(|stmt| stmt.lhs().as_ref() == Some(&expr));
    let (wrapped, close) = match assigned {
        Some(stmt) => {
            let next =
                std::iter::successors(stmt.syntax().last_token(), |token| token.next_token())
                    .skip(1)
                    .find(|token| !token.kind().is_trivia());
            // A next statement that could continue the block needs a `;`.
            let continues = next.is_some_and(|token| SplitPoint::Statement.could_begin_one(&token));
            (stmt.syntax().clone(), if continues { " };" } else { " }" })
        }
        None => (expr.syntax().clone(), " }"),
    };
    let range = wrapped.text_range();
    // The derefs along the wrapped place are this block's to vouch for;
    // an unsafe call, an index operand, call arguments or a right-hand
    // side are not, so another operation there withholds the fix.
    let spine = place_spine(&expr);
    if others
        .iter()
        .any(|other| *other != operation && range.contains_range(*other) && !spine.contains(other))
    {
        return None;
    }
    Some(syntax::Fix {
        label: "Wrap in `unsafe { }`".to_owned(),
        edits: vec![
            syntax::TextEdit {
                range: TextRange::empty(range.start()),
                insert: "unsafe { ".to_owned(),
            },
            syntax::TextEdit {
                range: TextRange::empty(range.end()),
                insert: close.to_owned(),
            },
        ],
        new_files: Vec::new(),
    })
}

/// Moves a path's member turbofish onto its owner segment, `owner`.
/// `Self` takes no arguments, so `Self::m::<...>` is rewritten through
/// the name the file knows the owner by, if any.
fn owner_args_fix(path: &ast::PathExpr, owner: &names::NameInFile) -> Option<syntax::Fix> {
    let owner_ref = path.name_ref()?;
    let member_args = path.member_generic_args()?;
    let args = member_args.generic_arg_list()?;
    if path.generic_arg_list().is_some() {
        return None;
    }
    let owner_name = owner.shown();
    let owner_edit = if owner_ref.text() == "Self" {
        let owner = owner.written.as_deref()?;
        syntax::TextEdit {
            range: owner_ref.syntax().text_range(),
            insert: format!("{owner}::{}", args.syntax().text()),
        }
    } else {
        syntax::TextEdit {
            range: TextRange::empty(owner_ref.syntax().text_range().end()),
            insert: format!("::{}", args.syntax().text()),
        }
    };
    Some(syntax::Fix {
        label: format!("Move the arguments to `{owner_name}`"),
        edits: vec![
            owner_edit,
            syntax::TextEdit {
                range: member_args.syntax().text_range(),
                insert: String::new(),
            },
        ],
        new_files: Vec::new(),
    })
}

/// The fix for `x.into()` where not every value fits: `x.try_into().unwrap()`,
/// which panics on the values that don't.
/// `into::<u8>` in a callee `x.into::<u8>`: the member and its turbofish,
/// not the receiver.
fn member_and_turbofish_range(callee: &syntax::SyntaxNode) -> Option<TextRange> {
    let name = ast::FieldExpr::cast(callee.clone())?.name_ref()?;
    Some(TextRange::new(
        name.syntax().text_range().start(),
        callee.text_range().end(),
    ))
}

fn try_into_unwrap_fix(callee: ast::FieldExpr) -> Option<syntax::Fix> {
    let name = callee.name_ref()?;
    let call = ast::CallExpr::cast(callee.syntax().parent()?)?;
    Some(syntax::Fix {
        label: "Use `try_into` and `unwrap`".to_owned(),
        edits: vec![
            syntax::TextEdit {
                range: name.syntax().text_range(),
                insert: "try_into".to_owned(),
            },
            syntax::TextEdit {
                range: TextRange::empty(call.syntax().text_range().end()),
                insert: ".unwrap()".to_owned(),
            },
        ],
        new_files: Vec::new(),
    })
}

/// The fix for a borrow `found` where its referent is wanted: undo a
/// borrow written right there (`x.&`), else read through with `.*`. No fix
/// when `found` is not a postfix chain, where `.*` might not bind to all
/// of it.
fn read_through_fix(found: ast::Expr) -> Option<syntax::Fix> {
    if let ast::Expr::BorrowExpr(borrow) = &found {
        let place = borrow.receiver()?;
        return Some(syntax::Fix {
            label: "Remove the borrow".to_owned(),
            edits: vec![syntax::TextEdit {
                range: TextRange::new(
                    place.syntax().text_range().end(),
                    borrow.syntax().text_range().end(),
                ),
                insert: String::new(),
            }],
            new_files: Vec::new(),
        });
    }
    let postfix = matches!(
        found,
        ast::Expr::PathExpr(_)
            | ast::Expr::CallExpr(_)
            | ast::Expr::FieldExpr(_)
            | ast::Expr::DerefExpr(_)
            | ast::Expr::IndexExpr(_)
            | ast::Expr::ParenExpr(_)
    );
    if !postfix {
        return None;
    }
    Some(read_through(found.syntax(), ".*".to_owned()))
}

/// The `.*` fix for a shorthand record field (`struct { b, }`), whose
/// value is the name's own node rather than an expression: spell the value
/// out as `b = b.*`.
fn shorthand_read_through_fix(found: syntax::SyntaxNode) -> Option<syntax::Fix> {
    let name = ast::NameRef::cast(found)?;
    let field = ast::RecordExprField::cast(name.syntax().parent()?)?;
    if !field.is_shorthand() {
        return None;
    }
    Some(read_through(name.syntax(), format!(" = {}.*", name.text())))
}

/// The `.*` quick fix: `insert` goes right after `node`.
fn read_through(node: &syntax::SyntaxNode, insert: String) -> syntax::Fix {
    syntax::Fix {
        label: "Read through the borrow with `.*`".to_owned(),
        edits: vec![syntax::TextEdit {
            range: TextRange::empty(node.text_range().end()),
            insert,
        }],
        new_files: Vec::new(),
    }
}

/// The "Add missing match arms" quick fix, attached to
/// [`InferenceDiagnostic::NonExhaustiveMatch`]: one arm per missing
/// pattern, which is already valid pattern source.
///
/// The edit is a pure insertion right after the last existing arm, or
/// right after `{` when there is none (the empty-arm-list case) — never a
/// replacement, so nothing already in the file (a stray comment, unusual
/// spacing) is ever dropped. A trailing `\n` plus the match's own base
/// indentation is appended only when no line break already separates the
/// anchor from the closing `}` (a tight or space-separated empty arm list,
/// or a non-empty one written on one line) — whenever a line break already
/// sits there (the common, multi-line case), the buffer's own existing run
/// back to `}` supplies it and is left exactly as written.
///
/// Each generated arm is `Shape::Circle(_) => panic("unhandled
/// Shape::Circle(_)"),`: `panic` types as `!` and joins with any other
/// arm's type unconditionally, so the edit can never introduce a new type
/// error on top of the one it's fixing, and the message reads honestly as
/// "not yet handled" — an empty body wouldn't parse, and `()` would
/// type-check silently wherever the match's own type happens to permit it,
/// reading as "handled" when it isn't.
fn match_arms_fix<'db>(
    db: &'db dyn Db,
    item: ItemId<'db>,
    syntax_root: &syntax::SyntaxNode,
    source_map: &BodySourceMap,
    expr: ExprId,
    missing: &Missing,
) -> Option<syntax::Fix> {
    let ptr = source_map.node_for_expr(expr)?;
    let match_expr = ast::MatchExpr::cast(ptr.to_node(syntax_root))?;
    let l_brace = match_expr.l_brace_token()?;
    let r_brace = match_expr.r_brace_token()?;
    let match_start = match_expr.syntax().text_range().start();
    // Values no pattern can name get the catch-all.
    let catch_all = ["_".to_owned()];
    let missing = match missing {
        Missing::Everything => &catch_all[..],
        Missing::Patterns(patterns) => patterns,
    };
    if missing.is_empty() {
        return None;
    }

    let last_arm = match_expr.arms().last();
    let anchor = last_arm
        .as_ref()
        .map(|arm| arm.syntax().text_range().end())
        .unwrap_or_else(|| l_brace.text_range().end());
    let r_brace_start = r_brace.text_range().start();
    debug_assert!(
        anchor <= r_brace_start,
        "the last arm sits inside the arm list, so its end can never pass \
         the list's own closing brace"
    );

    let text = item.file(db).text(db);
    let indent = syntax::line_indent(text, match_start);

    // A comma-less last arm is legal (a `}`-bodied arm never needs one, and
    // neither does the arm immediately before the list's own `}` — see
    // `grammar.rs`'s `match_arm`), so inserting straight after it would
    // glue two arms together into unparseable text. A comma after a
    // `}`-bodied arm is always accepted (`eat`, not `expect`), so
    // prefixing one whenever the last arm's own last token isn't already
    // one is safe unconditionally.
    let needs_comma = last_arm.is_some_and(|arm| {
        arm.syntax()
            .last_token()
            .is_none_or(|t| t.kind() != syntax::SyntaxKind::COMMA)
    });

    let arm_lines: Vec<String> = missing
        .iter()
        .map(|pattern| format!("{pattern} => panic(\"unhandled {pattern}\"),"))
        .collect();

    Some(syntax::insert_lines_fix(
        "Add missing match arms",
        text,
        anchor,
        r_brace_start,
        &indent,
        if needs_comma { "," } else { "" },
        &arm_lines,
    ))
}

/// Definition-site rules for inherent members, reported at the member's
/// own syntax: the fully-annotated rule (member signatures are always
/// annotation-derived — dot-call resolution reads heads without
/// inference) and duplicate member names. Fields and members are SEPARATE
/// namespaces (G13): a member named like a field is legal — call syntax
/// selects the member, bare access the field — so no collision rule
/// lives here.
fn member_definition_diagnostics(db: &dyn Db, file: SourceFile, diagnostics: &mut Vec<Diagnostic>) {
    for &owner in file_item_ids(db, file) {
        let members = item_tree::type_members(db, owner);
        let ranges = MemberNameRanges::new(db, owner);
        for member in members {
            if member.type_ref.is_none()
                && let Some(range) = ranges.get(&member.name, member.disambiguator)
            {
                diagnostics.push(Diagnostic {
                    range,
                    severity: Severity::Error,
                    message: format!(
                        "member `{}` must spell its full signature: \
                         every parameter and the return type",
                        member.bare_name()
                    ),
                    fix: None,
                    related: Vec::new(),
                });
            }
            if member.disambiguator > 0
                && let Some(range) = ranges.get(&member.name, member.disambiguator)
            {
                let related = ranges
                    .get(&member.name, 0)
                    .map(|first| {
                        vec![RelatedInfo {
                            file,
                            range: first,
                            message: "first defined here".to_owned(),
                        }]
                    })
                    .unwrap_or_default();
                diagnostics.push(Diagnostic {
                    range,
                    severity: Severity::Error,
                    message: format!("duplicate member `{}`", member.bare_name()),
                    fix: None,
                    related,
                });
            }
        }
    }
}

/// Name ranges of `owner`'s members, read from its syntax on the first
/// lookup (a full with-chain walk) and reused after.
struct MemberNameRanges<'db> {
    db: &'db dyn Db,
    owner: ItemId<'db>,
    sources: std::cell::OnceCell<Vec<item_tree::MemberSource>>,
}

impl<'db> MemberNameRanges<'db> {
    fn new(db: &'db dyn Db, owner: ItemId<'db>) -> Self {
        Self {
            db,
            owner,
            sources: std::cell::OnceCell::new(),
        }
    }

    /// The name range of member `name` (qualified for trait-impl members)
    /// with disambiguator `dis`, or the whole member's when it has no name.
    fn get(&self, name: &str, dis: u32) -> Option<TextRange> {
        self.sources
            .get_or_init(|| {
                item_source(self.db, self.owner)
                    .map(|decl| item_tree::semantic_member_sources(&decl))
                    .unwrap_or_default()
            })
            .iter()
            .find(|source| source.name == name && source.disambiguator == dis)
            .map(|source| {
                source
                    .member
                    .name()
                    .map(|n| n.syntax().text_range())
                    .unwrap_or_else(|| source.member.syntax().text_range())
            })
    }
}

/// The name range of the requirement `name` in the trait declared at
/// `trait_loc` — the "required here" related location.
fn requirement_related(db: &dyn Db, trait_loc: &ItemLoc, name: &str) -> Vec<RelatedInfo> {
    requirement_members(db, trait_loc, &[name])
        .iter()
        .filter_map(|req| required_here(trait_loc, req))
        .collect()
}

/// The "`name` is required by `Trait` here" location of requirement `req`.
fn required_here(trait_loc: &ItemLoc, req: &ast::Member) -> Option<RelatedInfo> {
    let name = req.name()?;
    Some(RelatedInfo {
        file: trait_loc.file,
        range: name.syntax().text_range(),
        message: format!("`{}` is required by `{}` here", name.text(), trait_loc.name),
    })
}

/// The requirements of `trait_loc` named in `names`, in declaration order,
/// the first of each name only.
fn requirement_members(db: &dyn Db, trait_loc: &ItemLoc, names: &[&str]) -> Vec<ast::Member> {
    let Some(ast::Item::TraitItem(decl)) = item_source(db, trait_loc.to_id(db)) else {
        return Vec::new();
    };
    let Some(requires) = decl.requires_def() else {
        return Vec::new();
    };
    let mut found: Vec<String> = Vec::new();
    requires
        .members()
        .filter(|member| {
            let Some(name) = member.name().map(|n| n.text()) else {
                return false;
            };
            if !names.contains(&name.as_str()) || found.contains(&name) {
                return false;
            }
            found.push(name);
            true
        })
        .collect()
}

const ADD_MISSING_MEMBERS: &str = "Add missing members";

/// The "Add missing members" quick fix: a stub for each of `stubbed` (the
/// missing requirements that spell their full signature), after the impl's
/// last member or its `{`, with the `use` items its names need. A
/// body-elided impl (`impl T;`) gets a body.
fn missing_members_fix(
    mut speller: StubSpeller<'_>,
    element: &ast::ImplElement,
    file_text: &str,
    stubbed: &[ast::Member],
) -> Option<syntax::Fix> {
    let stubs: Vec<String> = stubbed
        .iter()
        .filter_map(|req| member_stub(&mut speller, req))
        .map(|stub| stub.text())
        .collect();
    if stubs.is_empty() {
        return None;
    }
    let mut fix = members_fix(element, file_text, &stubs)?;
    fix.edits.splice(0..0, speller.imports_edit());
    Some(fix)
}

/// The edit that writes `stubs` into the impl's body.
fn members_fix(
    element: &ast::ImplElement,
    file_text: &str,
    stubs: &[String],
) -> Option<syntax::Fix> {
    let indent = syntax::line_indent(file_text, element.syntax().text_range().start());
    let Some(r_brace) = element.r_brace_token() else {
        let semicolon = element
            .syntax()
            .children_with_tokens()
            .filter_map(|child| child.into_token())
            .find(|token| token.kind() == syntax::SyntaxKind::SEMICOLON)?;
        return Some(syntax::Fix {
            label: ADD_MISSING_MEMBERS.to_owned(),
            edits: vec![syntax::TextEdit {
                range: semicolon.text_range(),
                insert: format!(" {{{}\n{indent}}}", syntax::indented_lines(&indent, stubs)),
            }],
            new_files: Vec::new(),
        });
    };
    let anchor = std::iter::successors(r_brace.prev_token(), |token| token.prev_token())
        .find(|token| !token.kind().is_trivia())?;
    Some(syntax::insert_lines_fix(
        ADD_MISSING_MEMBERS,
        file_text,
        anchor.text_range().end(),
        r_brace.text_range().start(),
        &indent,
        "",
        stubs,
    ))
}

/// Whether `member`, the syntax of one of the `missing` requirements,
/// spells its full signature. One that doesn't carries its own error: the
/// quick fix writes no member for it, and completion offers just `name =`.
fn spells_full_signature(missing: &[&item_tree::TraitRequirement], member: &ast::Member) -> bool {
    let name = member.name().map(|n| n.text());
    missing
        .iter()
        .any(|req| name.as_deref() == Some(req.name.as_str()) && req.sig.is_some())
}

/// An impl member written out from its requirement, up to its body:
/// `name = fn::<binder>(a: T, b: U) -> R`.
struct StubHead {
    name: String,
    /// The requirement's signature as written: `fn(Self) -> usize`.
    requirement: String,
    head: String,
}

impl StubHead {
    /// The whole member, as the "Add missing members" fix writes it:
    /// the head and a `panic` body, which types as `!` and so adds no
    /// error of its own.
    fn text(&self) -> String {
        format!(
            "{} {{ panic(\"unimplemented {}\") }};",
            self.head, self.name
        )
    }
}

/// The head of a member stub for a requirement, its types written as
/// `speller` spells them. The parameters get plain names; the
/// unused-binding warning and its rename fix cover them. `None` only for a
/// requirement that does not spell its full signature, before anything is
/// spelled.
fn member_stub(speller: &mut StubSpeller<'_>, req: &ast::Member) -> Option<StubHead> {
    let name = req.name()?.text();
    let Some(ast::Type::FnType(fn_type)) = req.ty() else {
        return None;
    };
    let param_types = fn_type
        .params_types()
        .into_iter()
        .collect::<Option<Vec<_>>>()?;
    let ret_type = fn_type.ret_type()?.ty()?;
    let binder: Vec<String> = fn_type
        .syntax()
        .descendants()
        .filter_map(|node| match ast::GenericParam::cast(node)? {
            ast::GenericParam::TypeParam(param) => param.name(),
            ast::GenericParam::ConstParam(param) => param.name(),
            ast::GenericParam::RegionParam(_) => None,
        })
        .map(|name| name.text())
        .collect();
    let binder_text = match fn_type.generic_param_list() {
        Some(list) => speller.spell(list.syntax(), &binder),
        None => String::new(),
    };
    let params = (param_types.iter().enumerate())
        .map(|(index, ty)| {
            format!(
                "{}: {}",
                stub_param_name(index),
                speller.spell(ty.syntax(), &binder)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let ret = speller.spell(ret_type.syntax(), &binder);
    Some(StubHead {
        requirement: fn_type.syntax().text().to_string(),
        head: format!("{name} = fn{binder_text}({params}) -> {ret}"),
        name,
    })
}

/// A missing member of a trait impl, for member completion in its body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberStub {
    pub name: String,
    /// The requirement's signature as written: `fn(Self) -> usize`, or
    /// whatever of it the trait wrote.
    pub requirement: String,
    /// The member up to its body, `name = fn(a: Self) -> usize`; just
    /// `name =` when the requirement does not spell its full signature.
    pub head: String,
    /// The edit adding the `use` items this stub's names need in the
    /// impl's file, if they need any.
    pub imports: Option<syntax::TextEdit>,
}

/// The members the trait impl starting at `impl_start` (its `impl`
/// keyword) does not implement yet, in requirement order: the same ones
/// its "is missing the members" error names. Each stub's `imports` cover
/// only its own names. Empty for an inherent impl or one whose head does
/// not resolve.
pub fn missing_member_stubs(
    db: &dyn Db,
    file: SourceFile,
    impl_start: TextSize,
) -> Vec<MemberStub> {
    let impls = traits::trait_impls(db, file);
    // Each owner's chain is walked once, however many impls it has.
    let mut starts: rustc_hash::FxHashMap<ItemLoc, Vec<TextSize>> = Default::default();
    let Some(site) = impls.sites_in(file).map(|(_, site)| site).find(|site| {
        let owner_starts = starts.entry(site.owner.clone()).or_insert_with(|| {
            item_source(db, site.owner.to_id(db))
                .map(|decl| {
                    (traits::trait_impl_elements(&decl).into_iter())
                        .map(|(element, _)| element.syntax().text_range().start())
                        .collect()
                })
                .unwrap_or_default()
        });
        owner_starts.get(site.ordinal as usize) == Some(&impl_start)
    }) else {
        return Vec::new();
    };
    let (Some(trait_loc), Some(_)) = (&site.trait_, &site.self_key) else {
        return Vec::new();
    };
    let missing: Vec<&item_tree::TraitRequirement> =
        item_tree::trait_requirements(db, trait_loc.to_id(db))
            .iter()
            .filter(|req| traits::implementing_member(db, site, &req.name).is_none())
            .collect();
    let names: Vec<&str> = missing.iter().map(|req| req.name.as_str()).collect();
    requirement_members(db, trait_loc, &names)
        .iter()
        .filter_map(|req| {
            let name = req.name()?.text();
            let mut speller = StubSpeller::new(db, trait_loc.file, file);
            let stub = if spells_full_signature(&missing, req) {
                member_stub(&mut speller, req)
            } else {
                None
            };
            Some(match stub {
                Some(stub) => MemberStub {
                    name: stub.name,
                    requirement: stub.requirement,
                    head: stub.head,
                    imports: speller.imports_edit(),
                },
                None => MemberStub {
                    requirement: (req.ty())
                        .map_or_else(String::new, |ty| ty.syntax().text().to_string()),
                    head: format!("{name} ="),
                    name,
                    imports: None,
                },
            })
        })
        .collect()
}

/// Writes a requirement's types for an impl in another file. A type or
/// trait name the impl's file resolves to something else is written as the
/// impl file's own name for that item, or imported under its declared name
/// when the impl's file has that name free. Otherwise it is written as the
/// trait's file wrote it, and the member's signature error says which type
/// was meant.
///
/// TODO(#285): write a module path (`a::Cmp`) for a name the
/// impl's file has taken, once type position takes one.
///
/// TODO(#252): names are checked against file scope only. Once
/// trait impls on generic types land, the self type's generic params hide
/// file items in its `with` chain and must count as taken here too.
struct StubSpeller<'db> {
    db: &'db dyn Db,
    trait_file: SourceFile,
    impl_file: SourceFile,
    /// The items the stubs import, each once.
    imports: Vec<StubImport>,
}

/// An item a stub imports under its declared `name`.
struct StubImport {
    loc: ItemLoc,
    module: String,
    name: String,
}

impl<'db> StubSpeller<'db> {
    fn new(db: &'db dyn Db, trait_file: SourceFile, impl_file: SourceFile) -> Self {
        StubSpeller {
            db,
            trait_file,
            impl_file,
            imports: Vec::new(),
        }
    }

    /// The edit adding the `use` items the stubs need, if they need any.
    fn imports_edit(&self) -> Option<syntax::TextEdit> {
        (!self.imports.is_empty()).then(|| {
            use_items_edit(
                (self.imports.iter()).map(|import| (import.module.as_str(), import.name.as_str())),
            )
        })
    }

    /// `node`'s text with each type and trait name spelled for the impl's
    /// file. `binder` names the params of the binders in it, which stay as
    /// written.
    fn spell(&mut self, node: &syntax::SyntaxNode, binder: &[String]) -> String {
        let start = node.text_range().start();
        let mut text = node.text().to_string();
        let mut respelled = Vec::new();
        for path in node.descendants().filter_map(ast::PathType::cast) {
            let Some(name_ref) = path.name_ref() else {
                continue;
            };
            let name = name_ref.text();
            if name.is_empty() || name == "Self" || binder.contains(&name) {
                continue;
            }
            let spelling = self.spelling(&name);
            if spelling != name {
                respelled.push((name_ref.syntax().text_range() - start, spelling));
            }
        }
        for (range, spelling) in respelled.into_iter().rev() {
            text.replace_range(std::ops::Range::<usize>::from(range), &spelling);
        }
        text
    }

    /// What the impl's file calls the item `name` names in the trait's
    /// file: its own name for it, or the declared name, imported when the
    /// impl's file has it free and written as is when not.
    fn spelling(&mut self, name: &str) -> String {
        if self.trait_file == self.impl_file {
            return name.to_owned();
        }
        let wanted = scopes::file_scope(self.db, self.trait_file).resolve(name);
        let scope = scopes::file_scope(self.db, self.impl_file);
        if scope.resolve(name) == wanted {
            return name.to_owned();
        }
        // A builtin the impl's file shadows, or an ambiguous name, has no
        // other spelling there.
        let Some(Resolution::TypeItem(loc) | Resolution::TraitItem(loc)) = &wanted else {
            return name.to_owned();
        };
        if let Some(own) = scope
            .iter()
            .filter(|(_, resolution)| Some(resolution) == wanted.as_ref())
            .map(|(own, _)| own)
            .min()
        {
            return own.to_owned();
        }
        if let Some(import) = self.imports.iter().find(|import| import.loc == *loc) {
            return import.name.clone();
        }
        let declared = loc.display_name().to_owned();
        let free = scope.resolve(&declared).is_none()
            && scopes::Builtin::by_name(&declared).is_none()
            && !self.imports.iter().any(|import| import.name == declared);
        if let (true, Some(module)) = (free, library::module_path(self.db, loc.file)) {
            self.imports.push(StubImport {
                loc: loc.clone(),
                module,
                name: declared.clone(),
            });
        }
        declared
    }
}

/// `a` through `z`, then `p26`, `p27`, ...
fn stub_param_name(index: usize) -> String {
    match u8::try_from(index).ok().filter(|i| *i < 26) {
        Some(i) => char::from(b'a' + i).to_string(),
        None => format!("p{index}"),
    }
}

/// Definition-site rules for the trait layer: requirement well-formedness,
/// bound-name resolution in live binder positions, impl-head resolution,
/// coherence (one impl per (trait, type) bucket — TR04, trivial
/// ground-disjointness while everything is non-generic) and
/// impl-vs-requirement matching (missing/extra members, signature and
/// binder agreement).
fn trait_definition_diagnostics(db: &dyn Db, file: SourceFile, diagnostics: &mut Vec<Diagnostic>) {
    // Requirements: duplicates and the fully-annotated rule.
    for &item in file_item_ids(db, file) {
        let Some(ast::Item::TraitItem(decl)) = item_source(db, item) else {
            continue;
        };
        // A trait named after a CAPABILITY. Legal — capability names are
        // not reserved words — but a bound naming one asks the language for
        // the capability and never looks a trait up (see
        // [`capability_bound`]), so this trait can never be reached through
        // `T: forget`. A warning rather than an error: the declaration is
        // fine and only its reachability is surprising, which is exactly
        // what a warning is for.
        if let Some(name) = decl.name()
            && !matches!(capability_bound(&name.text()), CapabilityBound::NotOne)
        {
            diagnostics.push(Diagnostic {
                range: name.syntax().text_range(),
                severity: Severity::Warning,
                message: format!(
                    "`{}` is the name of a capability, so `T: {}` asks for the capability \
                     and never for this trait; nothing can reach it through a bound",
                    name.text(),
                    name.text()
                ),
                fix: None,
                related: Vec::new(),
            });
        }
        let Some(requires) = decl.requires_def() else {
            continue;
        };
        // A reserved generic trait carries its own reservation; judging
        // its requirements would be noise.
        if requires.generic_param_list().is_some() {
            continue;
        }
        let mut seen: Vec<String> = Vec::new();
        for member in requires.members() {
            if member.type_token().is_some()
                || member.const_token().is_some()
                || member.eq_token().is_some()
            {
                continue;
            }
            let Some(name_node) = member.name() else {
                continue;
            };
            let name = name_node.text();
            if name.is_empty() {
                continue;
            }
            let range = name_node.syntax().text_range();
            if seen.contains(&name) {
                diagnostics.push(simple_error(
                    range,
                    format!("duplicate requirement `{name}`"),
                ));
                continue;
            }
            seen.push(name.clone());
            // The fully-annotated rule: a requirement is a contract, so it
            // writes a return type and no `_` hole. A missing parameter list
            // or type, and reserved shapes (`unsafe fn`, non-fn signatures),
            // are syntax errors.
            if let Some(ast::Type::FnType(fn_type)) = member.ty()
                && fn_type.unsafe_token().is_none()
            {
                let ret = fn_type.ret_type();
                let has_hole = fn_type
                    .param_list()
                    .into_iter()
                    .flat_map(|list| list.params())
                    .filter_map(|param| param.ty())
                    .chain(ret.as_ref().and_then(|rt| rt.ty()))
                    .any(|ty| !TypeRef::from_ast(ty).is_fully_typed());
                if ret.is_none() || has_hole {
                    diagnostics.push(simple_error(
                        range,
                        format!(
                            "requirement `{name}` must spell its full signature: \
                             every parameter's type and the return type"
                        ),
                    ));
                }
            }
        }
    }

    // Bounds in live binder positions (fn literals and requirement
    // signatures) must name traits.
    for type_param in parse(db, file)
        .syntax_node()
        .descendants()
        .filter_map(ast::TypeParam::cast)
    {
        let owner_kind = type_param
            .syntax()
            .parent()
            .and_then(|list| list.parent())
            .map(|owner| owner.kind());
        let live = owner_kind
            .is_some_and(|kind| ast::FnLiteral::can_cast(kind) || ast::FnType::can_cast(kind));
        if !live {
            // Reserved binder homes (type declarations, `with::<...>`,
            // `requires::<...>`) carry their own reservations.
            continue;
        }
        let mut fn_bounds = 0;
        for bound in type_param.bounds() {
            if let ast::Type::FnBound(fn_bound) = &bound {
                if !fn_bound.is_fn() {
                    continue; // validation refuses every other name
                }
                fn_bounds += 1;
                // TODO(#223): a requirement's fn bound needs its
                // call sites to relate the instantiation to it.
                let refusal = if owner_kind.is_some_and(ast::FnType::can_cast) {
                    Some(simple_error(
                        bound.syntax().text_range(),
                        "a fn bound on a requirement's parameter is not supported yet".to_owned(),
                    ))
                } else {
                    fn_bound_refusal(fn_bound, fn_bounds)
                };
                diagnostics.extend(refusal);
                continue;
            }
            let ast::Type::PathType(path) = &bound else {
                continue; // validation's shape errors cover it
            };
            if path.generic_arg_list().is_some() || path.variant_name_ref().is_some() {
                continue; // validation's shape errors cover it
            }
            let Some(name_ref) = path.name_ref() else {
                continue;
            };
            let name = name_ref.text();
            if name == syntax::FN_BOUND_NAME {
                continue; // validation asks for the parameter list
            }
            // A CAPABILITY in the bounds slot is not a trait lookup at all:
            // the vocabulary is the language's (`syntax::CAPABILITIES`), so
            // no file can declare its way into or out of one, and no scope
            // answer can turn `forget` into a missing trait. `forget` is
            // the only one a body can ask for; the rest of the vocabulary
            // is named so the reservation reads as a reservation instead of
            // as a typo.
            match capability_bound(&name) {
                CapabilityBound::NotOne => {}
                CapabilityBound::Forget => continue,
                CapabilityBound::Refused(message) => {
                    diagnostics.push(simple_error(bound.syntax().text_range(), message));
                    continue;
                }
            }
            let error = match reject_ambiguous(file_scope(db, file).resolve(&name), &name) {
                Err(error) => Some(error),
                // A RESERVED generic trait must not go semantically live
                // through a bound (reserved for generic traits).
                Ok(Some(Resolution::TraitItem(loc))) => {
                    traits::item_is_generic(db, &loc).then(|| {
                        NameError::new(format!(
                            "`{name}` is a reserved generic trait \
                         (generic traits are not supported yet); it cannot be a bound"
                        ))
                    })
                }
                Ok(Some(_)) => Some(NameError::new(format!("`{name}` is not a trait"))),
                Ok(None) => {
                    if ty::builtin_type_by_name(&name).is_some() {
                        Some(NameError::new(format!("`{name}` is not a trait")))
                    } else {
                        let message = format!("unknown trait `{name}`");
                        Some(NameError::unknown(db, file, &name, message, is_trait))
                    }
                }
            };
            if let Some(error) = error {
                diagnostics.push(error.at(bound.syntax().text_range()));
            }
        }
    }

    // Impl sites: head resolution, member coverage and matching.
    let impls = traits::trait_impls(db, file);
    for (_, site) in impls.sites_in(file) {
        let element_slot = std::cell::OnceCell::new();
        let element = || element_slot.get_or_init(|| traits::impl_site_source(db, site));
        let head_range = || element().as_ref().map(ast::ImplElement::head_range);
        let impl_range = || element().as_ref().map(ast::ImplElement::header_range);
        if site.type_side && site.trait_.is_none() {
            let error = match reject_ambiguous(file_scope(db, file).resolve(&site.head), &site.head)
            {
                Err(error) => Some(error),
                // Resolvable, but reserved: the impl must not go live.
                Ok(Some(Resolution::TraitItem(_))) => Some(NameError::new(format!(
                    "`{}` is a reserved generic trait \
                     (generic traits are not supported yet); it cannot be implemented",
                    site.head
                ))),
                Ok(Some(_)) => Some(NameError::new(format!("`{}` is not a trait", site.head))),
                Ok(None) => {
                    // A builtin TYPE name in a type-side head (`impl usize`
                    // in a type's chain): not a trait — say so, matching
                    // the bound-position wording.
                    if ty::builtin_type_by_name(&site.head).is_some() {
                        Some(NameError::new(format!("`{}` is not a trait", site.head)))
                    } else {
                        let message = format!("unknown trait `{}`", site.head);
                        Some(NameError::unknown(db, file, &site.head, message, is_trait))
                    }
                }
            };
            if let (Some(error), Some(range)) = (error, head_range()) {
                diagnostics.push(error.at(range));
            }
            continue;
        }
        if !site.type_side && site.self_key.is_none() {
            let error = match reject_ambiguous(type_scope(db, file).resolve(&site.head), &site.head)
            {
                Err(error) => Some(error),
                Ok(Some(Resolution::TypeItem(_))) => {
                    // Resolvable but generic: reserved (generic-type impls).
                    Some(NameError::new(
                        "impls for generic types are not supported yet".to_owned(),
                    ))
                }
                Ok(_) => {
                    match reject_ambiguous(file_scope(db, file).resolve(&site.head), &site.head) {
                        Err(error) => Some(error),
                        Ok(Some(Resolution::TraitItem(_))) => Some(NameError::new(format!(
                            "`{}` is a trait; an impl in a trait's `with`-chain names the \
                         IMPLEMENTING type",
                            site.head
                        ))),
                        Ok(Some(_)) => {
                            Some(NameError::new(format!("`{}` is not a type", site.head)))
                        }
                        Ok(None) => {
                            let message = format!("unknown type `{}`", site.head);
                            Some(NameError::unknown(db, file, &site.head, message, is_type))
                        }
                    }
                }
            };
            if let (Some(error), Some(range)) = (error, head_range()) {
                diagnostics.push(error.at(range));
            }
            continue;
        }
        let (Some(trait_loc), Some(self_key)) = (&site.trait_, &site.self_key) else {
            continue;
        };
        let requirements = item_tree::trait_requirements(db, trait_loc.to_id(db));
        let owner_id = site.owner.to_id(db);
        let members = item_tree::type_members(db, owner_id);
        let site_members: Vec<&item_tree::MemberData> = members
            .iter()
            .filter(
                |m| matches!(&m.home, item_tree::MemberHome::TraitImpl { head } if *head == site.head),
            )
            .collect();
        let member_ranges = MemberNameRanges::new(db, owner_id);
        let mut missing: Vec<&item_tree::TraitRequirement> = Vec::new();
        for req in requirements {
            let Some(member) = traits::implementing_member(db, site, &req.name) else {
                missing.push(req);
                continue;
            };
            // A member that isn't fully annotated already carries its own
            // diagnostic; matching against a broken signature is noise.
            if member.type_ref.is_none() {
                continue;
            }
            let range = || member_ranges.get(&member.name, member.disambiguator);
            if let Err(mismatch) = traits::binders_match(
                db,
                (trait_loc.file, &req.generics),
                (site.owner.file, &member.generics),
            ) {
                let Some(range) = range() else {
                    continue;
                };
                // TODO(#163): bounds in any order, and the
                // message stops naming one.
                let mut message = format!(
                    "member `{}`'s generic binder does not match `{}`'s requirement \
                     (arity, kinds and bounds must agree, the bounds in the requirement's \
                     order)",
                    req.name,
                    trait_loc.display_name(),
                );
                // A bound written alike on both sides can still name two
                // traits (a file's own `Show` against the trait file's).
                if let Some((wanted, written)) = mismatch.look_alike_bound() {
                    message.push_str(&format!(
                        ": the requirement's bound is `{}`, this one is `{}`",
                        ty::qualified_name(db, wanted),
                        ty::qualified_name(db, written),
                    ));
                }
                diagnostics.push(Diagnostic {
                    range,
                    severity: Severity::Error,
                    message,
                    fix: None,
                    related: requirement_related(db, trait_loc, &req.name),
                });
                continue;
            }
            // The signature must equal the requirement with `Self` (and
            // the binder params, index-matched) substituted. A requirement
            // that isn't fully written carries its own diagnostic.
            let member_loc = ItemLoc::member(&site.owner, &member.name, member.disambiguator);
            let Some(expected) =
                traits::lower_requirement_sig(db, trait_loc, req, &member_loc, self_key.to_ty())
            else {
                continue;
            };
            let actual = ty::signature(db, member_loc.to_id(db));
            if expected != actual && !expected.contains_error() && !actual.contains_error() {
                let Some(range) = range() else {
                    continue;
                };
                let (expected_text, actual_text) = ty::display_pair(db, &expected, &actual);
                diagnostics.push(Diagnostic {
                    range,
                    severity: Severity::Error,
                    message: format!(
                        "member `{}` does not match `{}`'s requirement: expected `{}`, \
                         found `{}`",
                        req.name,
                        trait_loc.display_name(),
                        expected_text,
                        actual_text,
                    ),
                    fix: None,
                    related: requirement_related(db, trait_loc, &req.name),
                });
            }
        }
        if !missing.is_empty()
            && let Some(range) = impl_range()
        {
            let names: Vec<&str> = missing.iter().map(|req| req.name.as_str()).collect();
            let missing_reqs = requirement_members(db, trait_loc, &names);
            let stubbed: Vec<ast::Member> = (missing_reqs.iter())
                .filter(|member| spells_full_signature(&missing, member))
                .cloned()
                .collect();
            let names = names
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>();
            let message = match names.split_last() {
                Some((last, [])) => format!("the member {last}"),
                Some((last, rest)) => format!("the members {} and {last}", rest.join(", ")),
                None => unreachable!("`missing` is not empty"),
            };
            diagnostics.push(Diagnostic {
                range,
                severity: Severity::Error,
                message: format!(
                    "this impl of `{}` is missing {message}",
                    trait_loc.display_name()
                ),
                fix: element().as_ref().and_then(|element| {
                    let speller = StubSpeller::new(db, trait_loc.file, file);
                    missing_members_fix(speller, element, file.text(db), &stubbed)
                }),
                related: missing_reqs
                    .iter()
                    .filter_map(|req| required_here(trait_loc, req))
                    .collect(),
            });
        }
        for member in &site_members {
            if !requirements
                .iter()
                .any(|req| req.name == member.bare_name())
            {
                let Some(range) = member_ranges.get(&member.name, member.disambiguator) else {
                    continue;
                };
                diagnostics.push(Diagnostic {
                    range,
                    severity: Severity::Error,
                    message: format!(
                        "`{}` has no requirement `{}`",
                        trait_loc.display_name(),
                        member.bare_name()
                    ),
                    fix: None,
                    related: declared_here(db, trait_loc),
                });
            }
        }
    }

    // Coherence: at most one impl per (trait, self type) bucket, reported
    // at every later impl in this file.
    for (index, site) in impls.sites_in(file) {
        let (Some(trait_loc), Some(self_key)) = (&site.trait_, &site.self_key) else {
            continue;
        };
        let first_index = impls.buckets[&(trait_loc.clone(), self_key.clone())][0];
        if first_index == index {
            continue;
        }
        let first = &impls.sites[first_index];
        let related = traits::impl_site_source(db, first)
            .map(|element| {
                vec![RelatedInfo {
                    file: first.owner.file,
                    range: element.header_range(),
                    message: "first implemented here".to_owned(),
                }]
            })
            .unwrap_or_default();
        let Some(element) = traits::impl_site_source(db, site) else {
            continue;
        };
        diagnostics.push(Diagnostic {
            range: element.header_range(),
            severity: Severity::Error,
            message: format!(
                "duplicate impl of `{}` for `{}`",
                trait_loc.display_name(),
                self_key.display()
            ),
            fix: None,
            related,
        });
    }
}

/// The error for `name` in *type* position, if any. Mirrors the resolution
/// order of `ty::lower_type_path` exactly — a `type` item wins, then the
/// builtin types, then a value item is "not a type" — so every silent
/// `Ty::Error` the lowering produces has a diagnostic from here. (Only the
/// *message choice* consults the full [`file_scope`]; this function runs in
/// the diagnostics aggregator, outside the inference firewall.)
/// Why `callee_node` sits in a const context, for a const-check finding's
/// second [`RelatedInfo`]: climbing from the callee, the nearest enclosing
/// `const { ... }` block or `const fn` literal, or — climbing all the way
/// out without finding either — the item's own initializer (every
/// `static`/`const` item's value is a const context to begin with). A
/// plain (non-`const`) `fn` literal exits the const context, so climbing
/// stops there without a match (const-checking itself never marks
/// anything inside one `in_const`, so a finding can't be *inside* a plain
/// fn's body without also being inside one of the two reasons above,
/// nested within it).
fn const_context_reason(
    db: &dyn Db,
    item: ItemId<'_>,
    file: SourceFile,
    callee_node: syntax::SyntaxNode,
) -> Option<RelatedInfo> {
    // `ancestors()` yields the node itself first; skip it — a directly
    // *called* plain `fn` literal is itself the finding (never the const
    // context's boundary: that reasoning only applies to an *enclosing*
    // literal the callee sits inside of).
    for ancestor in callee_node.ancestors().skip(1) {
        if let Some(block) = ast::ConstBlockExpr::cast(ancestor.clone()) {
            let token = block.const_token()?;
            return Some(RelatedInfo {
                file,
                range: token.text_range(),
                message: "this `const` block is a const context".to_owned(),
            });
        }
        if let Some(fn_lit) = ast::FnLiteral::cast(ancestor.clone()) {
            if fn_lit.is_const() {
                let token = fn_lit.const_token()?;
                return Some(RelatedInfo {
                    file,
                    range: token.text_range(),
                    message: "this `const fn` is always a const context".to_owned(),
                });
            }
            // A plain `fn` literal boundary: nothing further out is the
            // reason for a callee actually inside it.
            break;
        }
    }
    let token = item_source(db, item)?.syntax().first_token()?;
    Some(RelatedInfo {
        file,
        range: token.text_range(),
        message: "this item's initializer is a const context".to_owned(),
    })
}

/// Whether `node` sits inside a `with`-chain but OUTSIDE the semantic
/// member contexts (inherent members, trait-impl members) — reserved
/// territory the annotation mirror stays quiet about. Impl HEADS are also
/// mirror-exempt (they name traits/implementers, judged by the trait
/// definition diagnostics, not the type mirror).
fn in_reserved_with_region(node: &syntax::SyntaxNode) -> bool {
    // Walk up to the nearest `with` group or element (`impl`, `unsafe`,
    // `for`, even one written without its group). Under an element and
    // outside a member is a head, so reserved; elsewhere it is reserved
    // unless the member context is live.
    let mut in_member = false;
    for n in node.ancestors() {
        if ast::Member::can_cast(n.kind()) {
            in_member = true;
        } else if ast::Element::can_cast(n.kind()) || ast::WithGroup::can_cast(n.kind()) {
            let head = !in_member && ast::Element::can_cast(n.kind());
            return head || syntax::semantic_member_context(node).is_none();
        }
    }
    false
}

/// A MEMBER's own turbofish list on the node that carries it: one level
/// down inside `MEMBER_GENERIC_ARGS`, under a path
/// (`Option::map::<bool>`) or under a field expression (`o.map::<bool>`).
/// Deliberately not the path's own `generic_arg_list`, which is the OWNER's
/// list on the same node.
fn member_generic_arg_list(node: syntax::SyntaxNode) -> Option<ast::GenericArgList> {
    ast::PathExpr::cast(node.clone())
        .and_then(|path| path.member_generic_arg_list())
        .or_else(|| ast::FieldExpr::cast(node)?.member_generic_arg_list())
}

/// The generic binder scoping a MEMBER context: the OWNER type
/// declaration's binder list (on its RHS `struct`/`enum` literal), found by
/// climbing from a `with`-group to its `type` item. `None` outside member
/// contexts.
fn member_owner_binder_list(group: &ast::WithGroup) -> Option<ast::GenericParamList> {
    let item = group.syntax().parent().and_then(ast::TypeItem::cast)?;
    match item.body()? {
        ast::Expr::RecordExpr(record) => record.generic_param_list(),
        ast::Expr::EnumExpr(en) => en.generic_param_list(),
        _ => None,
    }
}

/// How `name`, at the position of `path_type`, relates to the enclosing
/// generic binders — the syntactic mirror of the param scope inference
/// lowers annotations under.
enum TypeParamBinding {
    /// Declared by an enclosing fn literal's binder; the mention is inside
    /// the literal (its param/return annotations or its body).
    Bound,
    /// Declared by a binder the mention sits INSIDE of (a const param's
    /// declared type): a dependent const param, deferred (TR06).
    InOwnBinder,
    NotBound,
}

fn type_param_binding(path_type: &ast::PathType, name: &str) -> TypeParamBinding {
    // The binder list is a direct child of its literal, so climbing hits
    // the list (if the path is inside one) strictly before that literal.
    let mut inside_binder = true;
    let mut passed_a_binder_list = false;
    // A type param's fn bound (`F: Fn(T) -> U`, #223) may name its
    // binder's other params; only a const param's TYPE may not.
    let mut passed_a_const_param = false;
    for ancestor in path_type.syntax().ancestors() {
        if ast::GenericParamList::can_cast(ancestor.kind()) {
            passed_a_binder_list = true;
        }
        if ast::ConstParam::can_cast(ancestor.kind()) {
            passed_a_const_param = true;
        }
        // A binder can sit on a fn literal or (for type declarations) on a
        // `struct`/`enum` literal — all three are climbed the same way. A
        // MEMBER context (climbing reaches a `with`-group) is scoped by
        // the OWNER's binder, plus `Self`; a member fn literal's OWN
        // binder (trait-impl members) and a requirement signature's
        // (`fmt: fn::<W: Write>(...)`) sit closer in and are climbed
        // first. A `requires` body binds `Self` too.
        let list = if let Some(fn_literal) = ast::FnLiteral::cast(ancestor.clone()) {
            match fn_literal.generic_param_list() {
                Some(list) => Some(list),
                // A binder-less literal is transparent: the item-level (or
                // owner) binder scopes it.
                None => continue,
            }
        } else if let Some(fn_type) = ast::FnType::cast(ancestor.clone()) {
            // Only requirement-signature fn types carry a binder; plain fn
            // TYPES are transparent.
            match fn_type.generic_param_list() {
                Some(list) => Some(list),
                None => continue,
            }
        } else if let Some(requires) = ast::RequiresDef::cast(ancestor.clone()) {
            if name == "Self" {
                return TypeParamBinding::Bound;
            }
            // The reserved `requires::<...>` binder still BINDS its names
            // (so reserved code carries one reservation, not name noise).
            match requires.generic_param_list() {
                Some(list) => Some(list),
                None => continue,
            }
        } else if let Some(record) = ast::RecordExpr::cast(ancestor.clone()) {
            match record.generic_param_list() {
                Some(list) => Some(list),
                // A nested (binder-less) record literal is transparent —
                // the item-level binder scopes the whole declaration.
                None => continue,
            }
        } else if let Some(en) = ast::EnumExpr::cast(ancestor.clone()) {
            match en.generic_param_list() {
                Some(list) => Some(list),
                None => continue,
            }
        } else if let Some(group) = ast::WithGroup::cast(ancestor.clone()) {
            if name == "Self" {
                return TypeParamBinding::Bound;
            }
            match member_owner_binder_list(&group) {
                Some(list) => Some(list),
                None => continue,
            }
        } else {
            continue;
        };
        let declares = list
            .into_iter()
            .flat_map(|list| list.params())
            .any(|param| match param {
                ast::GenericParam::TypeParam(it) => it.name().is_some_and(|n| n.text() == name),
                ast::GenericParam::RegionParam(_) | ast::GenericParam::ConstParam(_) => false,
            });
        if declares {
            return if inside_binder && passed_a_binder_list && passed_a_const_param {
                TypeParamBinding::InOwnBinder
            } else {
                TypeParamBinding::Bound
            };
        }
        // Past the first literal, any binder list we crossed belonged
        // to it, not to a literal further out.
        inside_binder = false;
    }
    TypeParamBinding::NotBound
}

/// The generic-binder arity of the type item `loc` (0 for non-generic).
fn decl_generics_len(db: &dyn Db, loc: &ItemLoc) -> usize {
    item_data(db, loc.to_id(db))
        .as_ref()
        .map(|data| data.generics.len())
        .unwrap_or(0)
}

/// The "declared here" hint pointing at `loc`'s name — the same related
/// info the expression-side `GenericArgCount` renders.
fn declared_here(db: &dyn Db, loc: &ItemLoc) -> Vec<RelatedInfo> {
    item_source(db, loc.to_id(db))
        .and_then(|it| it.name())
        .map(|name| {
            vec![RelatedInfo {
                file: loc.file,
                range: name.syntax().text_range(),
                message: "declared here".to_owned(),
            }]
        })
        .unwrap_or_default()
}

/// When `enum_ty` is an enum and `other` is a different type, the note that
/// says to `match` on it: the variants whose payload carries an `other`, or
/// every variant when none does.
fn enum_comparison_note(db: &dyn Db, enum_ty: &Ty, other: &Ty) -> Option<String> {
    let Ty::Named(named) = enum_ty else {
        return None;
    };
    if let Ty::Named(NamedTy { decl, .. }) = other
        && *decl == named.decl
    {
        return None;
    }
    let variants = enum_variants(db, named.decl.to_id(db)).as_ref()?;
    let name = named.decl.display_name();
    let mut carriers = Vec::new();
    let mut all = Vec::new();
    for (variant, payload) in variants {
        let payload = ty::substitute_payload(payload, &named.decl, &named.args);
        let rendered = format!("`{name}::{}`", render_variant(variant, &payload));
        if payload.contains(other) {
            carriers.push(rendered.clone());
        }
        all.push(rendered);
    }
    Some(if carriers.is_empty() {
        format!(
            "`{name}` is an enum: `match` on it to tell its variants apart ({})",
            all.join(", ")
        )
    } else {
        format!(
            "`{name}` is an enum: `match` on it to get at the `{}` in {}",
            other.display(),
            carriers.join(" or ")
        )
    })
}

/// What a borrow type at `node` may name as its region.
pub struct BorrowRegions {
    /// The regions in scope, sigil included, in binder order: the names the
    /// unknown-region check accepts (`@_` aside).
    pub declared: Vec<String>,
    /// The fn literal or member fn type whose binder can declare a region
    /// for the borrow, and whether the borrow is in its return type.
    pub signature: Option<(syntax::SyntaxNode, bool)>,
    /// `@_` is accepted: the region is inferred (see [`region_position`]).
    pub inferred: bool,
}

/// The [`BorrowRegions`] of the borrow type at `node`.
pub fn borrow_regions(node: &syntax::SyntaxNode) -> BorrowRegions {
    BorrowRegions {
        declared: enclosing_binder_info(node).regions,
        inferred: region_position(node) == RegionPosition::Body,
        signature: region_owner(node),
    }
}

/// The enclosing generic binder's params, read syntactically — the mirror
/// of the [`crate::ty`] `ParamScope` annotation lowering runs under.
#[derive(Default)]
struct BinderInfo {
    type_params: Vec<String>,
    /// `(name, declared type)` per const param.
    const_params: Vec<(String, Option<ast::Type>)>,
    /// Declared region names, sigil included (`@a`).
    regions: Vec<String>,
}

impl BinderInfo {
    fn names_type_param(&self, name: &str) -> bool {
        self.type_params.iter().any(|param| param == name)
    }
    fn names_region(&self, name: &str) -> bool {
        self.regions.iter().any(|region| region == name)
    }
    fn names_const_param(&self, name: &str) -> bool {
        self.const_params.iter().any(|(param, _)| param == name)
    }
    fn const_param_ty(&self, name: &str) -> Option<&ast::Type> {
        self.const_params
            .iter()
            .find(|(param, _)| param == name)
            .and_then(|(_, ty)| ty.as_ref())
    }
}

/// The binder of the first enclosing generic literal — a `fn::<...>`, or a
/// type declaration's `struct::<...>`/`enum::<...>`. Literals without a
/// binder are climbed through (the item-level binder scopes the whole
/// body/declaration).
fn enclosing_binder_info(node: &syntax::SyntaxNode) -> BinderInfo {
    // `Self` is a bound type name inside any member/requirement context.
    let self_in_scope = node
        .ancestors()
        .any(|n| ast::WithGroup::can_cast(n.kind()) || ast::RequiresDef::can_cast(n.kind()));
    for ancestor in node.ancestors() {
        // A MEMBER context: the OWNER's binder scopes member signatures
        // and bodies (a member fn literal's OWN binder, and a requirement
        // signature's, sit closer in and are climbed first).
        let member_context = ast::WithGroup::cast(ancestor.clone());
        let list = if let Some(group) = &member_context {
            match member_owner_binder_list(group) {
                Some(list) => Some(list),
                None => {
                    let mut info = BinderInfo::default();
                    info.type_params.push("Self".to_owned());
                    return info;
                }
            }
        } else if let Some(fn_literal) = ast::FnLiteral::cast(ancestor.clone()) {
            fn_literal.generic_param_list()
        } else if let Some(fn_type) = ast::FnType::cast(ancestor.clone()) {
            match fn_type.generic_param_list() {
                Some(list) => Some(list),
                // A plain fn TYPE is transparent.
                None => continue,
            }
        } else if let Some(requires) = ast::RequiresDef::cast(ancestor.clone()) {
            match requires.generic_param_list() {
                Some(list) => Some(list),
                None => {
                    let mut info = BinderInfo::default();
                    info.type_params.push("Self".to_owned());
                    return info;
                }
            }
        } else if let Some(record) = ast::RecordExpr::cast(ancestor.clone()) {
            record.generic_param_list()
        } else if let Some(en) = ast::EnumExpr::cast(ancestor.clone()) {
            en.generic_param_list()
        } else {
            continue;
        };
        let Some(list) = list else {
            continue;
        };
        let mut info = BinderInfo::default();
        if member_context.is_some() || self_in_scope {
            info.type_params.push("Self".to_owned());
        }
        for param in list.params() {
            match param {
                ast::GenericParam::TypeParam(it) => {
                    if let Some(name) = it.name() {
                        info.type_params.push(name.text());
                    }
                }
                ast::GenericParam::ConstParam(it) => {
                    if let Some(name) = it.name() {
                        info.const_params.push((name.text(), it.ty()));
                    }
                }
                ast::GenericParam::RegionParam(it) => {
                    if let Some(name) = it.name() {
                        info.regions.push(name);
                    }
                }
            }
        }
        return info;
    }
    BinderInfo::default()
}

/// Whether `path_type` is the written form of a CONST argument (`N` in
/// `Buf::<N>` parses as a type arg): the owning mention's binder declares a
/// const param at its position. Such a node is judged by the owner's
/// argument checks, never as a type of its own.
fn in_const_arg_position(db: &dyn Db, file: SourceFile, path_type: &ast::PathType) -> bool {
    let Some(type_arg) = path_type.syntax().parent().and_then(ast::TypeArg::cast) else {
        return false;
    };
    let Some(list) = type_arg
        .syntax()
        .parent()
        .and_then(ast::GenericArgList::cast)
    else {
        return false;
    };
    let Some(index) = list.args().position(|arg| match &arg {
        ast::GenericArg::TypeArg(it) => it.syntax() == type_arg.syntax(),
        ast::GenericArg::RegionArg(_)
        | ast::GenericArg::ConstArg(_)
        | ast::GenericArg::NamedArg(_) => false,
    }) else {
        return false;
    };
    let Some(owner) = list.syntax().parent() else {
        return false;
    };
    // The owner is a PATH_TYPE or PATH_EXPR; its first NameRef is the base.
    let Some(base) = owner.children().find_map(ast::NameRef::cast) else {
        return false;
    };
    let name = base.text();
    let loc = match type_scope(db, file).resolve(&name) {
        Some(Resolution::TypeItem(loc)) => loc,
        _ => match file_scope(db, file).resolve(&name) {
            Some(Resolution::Item(loc)) => loc,
            _ => return false,
        },
    };
    item_data(db, loc.to_id(db))
        .as_ref()
        .and_then(|data| data.generics.get(index))
        .is_some_and(|param| matches!(param.kind, item_tree::GenericParamKind::Const(_)))
}

/// The annotation MIRROR of `ty::lower_apply`: every silent `Ty::Error`
/// (or `Error`-slotted argument) the eval-free lowering of a type-position
/// turbofish can produce gets its diagnostic here — same resolution order,
/// same argument judgement. Also handles a bare const-param name used as a
/// type (`len: N`).
#[allow(clippy::too_many_arguments)]
fn apply_position_diagnostics(
    db: &dyn Db,
    file: SourceFile,
    node: &syntax::SyntaxNode,
    name: &str,
    list: Option<&ast::GenericArgList>,
    binder: &BinderInfo,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let whole = node.text_range();
    let simple = |range: TextRange, message: String| Diagnostic {
        range,
        severity: Severity::Error,
        message,
        fix: None,
        related: Vec::new(),
    };
    if binder.names_type_param(name) {
        if list.is_some() {
            diagnostics.push(simple(whole, diag::takes_no_generic_args(name)));
        }
        return;
    }
    if binder.names_const_param(name) {
        diagnostics.push(simple(
            whole,
            format!("`{name}` is a const parameter, not a type"),
        ));
        return;
    }
    let target = match reject_ambiguous(type_scope(db, file).resolve(name), name) {
        Ok(Some(Resolution::TypeItem(loc))) => loc,
        Err(error) => {
            diagnostics.push(error.at(whole));
            return;
        }
        Ok(Some(_)) => return,
        Ok(None) => {
            if ty::builtin_type_by_name(name).is_some() {
                if list.is_some() {
                    diagnostics.push(simple(whole, diag::takes_no_generic_args(name)));
                }
                return;
            }
            if let Some(error) = type_position_error(db, file, name) {
                diagnostics.push(error.at(whole));
            }
            return;
        }
    };
    let generics = item_data(db, target.to_id(db))
        .as_ref()
        .map(|data| data.generics.clone())
        .unwrap_or_default();
    if generics.is_empty() {
        if list.is_some() {
            diagnostics.push(Diagnostic {
                range: whole,
                severity: Severity::Error,
                message: diag::takes_no_generic_args(name),
                fix: None,
                related: declared_here(db, &target),
            });
        }
        return;
    }
    let written: Vec<ast::GenericArg> = list.map(|l| l.args().collect()).unwrap_or_default();
    if written.len() != generics.len() {
        diagnostics.push(Diagnostic {
            range: whole,
            severity: Severity::Error,
            message: diag::generic_arg_count(name, generics.len(), written.len()),
            fix: None,
            related: declared_here(db, &target),
        });
        return;
    }
    for (param, arg) in generics.iter().zip(&written) {
        let arg_range = arg.syntax().text_range();
        match (&param.kind, arg) {
            // TR01's named arguments name a TRAIT's `Self`; nothing in an
            // annotation position takes one.
            (_, ast::GenericArg::NamedArg(named)) => {
                let arg_name = named.name_ref().map(|n| n.text()).unwrap_or_default();
                diagnostics.push(simple(arg_range, diag::named_arg_not_a_trait(&arg_name)));
            }
            // A region parameter on a TYPE declaration — reserved: variance
            // and well-formedness of region-carrying declarations are a
            // later arc's decisions. Reported at the argument so the
            // declaration's own reservation isn't repeated per mention.
            (item_tree::GenericParamKind::Region, _) => {
                diagnostics.push(simple(arg_range, diag::REGION_ON_TYPE_DECL.to_owned()));
            }
            // A region argument in a non-region slot.
            (_, ast::GenericArg::RegionArg(_)) => {
                diagnostics.push(simple(arg_range, diag::unexpected_region_arg(&param.name)));
            }
            // Nothing left to judge about a type argument AS A WHOLE.
            // Inner type args are PathTypes of their own and the pass
            // visits them independently; the one judgement that used to
            // live here was the retired data-side `forget` bound, which a
            // parameter no longer carries (T22). That deletion also
            // closes the annotation-position hole BY CONSTRUCTION: the
            // check that could be laundered by lowering an argument to
            // `{error}` no longer exists to be laundered.
            (item_tree::GenericParamKind::Type, ast::GenericArg::TypeArg(_)) => {}
            (item_tree::GenericParamKind::Type, ast::GenericArg::ConstArg(_)) => {
                diagnostics.push(simple(arg_range, diag::type_param_needs_type(&param.name)));
            }
            (item_tree::GenericParamKind::Const(declared), ast::GenericArg::ConstArg(arg)) => {
                if let Some(message) =
                    const_annotation_arg_error(db, file, &target, declared, arg, binder)
                {
                    diagnostics.push(simple(arg_range, message));
                }
            }
            (item_tree::GenericParamKind::Const(declared), ast::GenericArg::TypeArg(ty_arg)) => {
                match ty_arg.ty() {
                    // `_`: const args are never inferred (TR06).
                    Some(ast::Type::HoleType(_)) => {
                        diagnostics.push(simple(arg_range, diag::CONST_ARG_HOLE.to_owned()));
                    }
                    // A bare `N`: an in-scope const-param name.
                    Some(ast::Type::PathType(path))
                        if path.variant_name_ref().is_none()
                            && path.generic_arg_list().is_none()
                            && path
                                .name_ref()
                                .is_some_and(|n| binder.names_const_param(&n.text())) =>
                    {
                        let param_name = path.name_ref().expect("checked above").text();
                        if let Some(message) = const_param_agreement_error(
                            db,
                            file,
                            &target,
                            declared,
                            binder,
                            &param_name,
                        ) {
                            diagnostics.push(simple(arg_range, message));
                        }
                    }
                    _ => {
                        diagnostics.push(simple(
                            arg_range,
                            diag::const_param_needs_value(&param.name),
                        ));
                    }
                }
            }
        }
    }
}

/// Judge one `ConstArg` in annotation position against the const param's
/// declared type — mirroring `ty::lower_const_arg_ref` case by case:
/// literals type-check by their literal kind, `const N` must name an
/// in-scope const param of the same declared type, and blocks are outside
/// the annotation domain entirely (the firewall).
fn const_annotation_arg_error(
    db: &dyn Db,
    file: SourceFile,
    target: &ItemLoc,
    declared: &TypeRef,
    arg: &ast::ConstArg,
    binder: &BinderInfo,
) -> Option<String> {
    match arg.expr() {
        Some(ast::Expr::Literal(lit)) => {
            let found = match lit.kind()? {
                ast::LiteralKind::Int(token) => {
                    let Ok(value) = token.text().replace('_', "").parse::<u128>() else {
                        return Some(diag::INT_LITERAL_TOO_LARGE.to_owned());
                    };
                    // An integer literal type-checks against ANY declared
                    // integer type (literal typing is inferred, never
                    // defaulted) — but must fit its range.
                    let expected = ty::lower_decl_ty(db, target.file, declared);
                    return match expected {
                        Ty::Int(kind) => {
                            let fits = IntValue::from_literal(kind, value, false).is_some();
                            (!fits).then(|| format!("`{value}` does not fit in `{}`", kind.name()))
                        }
                        expected if expected.contains_error() => None,
                        expected => Some(format!(
                            "type mismatch: expected `{}`, found `{}`",
                            expected.display(),
                            Ty::UnresolvedNumber.display()
                        )),
                    };
                }
                ast::LiteralKind::Str(_) => Ty::Str,
                ast::LiteralKind::Bool(_) => Ty::Bool,
                ast::LiteralKind::Char(_) => Ty::Char,
            };
            let expected = ty::lower_decl_ty(db, target.file, declared);
            if expected.contains_error() || expected == found {
                return None;
            }
            let (expected, found) = ty::display_pair(db, &expected, &found);
            Some(format!(
                "type mismatch: expected `{expected}`, found `{found}`"
            ))
        }
        Some(ast::Expr::PathExpr(path)) => {
            let name = path.name_ref()?.text();
            if binder.names_const_param(&name) {
                const_param_agreement_error(db, file, target, declared, binder, &name)
            } else {
                Some(diag::TYPE_CONST_ARG_NOT_LITERAL.to_owned())
            }
        }
        Some(ast::Expr::ConstBlockExpr(_)) => Some(diag::CONST_BLOCK_TYPE_ARG.to_owned()),
        // Broken source: the parse errors cover it.
        None => None,
        Some(_) => Some(diag::TYPE_CONST_ARG_NOT_LITERAL.to_owned()),
    }
}

/// Judge an array type's length in annotation position (`[T; N]`) — the
/// array sibling of [`const_annotation_arg_error`], against the one
/// declared type a length can have: `usize`. Mirrors the silent
/// `ConstArgValue` cases of `ty`'s lowering case by case.
fn array_len_annotation_error(
    db: &dyn Db,
    file: SourceFile,
    len: &ast::ConstArg,
    binder: &BinderInfo,
) -> Option<String> {
    array_len_expr_error(db, file, len.expr(), binder)
}

/// The expression-shaped core of [`array_len_annotation_error`] — shared
/// with type declarations, where `[usize; N]` parses as an ARRAY_EXPR and
/// the length is a plain child expression.
fn array_len_expr_error(
    db: &dyn Db,
    file: SourceFile,
    len: Option<ast::Expr>,
    binder: &BinderInfo,
) -> Option<String> {
    match len {
        Some(ast::Expr::Literal(lit)) => {
            let found = match lit.kind()? {
                ast::LiteralKind::Int(token) => {
                    if token.text().replace('_', "").parse::<u128>().is_err() {
                        return Some(diag::INT_LITERAL_TOO_LARGE.to_owned());
                    }
                    return None;
                }
                ast::LiteralKind::Str(_) => Ty::Str,
                ast::LiteralKind::Bool(_) => Ty::Bool,
                ast::LiteralKind::Char(_) => Ty::Char,
            };
            Some(format!(
                "type mismatch: expected `usize`, found `{}`",
                found.display()
            ))
        }
        Some(ast::Expr::PathExpr(path)) => {
            let name = path.name_ref()?.text();
            if !binder.names_const_param(&name) {
                return Some(diag::TYPE_CONST_ARG_NOT_LITERAL.to_owned());
            }
            let own_declared = TypeRef::from_ast(binder.const_param_ty(&name)?.clone());
            let found = ty::lower_decl_ty(db, file, &own_declared);
            if found.contains_error() || found == Ty::Int(ty::IntKind::Usize) {
                return None;
            }
            Some(format!(
                "type mismatch: expected `usize`, found `{}`",
                found.display()
            ))
        }
        Some(ast::Expr::ConstBlockExpr(_)) => Some(diag::CONST_BLOCK_TYPE_ARG.to_owned()),
        // Broken source: the parse errors cover it.
        None => None,
        Some(_) => Some(diag::TYPE_CONST_ARG_NOT_LITERAL.to_owned()),
    }
}

/// `Buf::<N>` forwarding the enclosing binder's const param `N`: the two
/// declared types must agree — there is no subtyping (or conversion) in
/// the const-arg domain either.
fn const_param_agreement_error(
    db: &dyn Db,
    file: SourceFile,
    target: &ItemLoc,
    declared: &TypeRef,
    binder: &BinderInfo,
    param_name: &str,
) -> Option<String> {
    let expected = ty::lower_decl_ty(db, target.file, declared);
    let own_declared = TypeRef::from_ast(binder.const_param_ty(param_name)?.clone());
    let found = ty::lower_decl_ty(db, file, &own_declared);
    if expected.contains_error() || found.contains_error() || expected == found {
        return None;
    }
    let (expected, found) = ty::display_pair(db, &expected, &found);
    Some(format!(
        "type mismatch: expected `{expected}`, found `{found}`"
    ))
}

/// `resolution` of `name` where a type, bound or impl head spells it. An
/// ambiguous name names nothing there: an error at every spelling, as well as
/// at the definitions, so a declaration spelling it traps where it is named.
fn reject_ambiguous(
    resolution: Option<Resolution>,
    name: &str,
) -> Result<Option<Resolution>, NameError> {
    match resolution {
        Some(Resolution::Ambiguous(_)) => Err(NameError::new(diag::defined_multiple_times(name))),
        resolution => Ok(resolution),
    }
}

fn type_position_error(db: &dyn Db, file: SourceFile, name: &str) -> Option<NameError> {
    match reject_ambiguous(type_scope(db, file).resolve(name), name) {
        Err(error) => Some(error),
        Ok(Some(_)) => None,
        Ok(None) => {
            if ty::builtin_type_by_name(name).is_some() {
                return None;
            }
            match file_scope(db, file).resolve(name) {
                // Traits are bounds, not types (TR05): the precise story.
                Some(Resolution::TraitItem(_)) => Some(NameError::new(format!(
                    "`{name}` is a trait; traits are bounds, not types — \
                     did you mean a bounded generic param (`T: {name}`)?"
                ))),
                // Also covers value-item duplicates: whichever way the
                // ambiguity resolves, it is not a type.
                Some(_) => Some(NameError::new(format!("`{name}` is not a type"))),
                None => {
                    let message = format!("unknown type `{name}`");
                    Some(NameError::unknown(db, file, name, message, is_type))
                }
            }
        }
    }
}

/// The error for `Enum::Variant` in *type* position. A variant is a value
/// whose type is its enum, never a type of its own, so annotation lowering
/// makes every such path a silent `Ty::Error` and this always names why
/// (the same mirror contract as [`type_position_error`]): a real variant
/// points at its enum, anything else says what is wrong with the path. An
/// unknown or ambiguous base is covered by [`type_position_error`]-style
/// reporting here too, so a two-segment path never needs a second pass
/// over its first segment. A real variant comes with a fix that drops the
/// `::Variant` segment.
fn variant_position_error(
    db: &dyn Db,
    file: SourceFile,
    path_type: &ast::PathType,
    base: &str,
    variant_ref: &ast::NameRef,
) -> Option<NameError> {
    let variant = &variant_ref.text();
    let message = |message: String| Some(NameError::new(message));
    match reject_ambiguous(type_scope(db, file).resolve(base), base) {
        Err(error) => Some(error),
        Ok(Some(Resolution::TypeItem(loc))) => {
            let item = loc.to_id(db);
            match ty::enum_variants(db, item) {
                Some(variants) => {
                    if variant.is_empty() {
                        // `Shape::` — the parse error covers it.
                        return None;
                    }
                    if variants.iter().any(|(name, _)| name == variant) {
                        let fix = path_type.name_ref().map(|base_ref| syntax::Fix {
                            label: format!("Use `{base}`"),
                            edits: vec![syntax::TextEdit {
                                range: TextRange::new(
                                    base_ref.syntax().text_range().end(),
                                    variant_ref.syntax().text_range().end(),
                                ),
                                insert: String::new(),
                            }],
                            new_files: Vec::new(),
                        });
                        Some(NameError {
                            message: format!(
                                "`{base}::{variant}` is a variant, not a type; use `{base}`"
                            ),
                            fix,
                            related: Vec::new(),
                        })
                    } else {
                        message(format!(
                            "`{}` has no variant `{variant}`",
                            loc.display_name()
                        ))
                    }
                }
                None => {
                    if matches!(type_decl(db, item), Some(TypeDeclData::Struct { .. })) {
                        message(format!(
                            "`{}` has no variants (it is a `struct` type)",
                            loc.display_name()
                        ))
                    } else {
                        // A broken declaration carries its own diagnostics.
                        None
                    }
                }
            }
        }
        Ok(Some(_)) => None,
        Ok(None) => {
            if ty::builtin_type_by_name(base).is_some() {
                return message(format!("`{base}` has no variants (it is a builtin type)"));
            }
            // Reuse the single-segment wording for a base that is no type
            // at all ("unknown type" / "is not a type").
            type_position_error(db, file, base)
        }
    }
}

/// Check the variant payloads of an `enum` literal used as a type
/// declaration: payload positions are real type syntax, so unknown names
/// are covered by the file-wide `PathType` pass — but a payload written
/// with a hole (`_`, or an `fn` type without a return) would silently
/// lower to an erased inference variable ([`ty::enum_variants`] erases it
/// to `Ty::Error`); this is that error's diagnostic.
fn enum_decl_payload_diagnostics(en: &ast::EnumExpr, diagnostics: &mut Vec<Diagnostic>) {
    for variant in en.variants() {
        for payload in variant.payload_types() {
            if TypeRef::from_ast(payload.clone()).is_fully_typed() {
                continue;
            }
            diagnostics.push(Diagnostic {
                range: payload.syntax().text_range(),
                severity: Severity::Error,
                message: "a variant payload must be a fully written type; \
                          a declaration has nothing to infer `_` from"
                    .to_owned(),
                fix: None,
                related: Vec::new(),
            });
        }
    }
}

/// Check the fields of a `struct` literal used as a type declaration:
/// each field must declare a fully written type (`name: Type`) and no
/// value — the field types are real type syntax now (equals-defines
/// respell), so name resolution, arity and turbofish problems inside them
/// are the ordinary annotation mirror's business; only the field-shape
/// rules live here.
fn type_decl_field_diagnostics(record: &ast::RecordExpr, diagnostics: &mut Vec<Diagnostic>) {
    for field in record.fields() {
        let Some(name_ref) = field.name_ref() else {
            // No field name: broken source, the parse error covers it.
            continue;
        };
        if let Some(eq) = field.eq_token() {
            let end = field
                .expr()
                .map(|value| value.syntax().text_range().end())
                .unwrap_or_else(|| eq.text_range().end());
            diagnostics.push(simple_error(
                TextRange::new(eq.text_range().start(), end),
                "a `type` declaration's field declares a type, not a value".to_owned(),
            ));
        }
        match field.ty() {
            // Shorthand, or the retired `name: value` spelling (its parse
            // error already told the respell story — don't pile on).
            None => {
                if field.colon_token().is_none() {
                    diagnostics.push(simple_error(
                        field.syntax().text_range(),
                        format!(
                            "expected a type for field `{}`: `name: Type`",
                            name_ref.text()
                        ),
                    ));
                }
            }
            Some(ty) => {
                if !TypeRef::from_ast(ty.clone()).is_fully_typed() {
                    diagnostics.push(simple_error(
                        ty.syntax().text_range(),
                        "a field's type must be a fully written type; \
                         a declaration has nothing to infer `_` from"
                            .to_owned(),
                    ));
                }
            }
        }
    }
}

fn simple_error(range: TextRange, message: String) -> Diagnostic {
    Diagnostic {
        range,
        severity: Severity::Error,
        message,
        fix: None,
        related: Vec::new(),
    }
}

/// What a bound's bare name means when it spells one of the language's
/// CAPABILITIES (`syntax::CAPABILITIES`) rather than a trait.
enum CapabilityBound {
    /// Not a capability name — an ordinary trait bound, resolved as one.
    NotOne,
    /// `T: forget` — the one capability a body can require of its caller,
    /// and the whole of the generic side of the linearity story (TR11).
    Forget,
    /// A capability name that cannot be required, with the reason.
    Refused(String),
}

/// Read a bare bound name against the capability vocabulary. Deliberately
/// scope-free, because the table is: capability names are the language's
/// own, so a file that happens to declare a `trait forget` does not change
/// what `T: forget` asks for.
fn capability_bound(name: &str) -> CapabilityBound {
    let Some(capability) = syntax::capability_named(name) else {
        return CapabilityBound::NotOne;
    };
    if capability.bound {
        return CapabilityBound::Forget;
    }
    // Only `move` reaches this: asking for it asks for nothing, since every
    // value can be moved — which is exactly what an unbounded parameter may
    // already do.
    if capability.live {
        return CapabilityBound::Refused(
            "every value can be moved, so `move` is not worth requiring; \
             an unbounded parameter can already be moved, returned and passed on"
                .to_owned(),
        );
    }
    CapabilityBound::Refused(format!(
        "the `{name}` capability does not exist yet; \
         `forget` is the only one a body can require"
    ))
}

/// Where a region is written, which decides whether `@_` may stand for it.
/// An item's signature regions are binder parameters; a body's, and a
/// nested literal's (nothing outside the body can call it), are inferred.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RegionPosition {
    /// A body, or a nested literal's signature.
    Body,
    /// A fn signature: an item's, or a fn type's parameters and return.
    Signature,
    /// A `static`/`const` item's `: Type` annotation.
    ItemType,
    /// A `type` item's declared value, such as a field type.
    TypeDeclaration,
}

/// Where the region written at `node` sits.
fn region_position(node: &syntax::SyntaxNode) -> RegionPosition {
    use syntax::SyntaxKind::*;
    let mut in_param_or_ret = false;
    let mut below: Option<syntax::SyntaxNode> = None;
    for ancestor in node.ancestors() {
        match ancestor.kind() {
            PARAM | RET_TYPE => in_param_or_ret = true,
            FN_LITERAL if in_param_or_ret && is_item_initializer(&ancestor) => {
                return RegionPosition::Signature;
            }
            FN_LITERAL | BLOCK_EXPR => return RegionPosition::Body,
            // Stop at a fn type or a `with`/`requires` member: a `type`
            // item above does not declare their types. A fn type's parameters
            // and return are a signature, though only a member's has a
            // binder.
            FN_TYPE | WITH_GROUP | REQUIRES_DEF => break,
            STATIC_ITEM
                if ast::StaticItem::cast(ancestor.clone())
                    .and_then(|item| item.ty())
                    .is_some_and(|ty| below.as_ref() == Some(ty.syntax())) =>
            {
                // TODO(#207): no region can be written here.
                return RegionPosition::ItemType;
            }
            TYPE_ITEM => return RegionPosition::TypeDeclaration,
            _ => {}
        }
        below = Some(ancestor);
    }
    if in_param_or_ret {
        RegionPosition::Signature
    } else {
        RegionPosition::Body
    }
}

/// The binder a region named in the signature at `node` can be declared
/// in: an item's fn literal, or a colon-declared member's fn type (no other
/// fn type has a binder). `None` in a body or a type declaration. The
/// `bool` says the type is in that signature's return type.
fn region_owner(node: &syntax::SyntaxNode) -> Option<(syntax::SyntaxNode, bool)> {
    use syntax::SyntaxKind::*;
    let mut in_return = None;
    let mut below = None;
    for ancestor in node.ancestors() {
        match ancestor.kind() {
            PARAM | RET_TYPE => in_return = Some(ancestor.kind() == RET_TYPE),
            FN_TYPE if ancestor.parent().is_some_and(|p| p.kind() == MEMBER) => {
                return in_return.map(|in_return| (ancestor, in_return));
            }
            FN_LITERAL => {
                let via_signature = matches!(below, Some(PARAM_LIST | RET_TYPE));
                return in_return
                    .filter(|_| via_signature && is_item_initializer(&ancestor))
                    .map(|in_return| (ancestor, in_return));
            }
            BLOCK_EXPR | WITH_GROUP | REQUIRES_DEF | RECORD_EXPR | ENUM_EXPR => return None,
            _ => {}
        }
        below = Some(ancestor.kind());
    }
    None
}

/// The expression shapes `grammar::expr_bp`'s loop builds by CONTINUING an
/// already-parsed expression: the one that was there becomes the new node's
/// leading operand. Exactly the set whose first token can be the `}` of the
/// statement a reader thought had ended.
fn continues_a_leading_operand(kind: syntax::SyntaxKind) -> bool {
    use syntax::SyntaxKind::*;
    matches!(
        kind,
        BIN_EXPR | CALL_EXPR | INDEX_EXPR | FIELD_EXPR | DEREF_EXPR | ADDR_OF_EXPR | BORROW_EXPR
    )
}

/// If `node` continues a block-tailed operand across a line break: the `}`
/// that ended the operand, the token that continued it, and the separator
/// that would have split the two (see [`continuation_split_point`]).
///
/// The trivia is what is being asked about, so the scan walks TOKENS: any
/// newline between the `}` and the continuation counts, whether it is in
/// whitespace or inside a comment — `{ 3 } /* two
/// lines */ - 2` reads as two statements just as strongly as a bare line
/// break does, and block comments nest and span lines.
fn cross_line_block_tail(
    node: &syntax::SyntaxNode,
) -> Option<(syntax::SyntaxToken, syntax::SyntaxToken, SplitPoint)> {
    if !continues_a_leading_operand(node.kind()) {
        return None;
    }
    // The LEADING operand, not any operand: `1 + if c { }` is continued by
    // nothing, and the prefix spellings `&raw x` / `&mut x` share their node
    // kinds with the postfix ones. Both are told apart by where the operand
    // starts — a leading one starts where its parent does.
    let operand = node.first_child()?;
    if operand.text_range().start() != node.text_range().start() {
        return None;
    }
    let brace = operand.last_token()?;
    if brace.kind() != syntax::SyntaxKind::R_BRACE {
        return None;
    }
    let split = continuation_split_point(node)?;
    let mut crossed_a_line = false;
    let mut next = brace.next_token();
    let op = loop {
        let token = next?;
        if !token.kind().is_trivia() {
            break token;
        }
        crossed_a_line |= token.text().contains('\n');
        next = token.next_token();
    };
    crossed_a_line.then_some((brace, op, split))
}

/// What the next line looked like it was starting — everything the lint has
/// to say differently between the two positions hangs off this.
///
/// An ENUM rather than a pair of strings, because nothing ties a separator
/// to the thing it separates: `SplitPoint { separator: ";", started: "arm" }`
/// would be constructible, and it is precisely the wrong answer (a `;`
/// between match arms is a parse error). One value, three questions, no way
/// to disagree with itself — and a third position, if one is ever added, has
/// to answer all three.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SplitPoint {
    /// An expression statement, or a block's tail.
    Statement,
    /// A match arm.
    Arm,
}

impl SplitPoint {
    /// The separator that would have ended the first one.
    pub(crate) fn separator(self) -> &'static str {
        match self {
            SplitPoint::Statement => ";",
            SplitPoint::Arm => ",",
        }
    }

    /// The noun for what the next line looked like it was starting.
    pub(crate) fn started(self) -> &'static str {
        match self {
            SplitPoint::Statement => "statement",
            SplitPoint::Arm => "arm",
        }
    }

    /// Whether `continuation` could BEGIN one of these — the gate on
    /// offering the split as a machine-applicable fix.
    ///
    /// The warning is always right that the two readings exist; the FIX is
    /// only right when the split reading is a program. Most continuation
    /// tokens cannot start anything: inserting the separator before a `*`
    /// or a `.` turns a compiling file into a parse error, which is the
    /// same objection this type already answers for `;`-between-arms — so
    /// it is answered the same way, once, here.
    ///
    /// Statement position admits exactly the design's named price list:
    /// `-` (negation), `(` (a parenthesized expression), `[` (an array
    /// literal). Arm position admits one continuation, and only in one
    /// shape: `-` begins a negative integer literal pattern, so the split
    /// is a program exactly when the line reads `- <integer> =>`. Any
    /// other arm firing (`- 1,`, `* 2`) is a deliberate multi-line body,
    /// and the message's affirm route is the only honest answer there.
    pub(crate) fn could_begin_one(self, continuation: &syntax::SyntaxToken) -> bool {
        use syntax::SyntaxKind::*;
        match self {
            SplitPoint::Statement => matches!(continuation.kind(), MINUS | L_PAREN | L_BRACKET),
            SplitPoint::Arm => {
                let mut after =
                    std::iter::successors(continuation.next_token(), |token| token.next_token())
                        .filter(|token| !token.kind().is_trivia())
                        .map(|token| token.kind());
                continuation.kind() == MINUS
                    && after.next().is_some_and(syntax::sign_begins_literal_pat)
                    // A literal pattern is one token (`grammar::literal_pat`),
                    // so `=>` follows directly; guards or or-patterns would
                    // change that.
                    && after.next() == Some(FAT_ARROW)
            }
        }
    }
}

/// Where a continued expression sits, when that is somewhere a SEPARATOR
/// could have ended it instead: an expression statement, a block's tail, or
/// a match arm. That is the whole scope of the ambiguity — a place where the
/// reader can believe the `}` finished something and the next line started
/// something else.
///
/// A match arm is here because the identical trap lives there one level
/// over: `match n { _ => { 1 }` newline `- 1, }` is ONE arm whose body is
/// `{ 1 } - 1`, not an arm and a stray `- 1`, and the `,` that would have
/// split them is exactly the `;`'s counterpart. (A `- 1 =>` line, though,
/// really is the next arm: a negative literal pattern.) The item and member
/// levels are deliberately NOT here, each for its own reason: what can
/// follow an item value is another item, and every item starts with a
/// keyword; what can follow a member's value is another member's NAME (or a
/// reserved `type`/`const` member's keyword), the impl's `}`, and after
/// that the group's next element head — `impl`, `unsafe` or `for` — or the
/// group's own `}`. None of them is a continuation token, so no reader
/// there can be misled.
///
/// In a value position (`let x = if c { }` newline `- 1;`) the continuation
/// is the only reading there is, and an operator-led continuation line is
/// ordinary formatting — `None`. Climbs through further continuations first,
/// so a chain (`if c { }` newline `- 1 - 2`) asks the question once, about
/// the whole chain.
fn continuation_split_point(node: &syntax::SyntaxNode) -> Option<SplitPoint> {
    let mut outermost = node.clone();
    while let Some(parent) = outermost.parent() {
        if continues_a_leading_operand(parent.kind())
            && parent.text_range().start() == outermost.text_range().start()
        {
            outermost = parent;
            continue;
        }
        return match parent.kind() {
            syntax::SyntaxKind::EXPR_STMT | syntax::SyntaxKind::BLOCK_EXPR => {
                Some(SplitPoint::Statement)
            }
            syntax::SyntaxKind::MATCH_ARM => Some(SplitPoint::Arm),
            _ => None,
        };
    }
    None
}

/// Whether this fn literal IS an item's (or member's) value — the thing
/// that makes its parameter list a published contract rather than a
/// body-local detail.
fn is_item_initializer(fn_literal: &syntax::SyntaxNode) -> bool {
    fn_literal.parent().is_some_and(|parent| {
        matches!(
            parent.kind(),
            syntax::SyntaxKind::STATIC_ITEM
                | syntax::SyntaxKind::TYPE_ITEM
                | syntax::SyntaxKind::MEMBER
        )
    })
}

/// Whether a region binder belongs to a `struct`/`enum` literal — i.e. to a
/// TYPE declaration rather than to a function.
fn region_param_on_type_declaration(node: &syntax::SyntaxNode) -> bool {
    node.ancestors()
        .find_map(|ancestor| match ancestor.kind() {
            syntax::SyntaxKind::RECORD_EXPR | syntax::SyntaxKind::ENUM_EXPR => Some(true),
            syntax::SyntaxKind::FN_LITERAL
            | syntax::SyntaxKind::FN_TYPE
            | syntax::SyntaxKind::WITH_GROUP
            | syntax::SyntaxKind::REQUIRES_DEF => Some(false),
            _ => None,
        })
        .unwrap_or(false)
}

/// A fn bound's fn type spelled as the bound is written: `fn(usize) ->
/// usize` reads `Fn(usize) -> usize`.
fn fn_bound_display(ty: &Ty) -> String {
    let shown = ty.display().to_string();
    if let Some(rest) = shown.strip_prefix("unsafe fn") {
        format!("unsafe {}{rest}", syntax::FN_BOUND_NAME)
    } else if let Some(rest) = shown.strip_prefix("fn") {
        format!("{}{rest}", syntax::FN_BOUND_NAME)
    } else {
        shown
    }
}

/// Why a fn bound (`F: Fn(usize) -> ()`, #223) is refused, if it is.
/// `nth` counts the fn bounds on its parameter so far, this one included.
fn fn_bound_refusal(fn_bound: &ast::FnBound, nth: usize) -> Option<Diagnostic> {
    let range = fn_bound.syntax().text_range();
    if nth > 1 {
        return Some(simple_error(
            range,
            "a parameter takes at most one fn bound: a value is called one way".to_owned(),
        ));
    }
    // An omitted return is not inferred: `-> ()` is written, like every
    // other type in the bound.
    if fn_bound.ret_type().is_none() {
        let params_end = fn_bound
            .syntax()
            .children()
            .find(|node| ast::ParamList::can_cast(node.kind()))
            .map(|list| list.text_range().end());
        return Some(Diagnostic {
            fix: params_end.map(|end| syntax::Fix {
                label: "Write `-> ()`".to_owned(),
                new_files: Vec::new(),
                edits: vec![syntax::TextEdit {
                    range: TextRange::empty(end),
                    insert: " -> ()".to_owned(),
                }],
            }),
            ..simple_error(
                range,
                "a fn bound writes its return type: `-> ()` for none".to_owned(),
            )
        });
    }
    // TODO(#144): a hole in a bound waits for generic signatures
    // with holes, which fill it from the body.
    if !TypeRef::from_ast(ast::Type::FnBound(fn_bound.clone())).is_fully_typed() {
        return Some(simple_error(
            range,
            "a fn bound writes every type: a hole in a bound is not supported yet".to_owned(),
        ));
    }
    // TODO(#223): a borrow in a fn bound needs the call site's
    // region substitution carried into the bound.
    let mut nodes = fn_bound.syntax().descendants();
    if nodes.any(|node| ast::BorrowType::can_cast(node.kind())) {
        return Some(simple_error(
            range,
            "a fn bound that mentions a borrow is not supported yet".to_owned(),
        ));
    }
    None
}
