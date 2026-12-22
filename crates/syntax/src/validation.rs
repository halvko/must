//! Checks for trees the grammar deliberately over-accepts.
//!
//! Parsing a superset keeps the user's intent in the tree (so inference,
//! hover and friends work on broken code) and gives errors found here
//! exactly the information a quick fix needs.

use crate::ast::{self, AstNode};
use crate::{
    BRACE_RULE, Fix, SyntaxElement, SyntaxError, SyntaxKind, SyntaxNode, SyntaxToken, TextEdit,
};
use text_size::TextRange;

pub(crate) fn validate(root: &SyntaxNode) -> Vec<SyntaxError> {
    let mut errors = Vec::new();
    for node in root.descendants() {
        if let Some(fn_literal) = ast::FnLiteral::cast(node.clone()) {
            if let Some(body) = fn_literal.body() {
                // The parser reports "expected `{`" itself when the body is
                // absent entirely.
                require_block(&body, BRACE_RULE, &mut errors);
            }
            reject_nested_generic_binder(&fn_literal, &mut errors);
        } else if let Some(if_expr) = ast::IfExpr::cast(node.clone()) {
            if let Some(then) = if_expr.then_branch() {
                require_block(&then, "`if` branches are blocks", &mut errors);
            }
            // `else if` chains: the nested IfExpr validates itself.
            if let Some(els) = if_expr.else_branch()
                && !matches!(els, ast::Expr::IfExpr(_))
            {
                require_block(&els, "`else` branches are blocks", &mut errors);
            }
        } else if let Some(loop_expr) = ast::LoopExpr::cast(node.clone()) {
            // Same superset as `if` branches: any expression parses as the
            // body, only blocks are legal.
            if let Some(body) = loop_expr.body() {
                require_block(&body, "`loop` bodies are blocks", &mut errors);
            }
        } else if let Some(assign) = ast::AssignStmt::cast(node.clone()) {
            if let Some(lhs) = assign.lhs() {
                require_variable_target(&lhs, &mut errors);
            }
        } else if let Some(let_stmt) = ast::LetStmt::cast(node.clone()) {
            require_mut_names_a_binding(let_stmt.mut_token(), let_stmt.pat(), &mut errors);
            validate_deferred_let(&let_stmt, &mut errors);
        } else if let Some(record_ty) = ast::RecordType::cast(node.clone()) {
            let names = record_ty.fields().filter_map(|f| f.name()?.ident_token());
            report_duplicate_fields(names, &mut errors);
            reject_open_record(record_ty.dot3_token(), &mut errors);
            for field in record_ty.fields() {
                reject_pub_field(field.pub_token(), &mut errors);
                reject_shared_mut_field(field.shared_mut(), &mut errors);
            }
        } else if let Some(record_expr) = ast::RecordExpr::cast(node.clone()) {
            let names = record_expr
                .fields()
                .filter_map(|f| f.name_ref()?.ident_token());
            report_duplicate_fields(names, &mut errors);
            reject_open_record(record_expr.dot3_token(), &mut errors);
            reject_stray_type_binder(
                record_expr.generic_param_list(),
                record_expr.syntax(),
                &mut errors,
            );
            // A CONSTRUCTION literal (any record expr that is not a `type`
            // declaration's RHS) must define every field: an annotation
            // with no value has nothing to construct from. Type-decl RHS
            // fields are the opposite (annotation-only) — hir judges those,
            // and any `x: other`-shaped field, which may be a value.
            let is_type_decl_rhs = record_expr.is_type_decl_shape();
            for field in record_expr.fields() {
                reject_pub_field(field.pub_token(), &mut errors);
                if !is_type_decl_rhs {
                    reject_shared_mut_field(field.shared_mut(), &mut errors);
                }
                if !is_type_decl_rhs
                    && field.ty().is_some()
                    && field.eq_token().is_none()
                    && field.expr().is_none()
                    && field.deciding_name().is_none()
                {
                    errors.push(SyntaxError {
                        message: crate::FIELD_TYPE_NO_VALUE.to_owned(),
                        range: field.syntax().text_range(),
                        fix: None,
                    });
                }
            }
        } else if let Some(fn_type) = ast::FnType::cast(node.clone()) {
            validate_fn_type(&fn_type, &mut errors);
        } else if let Some(head) = ast::ItemHead::cast(node.clone()) {
            validate_item_head(&head, &mut errors);
        } else if let Some(static_item) = ast::StaticItem::cast(node.clone()) {
            reject_unmarked_vouch(&static_item, &mut errors);
            validate_extern_static(&static_item, &mut errors);
            validate_export_static(&static_item, &mut errors);
        } else if let Some(type_item) = ast::TypeItem::cast(node.clone()) {
            reject_markers(type_item.head(), &mut errors);
            reject_type_item_annotation(&type_item, &mut errors);
        } else if let Some(trait_item) = ast::TraitItem::cast(node.clone()) {
            reject_markers(trait_item.head(), &mut errors);
            validate_trait_item(&trait_item, &mut errors);
        } else if let Some(type_param) = ast::TypeParam::cast(node.clone()) {
            validate_type_param_bounds(&type_param, &mut errors);
        } else if let Some(params) = ast::GenericParamList::cast(node.clone()) {
            require_regions_first(&params, &mut errors);
        } else if let Some(enum_expr) = ast::EnumExpr::cast(node.clone()) {
            let names = enum_expr.variants().filter_map(|v| v.name()?.ident_token());
            report_duplicates(names, "variant", &mut errors);
            require_enum_declares_a_type(&enum_expr, &mut errors);
            reject_stray_type_binder(
                enum_expr.generic_param_list(),
                enum_expr.syntax(),
                &mut errors,
            );
        } else if let Some(layout) = ast::LayoutClause::cast(node.clone()) {
            validate_layout_clause(&layout, &mut errors);
        } else if let Some(literal_pat) = ast::LiteralPat::cast(node.clone()) {
            reject_reserved_literal_pat(&literal_pat, &mut errors);
        } else if let Some(record_pat) = ast::RecordPat::cast(node.clone()) {
            let names = record_pat
                .fields()
                .filter_map(|f| f.field_name()?.ident_token());
            report_duplicate_fields(names, &mut errors);
            for field in record_pat.fields() {
                reject_mut_on_field_with_pattern(&field, &mut errors);
            }
        } else if let Some(bind_pat) = ast::BindPat::cast(node.clone()) {
            let mut_token = bind_pat.mut_token();
            require_mut_names_a_binding(mut_token, Some(ast::Pat::BindPat(bind_pat)), &mut errors);
        } else if let Some(param) = ast::Param::cast(node.clone()) {
            require_mut_names_a_binding(param.mut_token(), param.pat(), &mut errors);
        } else if let Some(unsafe_block) = ast::UnsafeBlockExpr::cast(node.clone()) {
            // Reserved: an `unsafe fn` LITERAL parses whole so validation
            // can refuse it by name. The `unsafe fn(...)` TYPE is live; a
            // marker on the literal would declare nothing the value's type
            // does not already say, so the spelling stays undecided. Any
            // other non-block body gets the ordinary wrap-in-braces
            // treatment. The parser reports the missing-body case itself.
            match unsafe_block.expr() {
                Some(ast::Expr::FnLiteral(fn_lit)) => errors.push(SyntaxError {
                    message: "an `unsafe fn` literal is not supported yet; the \
                              `unsafe fn(...)` type is live, so annotate the value \
                              and write a plain `fn`"
                        .to_owned(),
                    range: fn_lit.syntax().text_range(),
                    fix: None,
                }),
                Some(body) => require_block(&body, "`unsafe` blocks", &mut errors),
                None => {}
            }
        } else if let Some(group) = ast::WithGroup::cast(node.clone()) {
            validate_with_group(&group, &mut errors);
        } else if let Some(only) = ast::OnlyClause::cast(node.clone()) {
            validate_only_clause(&only, &mut errors);
        } else if let Some(element) = ast::Element::cast(node.clone())
            && let Some(owner) = node.parent().filter(|p| ast::Item::can_cast(p.kind()))
        {
            reject_element_outside_group(&element, &owner, &mut errors);
        } else if let Some(unsafe_element) = ast::UnsafeElement::cast(node.clone()) {
            // Reserved (TR01): the `unsafe` modifier head — `unsafe impl
            // send;` markers and `unsafe { ... }` element groups.
            if let Some(token) = unsafe_element.unsafe_token() {
                errors.push(SyntaxError {
                    message: "`unsafe` impl elements are not supported yet".to_owned(),
                    range: token.text_range(),
                    fix: None,
                });
            }
        } else if let Some(for_element) = ast::ForElement::cast(node.clone()) {
            // Reserved (TR01): covered impls (`for Box::<Self> impl ...`),
            // the anchor home.
            if let Some(token) = for_element.for_token() {
                errors.push(SyntaxError {
                    message: "`for` (covered) impl elements are not supported yet".to_owned(),
                    range: token.text_range(),
                    fix: None,
                });
            }
        } else if let Some(impl_element) = ast::ImplElement::cast(node.clone()) {
            validate_impl_element(&impl_element, &mut errors);
        } else if let Some(member) = ast::Member::cast(node.clone()) {
            validate_member(&member, &mut errors);
        } else if let Some(path_type) = ast::PathType::cast(node.clone()) {
            reject_bare_angle_generic_args(
                path_type.name_ref(),
                path_type.generic_arg_list(),
                &mut errors,
            );
        } else if let Some(path_expr) = ast::PathExpr::cast(node.clone()) {
            reject_bare_angle_generic_args(
                path_expr.name_ref(),
                path_expr.generic_arg_list(),
                &mut errors,
            );
        } else if let Some(borrow_expr) = ast::BorrowExpr::cast(node.clone()) {
            // `x.&` / `x.&mut` — the postfix SAFE borrow, dual of `.*`, which
            // hir owns from here (region kinds, reborrow, exclusivity) — and
            // its RETIRED prefix spelling `&x` / `&mut x`, superset-parsed
            // into this same node (see `grammar::prefix_borrow_expr`); told
            // apart by the missing `DOT`. `x.&raw` stays a distinct node
            // (`AddrOfExpr`) and never lands here.
            reject_prefix_borrow_expr(&borrow_expr, &mut errors);
            reject_region_arg_on_borrow_expr(&borrow_expr, &mut errors);
        } else if let Some(borrow_type) = ast::BorrowType::cast(node.clone()) {
            // `T.&::<@a>` / `T.&mut::<@a>` and the RETIRED prefix spellings
            // `&T` / `&mut T` — mirror of the expression-side split above
            // (see `grammar::type_core`'s AMP arm). `T.&raw` stays a distinct
            // node (`RawPtrType`).
            reject_prefix_borrow_type(&borrow_type, &mut errors);
        }
    }
    errors
}

/// The semantically-supported member contexts: inherent members
/// (`impl Self { ... }` in a type's plain group) and trait-impl
/// members — a bare-name-headed impl element in a plain group of a
/// NON-generic `type` declaration (type-side home) or of a `trait`
/// declaration (trait-side home). Everything outside these contexts is
/// covered by its own single "not supported yet" reservation, so
/// member-level checks stay quiet there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberContext {
    /// `impl Self { ... }` on a `type` declaration.
    Inherent,
    /// `impl Trait { ... }` on a type / `impl Type { ... }` on a trait.
    TraitImpl,
}

/// The semantic member context enclosing `node`, or `None` in reserved
/// territory (modifier heads, non-plain groups, generic-owner trait
/// impls, requirement bodies — a requirement member is not an impl
/// member).
pub fn semantic_member_context(node: &SyntaxNode) -> Option<MemberContext> {
    let impl_element = node.ancestors().find_map(ast::ImplElement::cast)?;
    let bare_head = impl_element_bare_head(&impl_element).is_some();
    match impl_element_home(&impl_element)? {
        ImplHome::Type { .. } if impl_element.is_self_head() => Some(MemberContext::Inherent),
        // Trait impls on a GENERIC type are reserved (generic-type
        // impls); the element carries the reservation.
        ImplHome::Type { generic } => (bare_head && !generic).then_some(MemberContext::TraitImpl),
        ImplHome::Trait => bare_head.then_some(MemberContext::TraitImpl),
    }
}

/// The declaration whose plain `with` group holds an `impl` element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImplHome {
    /// A `type`: `impl Self` (inherent) or `impl Trait`, the trait form
    /// reserved when the type is `generic`.
    Type { generic: bool },
    /// A non-generic `trait`: `impl Type`, naming the implementer.
    Trait,
}

/// Where `impl_element` sits, or `None` when its group has binders or
/// clauses, or its owner is a generic trait or not a `type`/`trait`.
pub fn impl_element_home(impl_element: &ast::ImplElement) -> Option<ImplHome> {
    with_group_home(
        &impl_element
            .syntax()
            .parent()
            .and_then(ast::WithGroup::cast)?,
    )
}

/// Where an `impl` element of `group` would sit; `None` as for [`impl_element_home`].
pub fn with_group_home(group: &ast::WithGroup) -> Option<ImplHome> {
    let group = Some(group).filter(|group| group.is_plain())?;
    item_impl_home(&ast::Item::cast(group.syntax().parent()?)?)
}

/// Where an `impl` element of a plain `with` group on `item` would sit; `None` for a generic
/// trait or an item that is neither a `type` nor a `trait`.
pub fn item_impl_home(item: &ast::Item) -> Option<ImplHome> {
    match item {
        ast::Item::TypeItem(item) => Some(ImplHome::Type {
            generic: item.body().is_some_and(|body| match body {
                ast::Expr::RecordExpr(record) => record.generic_param_list().is_some(),
                ast::Expr::EnumExpr(en) => en.generic_param_list().is_some(),
                _ => false,
            }),
        }),
        ast::Item::TraitItem(item) => {
            let generic = item
                .requires_def()
                .is_some_and(|def| def.generic_param_list().is_some());
            (!generic).then_some(ImplHome::Trait)
        }
        _ => None,
    }
}

/// The impl head when it is a bare name other than `Self` (`impl Display`,
/// `impl usize`) — the trait-naming / implementer-naming element form.
pub fn impl_element_bare_head(impl_element: &ast::ImplElement) -> Option<ast::NameRef> {
    match impl_element.head()? {
        ast::Type::PathType(path)
            if path.generic_arg_list().is_none() && path.variant_name_ref().is_none() =>
        {
            let name = path.name_ref()?;
            (name.text() != "Self").then_some(name)
        }
        _ => None,
    }
}

/// The reservation checks for one attachment group: `with`-chains attach
/// to `type` and `trait` declarations, not to `static` items, and only the
/// plain form is supported (no binders, no clauses).
fn validate_with_group(group: &ast::WithGroup, errors: &mut Vec<SyntaxError>) {
    let anchor = group
        .with_token()
        .map(|t| t.text_range())
        .unwrap_or_else(|| group.syntax().text_range());
    if group
        .syntax()
        .parent()
        .is_some_and(|p| ast::StaticItem::can_cast(p.kind()))
    {
        errors.push(SyntaxError {
            message: "`with` attachment groups do not belong on a `static` item".to_owned(),
            range: anchor,
            fix: None,
        });
        return;
    }
    if let Some(list) = group.generic_param_list() {
        errors.push(SyntaxError {
            message: "`with::<...>` binder groups are not supported yet".to_owned(),
            range: list.syntax().text_range(),
            fix: None,
        });
    }
    for clause in group.clauses() {
        let message = if clause.eq_token().is_some() {
            "`with T = ...` pin groups are not supported yet"
        } else if clause.region_ident_token().is_some() {
            "`with @a: ...` outlives groups are not supported yet"
        } else {
            "`with T: ...` constrained groups are not supported yet"
        };
        errors.push(SyntaxError {
            message: message.to_owned(),
            range: clause.syntax().text_range(),
            fix: None,
        });
    }
}

/// Where a capability ceiling may sit, and which capabilities it may name.
///
/// ONE home is live: a `type` declaration — a ceiling is a fact about a
/// declared type, and only a `type` item declares one (G21). The
/// superset-parsed homes (`static`/`const`/`trait` items, which share the
/// item shape) are rejected here, each in its own words, because "why not"
/// differs: a value item has no say over its type's capabilities, and a
/// trait classifies types rather than being one. A generic PARAMETER
/// carries no capability clause at all — what a body needs of its parameter
/// is written in the parameter's BOUNDS (T22), so the grammar no longer
/// parses one there and this function never sees it.
///
/// The ceiling is a RUNG of a LADDER, and an `only` clause ceils only the
/// ladders it NAMES (T20). `move` is the one rung below the top of the
/// disposal ladder: it says a value may be moved around and nothing more,
/// so it must be consumed. `forget` is that ladder's top — the default — so
/// writing it declares nothing and gets said so. `access` (a value that may
/// not even be moved) and the doctrine's `send`/`sync`/`destruct` have no
/// meaning yet, so naming one is an error rather than a silent no-op: the
/// message says which it is, so the reservation reads as a reservation.
/// Every one of those judgements is read off [`CAPABILITIES`], the one list
/// this crate keeps.
///
/// Because a clause ceils per ladder, the once-only rule is per LADDER too:
/// two rungs of one ladder are a contradiction (a declaration ceils it
/// once), while one rung each of two different ladders would compose — the
/// day a second ladder exists. Nothing today can spell a legal composition,
/// since `move` is the only live rung; the rule is implemented rather than
/// deferred so that the day it can, it already reads correctly.
fn validate_only_clause(only: &ast::OnlyClause, errors: &mut Vec<SyntaxError>) {
    let anchor = only
        .only_token()
        .map(|t| t.text_range())
        .unwrap_or_else(|| only.syntax().text_range());
    let parent = only.syntax().parent().map(|p| p.kind());
    let misplaced = match parent {
        Some(SyntaxKind::TYPE_ITEM) => None,
        Some(SyntaxKind::STATIC_ITEM) => Some(
            "a capability ceiling belongs on a `type` declaration; \
             an item has whatever ceiling its type has",
        ),
        Some(SyntaxKind::TRAIT_ITEM) => {
            Some("a capability ceiling belongs on a `type` declaration, not on a `trait`")
        }
        _ => Some("a capability ceiling cannot go here"),
    };
    if let Some(message) = misplaced {
        errors.push(SyntaxError {
            message: message.to_owned(),
            range: anchor,
            fix: None,
        });
        return;
    }
    // Every capability this DECLARATION has already named, in source order
    // across all its clauses — so `only move only move` and `only move +
    // move` are the same mistake and get the same answer. Saying it twice
    // is not saying it twice as hard; it means the writer thought one of
    // the two was doing something else. Two DIFFERENT rungs of one ladder
    // are the same mistake wearing a second word.
    let mut seen: Vec<String> = Vec::new();
    let owner = only.syntax().parent();
    let mut reached_this_clause = false;
    for clause in owner
        .iter()
        .flat_map(|owner| owner.children())
        .filter_map(ast::OnlyClause::cast)
    {
        let is_this = clause.syntax() == only.syntax();
        for capability in clause.capabilities() {
            let name = capability.text();
            if is_this {
                let message = ceiling_error(&name, &seen);
                if let Some(message) = message {
                    errors.push(SyntaxError {
                        message,
                        range: capability.syntax().text_range(),
                        fix: None,
                    });
                }
            }
            seen.push(name);
        }
        if is_this {
            reached_this_clause = true;
            break;
        }
    }
    debug_assert!(reached_this_clause, "the clause is a child of its parent");
}

/// Why `name` cannot be this declaration's ceiling, given the capabilities
/// already named on it — `None` when it can.
///
/// The order is what makes each answer the useful one. A REPEAT comes
/// first, because a writer who said it twice already knows what the word
/// means. A RESERVATION comes next, before anything about composition:
/// `only move + access` is refused for `access` being a word with no
/// meaning yet, not for the ladder it would sit on if it had one — the
/// reservation is why the name is in the table at all, and a reservation
/// has to read as a reservation wherever it is written.
fn ceiling_error(name: &str, seen: &[String]) -> Option<String> {
    if seen.iter().any(|s| s == name) {
        return Some(format!("`{name}` is already this declaration's ceiling"));
    }
    let Some(capability) = capability_named(name) else {
        return Some(format!(
            "unknown capability `{name}`; `move` is the only ceiling that can be written"
        ));
    };
    if !capability.live {
        return Some(format!(
            "the `{name}` capability does not exist yet; \
             `move` is the only ceiling that can be written"
        ));
    }
    if let Some(other) = seen
        .iter()
        .find(|s| capability_named(s).is_some_and(|c| c.ladder == capability.ladder))
    {
        return Some(format!(
            "`{other}` and `{name}` are rungs of the same ladder — \
             a declaration ceils one ladder once"
        ));
    }
    if capability.clause {
        return None;
    }
    // Only `forget` reaches this: it is the disposal ladder's TOP, so
    // naming it as a ceiling declares nothing.
    Some(format!(
        "`{name}` is the default ceiling: a type whose values may be \
         dropped on the floor needs no `only` clause"
    ))
}

/// An element written straight after the item's value, its `with { ... }`
/// left out (`type P = struct { ... } impl Self { ... };`): on a `type` or
/// `trait`, reports the missing group, echoing the element, with a fix that
/// wraps it (and writes a type's headless `impl` as `impl Self`); on a
/// `static`, which takes no group, refuses it.
fn reject_element_outside_group(
    element: &ast::Element,
    owner: &SyntaxNode,
    errors: &mut Vec<SyntaxError>,
) {
    let what = match element {
        ast::Element::ImplElement(_) => "an `impl`",
        ast::Element::UnsafeElement(_) => "an `unsafe` element",
        ast::Element::ForElement(_) => "a `for` element",
    };
    let node = element.syntax();
    let range = node.text_range();
    let Some(first) = node.first_token() else {
        return;
    };
    if ast::StaticItem::can_cast(owner.kind()) {
        errors.push(SyntaxError {
            message: format!("{what} does not belong on a `static` item"),
            range: first.text_range(),
            fix: None,
        });
        return;
    }
    // The element as written, up to its body's `{` or its `;`.
    let (end, body) = element_body_start(node);
    let text = node.text().to_string();
    let mut head = text[..usize::from(end - range.start())]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    // A bare element's missing head is this error's to fix (in a group,
    // `require_impl_head` reports it).
    let mut head_edit = None;
    if let ast::Element::ImplElement(impl_element) = element
        && impl_element.head().is_none()
    {
        let missing = missing_impl_head(owner);
        head.push(' ');
        head.push_str(missing.unwrap_or("<name>"));
        head_edit = missing
            .zip(impl_element.impl_token())
            .map(|(head, impl_token)| TextEdit {
                range: TextRange::empty(impl_token.text_range().end()),
                insert: format!(" {head}"),
            });
    }
    let written = if body {
        format!("{head} {{ ... }}")
    } else {
        format!("{head};")
    };
    errors.push(SyntaxError {
        message: format!("{what} goes inside a `with` group: `with {{ {written} }}`"),
        range: first.text_range(),
        fix: Some(Fix {
            label: "Wrap in `with { ... }`".to_owned(),
            edits: std::iter::once(TextEdit {
                range: TextRange::empty(range.start()),
                insert: "with { ".to_owned(),
            })
            .chain(head_edit)
            .chain(std::iter::once(TextEdit {
                range: TextRange::empty(range.end()),
                insert: " }".to_owned(),
            }))
            .collect(),
            new_files: Vec::new(),
        }),
    });
}

/// Where an element's body starts: its own `{` or `;`, or the one of the
/// element a modifier head wraps (`for T impl Show {`), and whether it is a
/// `{`. A type in the head may hold braces of its own, so only the
/// element's direct tokens count.
fn element_body_start(node: &SyntaxNode) -> (text_size::TextSize, bool) {
    for child in node.children_with_tokens() {
        match child {
            SyntaxElement::Token(t) if t.kind() == SyntaxKind::L_BRACE => {
                return (t.text_range().start(), true);
            }
            SyntaxElement::Token(t) if t.kind() == SyntaxKind::SEMICOLON => {
                return (t.text_range().start(), false);
            }
            SyntaxElement::Node(n) if ast::Element::can_cast(n.kind()) => {
                return element_body_start(&n);
            }
            _ => {}
        }
    }
    (node.text_range().end(), false)
}

/// What a headless `impl` stands for in `owner`'s chain: `Self` on a
/// `type` (its own members); nothing on a `trait`, whose impls name the
/// implementing type.
fn missing_impl_head(owner: &SyntaxNode) -> Option<&'static str> {
    ast::TypeItem::can_cast(owner.kind()).then_some("Self")
}

/// `impl { ... }`: the head is not optional. Reported here rather than by
/// the parser because the owner says whether `Self` is the fix. Returns
/// whether the head is there, so the liveness checks never judge a missing
/// one as an unsupported trait impl.
fn require_impl_head(impl_element: &ast::ImplElement, errors: &mut Vec<SyntaxError>) -> bool {
    if impl_element.head().is_some() {
        return true;
    }
    let Some(impl_token) = impl_element.impl_token() else {
        return false;
    };
    let fix = impl_element
        .syntax()
        .ancestors()
        .find(|n| ast::Item::can_cast(n.kind()))
        .as_ref()
        .and_then(missing_impl_head)
        .map(|head| Fix {
            label: format!("Insert `{head}`"),
            edits: vec![TextEdit {
                range: TextRange::empty(impl_token.text_range().end()),
                insert: format!(" {head}"),
            }],
            new_files: Vec::new(),
        });
    errors.push(SyntaxError {
        message: "expected a name after `impl`".to_owned(),
        range: impl_token.text_range(),
        fix,
    });
    false
}

/// The liveness/reservation checks for one `impl` element. Live forms:
/// `impl Self { members }` on a type, `impl Trait { members }`
/// on a non-generic type and `impl Type { members }` on a trait
/// (the two homes of TR01). Reserved: marker (body-elided)
/// impls, trait impls on generic types, non-bare heads, and everything
/// under a modifier head or non-plain group (those carry their own
/// reservations).
fn validate_impl_element(impl_element: &ast::ImplElement, errors: &mut Vec<SyntaxError>) {
    if !require_impl_head(impl_element, errors) {
        return;
    }
    let anchor = impl_element
        .head()
        .map(|head| head.syntax().text_range())
        .or_else(|| impl_element.impl_token().map(|t| t.text_range()))
        .unwrap_or_else(|| impl_element.syntax().text_range());
    let error = |errors: &mut Vec<SyntaxError>, message: &str| {
        errors.push(SyntaxError {
            message: message.to_owned(),
            range: anchor,
            fix: None,
        });
    };
    let Some(group) = impl_element
        .syntax()
        .parent()
        .and_then(ast::WithGroup::cast)
        .filter(ast::WithGroup::is_plain)
    else {
        // Under a modifier head or in a binder/clause group: the head's
        // (or group's) own reservation covers the element.
        return;
    };
    let Some(owner) = group.syntax().parent() else {
        return;
    };
    let body_elided = impl_element.l_brace_token().is_none();
    if ast::TraitItem::can_cast(owner.kind()) {
        if impl_element.is_self_head() {
            error(
                errors,
                "an impl in a trait's `with`-chain names the IMPLEMENTING type, not `Self`",
            );
            return;
        }
        if impl_element_bare_head(impl_element).is_none() {
            error(
                errors,
                "an impl in a trait's `with`-chain must name its implementer with a bare \
                 type name",
            );
            return;
        }
        if body_elided {
            error(errors, "marker impls (`impl name;`) are not supported yet");
            return;
        }
        if semantic_member_context(impl_element.syntax()) != Some(MemberContext::TraitImpl) {
            // The owner is a RESERVED generic trait: nothing in its chain
            // may go live (reserved for generic traits).
            error(
                errors,
                "impls in a generic trait's `with`-chain are not supported yet \
                 (generic traits are reserved)",
            );
        }
        return;
    }
    if !ast::TypeItem::can_cast(owner.kind()) {
        // `with` on a `static` item: the group's own rejection covers it.
        return;
    }
    if impl_element.is_self_head() {
        if body_elided {
            // `impl Self;` — a body-elided inherent impl declares nothing.
            error(errors, "`impl Self` requires a member body (`{ ... }`)");
        }
        return;
    }
    if impl_element_bare_head(impl_element).is_none() {
        error(
            errors,
            "an impl head must be `Self` (inherent members) or a bare trait name",
        );
        return;
    }
    if body_elided {
        error(errors, "marker impls (`impl name;`) are not supported yet");
        return;
    }
    if semantic_member_context(impl_element.syntax()) != Some(MemberContext::TraitImpl) {
        // A bare-head impl on a GENERIC type: reserved (generic-type impls).
        error(errors, "trait impls on generic types are not supported yet");
    }
}

/// The member rules for the reserved leading-keyword spellings, shared by
/// every member context: `type Item ...;` and `const N: ...;` stay
/// reserved. Returns `true` when one fired (the member is judged).
fn reject_reserved_member_keywords(member: &ast::Member, errors: &mut Vec<SyntaxError>) -> bool {
    if let Some(token) = member.type_token() {
        errors.push(SyntaxError {
            message: "associated types are not supported yet".to_owned(),
            range: token.text_range(),
            fix: None,
        });
        return true;
    }
    if let Some(token) = member.const_token() {
        errors.push(SyntaxError {
            message: "associated consts are not supported yet".to_owned(),
            range: token.text_range(),
            fix: None,
        });
        return true;
    }
    false
}

/// The rules for one REQUIREMENT member (a member of a trait's
/// `requires { ... }` body): the live form is a colon-declared fn
/// signature (`name: fn(...) -> R;`); equals-defined members (defaults),
/// associated types/consts and `unsafe fn` signatures parse and are
/// reserved.
fn validate_requirement_member(member: &ast::Member, errors: &mut Vec<SyntaxError>) {
    let range = member.syntax().text_range();
    if reject_reserved_member_keywords(member, errors) {
        return;
    }
    if let Some(eq) = member.eq_token() {
        let end = member
            .value()
            .map(|value| value.syntax().text_range().end())
            .unwrap_or_else(|| eq.text_range().end());
        errors.push(SyntaxError {
            message: "default members are not supported yet; a trait declares requirements \
                      (`name: fn(...) -> ...;`)"
                .to_owned(),
            range: TextRange::new(eq.text_range().start(), end),
            fix: None,
        });
        return;
    }
    if member.colon_token().is_none() {
        errors.push(SyntaxError {
            message: "a requirement declares its signature: `name: fn(...) -> ...;`".to_owned(),
            range,
            fix: None,
        });
        return;
    }
    match member.ty() {
        Some(ast::Type::FnType(fn_type)) => {
            if let Some(token) = fn_type.unsafe_token() {
                errors.push(SyntaxError {
                    message: "`unsafe` trait members are not supported yet".to_owned(),
                    range: token.text_range(),
                    fix: None,
                });
            }
        }
        Some(other) => errors.push(SyntaxError {
            message: "a requirement's signature must be an `fn` signature".to_owned(),
            range: other.syntax().text_range(),
            fix: None,
        }),
        // `name: ;` — the parse error covers it.
        None => {}
    }
}

/// The member rules, applied only in the supported contexts (see
/// [`semantic_member_context`]): members are `=`-defined `fn` literals;
/// colon-declared members, type ascriptions, associated types/consts and
/// non-`fn` values are rejected (declare-only impl members are
/// unimplementable promises; the rest is reserved).
fn validate_member(member: &ast::Member, errors: &mut Vec<SyntaxError>) {
    if member
        .syntax()
        .parent()
        .is_some_and(|p| ast::RequiresDef::can_cast(p.kind()))
    {
        validate_requirement_member(member, errors);
        return;
    }
    let Some(context) = semantic_member_context(member.syntax()) else {
        return;
    };
    let range = member.syntax().text_range();
    if reject_reserved_member_keywords(member, errors) {
        return;
    }
    match (member.colon_token(), member.eq_token()) {
        (Some(_), None) => {
            let message = match context {
                MemberContext::Inherent => {
                    "a declare-only inherent member is an unimplementable promise; \
                     define it: `name = fn(...) -> ... { ... };`"
                }
                MemberContext::TraitImpl => {
                    "an impl member is defined with `=`; the colon-declared requirement \
                     form belongs in the trait declaration"
                }
            };
            errors.push(SyntaxError {
                message: message.to_owned(),
                range,
                fix: None,
            });
            return;
        }
        (Some(colon), Some(_)) => {
            let end = member
                .ty()
                .map(|ty| ty.syntax().text_range().end())
                .unwrap_or_else(|| colon.text_range().end());
            errors.push(SyntaxError {
                message: "member type ascriptions are not supported yet; \
                          the `fn` literal's own annotations are the signature"
                    .to_owned(),
                range: TextRange::new(colon.text_range().start(), end),
                fix: None,
            });
            // The `=`-defined value is still judged below.
        }
        (None, Some(_)) | (None, None) => {}
    }
    match member.value() {
        Some(ast::Expr::FnLiteral(_)) => {}
        // `name = unsafe fn ...` — the `unsafe fn` LITERAL reservation
        // already fires on the wrapped literal; adding a second error here
        // would be noise.
        Some(ast::Expr::UnsafeBlockExpr(inner))
            if matches!(inner.expr(), Some(ast::Expr::FnLiteral(_))) => {}
        Some(value) => errors.push(SyntaxError {
            message: "a member must be defined as an `fn` literal".to_owned(),
            range: value.syntax().text_range(),
            fix: None,
        }),
        // No `=` at all: the declare-only error above (or a parse error)
        // covers it.
        None => {}
    }
}

/// Report every repeat of a field name after its first occurrence.
fn report_duplicate_fields(
    names: impl Iterator<Item = SyntaxToken>,
    errors: &mut Vec<SyntaxError>,
) {
    report_duplicates(names, "field", errors);
}

/// The one sentence a repeated record field (`what` = "field") or enum
/// variant gets, here and from hir when a repeat stops a provider record.
pub fn duplicate(what: &str, name: &str) -> String {
    format!("duplicate {what} `{name}`")
}

/// Report every repeat of a name after its first occurrence — record fields
/// and enum variants share the rule.
fn report_duplicates(
    names: impl Iterator<Item = SyntaxToken>,
    what: &str,
    errors: &mut Vec<SyntaxError>,
) {
    let idents: Vec<SyntaxToken> = names.collect();
    for (i, ident) in idents.iter().enumerate() {
        let name = ident.text();
        if idents[..i].iter().any(|earlier| earlier.text() == name) {
            errors.push(SyntaxError {
                message: duplicate(what, name),
                range: ident.text_range(),
                fix: None,
            });
        }
    }
}

/// An `enum` literal declares a type and nothing else: the grammar parses it
/// as an expression (so a misplaced one keeps its shape in the tree), but
/// the only legal position is directly as a `type` item's value.
fn require_enum_declares_a_type(enum_expr: &ast::EnumExpr, errors: &mut Vec<SyntaxError>) {
    if enum_expr
        .syntax()
        .parent()
        .is_some_and(|p| ast::TypeItem::can_cast(p.kind()))
    {
        return;
    }
    errors.push(SyntaxError {
        message: "an `enum` literal can only appear as a `type` declaration's value".to_owned(),
        range: enum_expr.syntax().text_range(),
        fix: None,
    });
}

/// `...` in a record type or literal parses (reserving the syntax) but is
/// always rejected: open records are not supported yet.
fn reject_open_record(dot3: Option<SyntaxToken>, errors: &mut Vec<SyntaxError>) {
    let Some(dot3) = dot3 else {
        return;
    };
    errors.push(SyntaxError {
        message: "open record types are not supported yet".to_owned(),
        range: dot3.text_range(),
        fix: None,
    });
}

/// The message for a non-place assignment target. A `pub const` because
/// `mir` traps such targets with exactly the squiggle's text (the
/// single-render rule of `hir::diag`, except this message originates here
/// in validation rather than in a semantic analysis).
pub const CAN_ONLY_ASSIGN_TO_A_VARIABLE: &str = "can only assign to a variable or its fields";

/// The grammar superset-parses any expression as an assignment's LHS;
/// accept a place — a plain variable, or a chain of field accesses rooted
/// at one — and reject everything else. Only the *structure* is judged
/// here; whether the root is `mut` (mutability is transitive from the
/// binding to every field, with no per-field `mut`) is inference's call.
fn require_variable_target(expr: &ast::Expr, errors: &mut Vec<SyntaxError>) {
    let mut place = expr.clone();
    loop {
        match place {
            ast::Expr::PathExpr(_) => return,
            ast::Expr::FieldExpr(field) => match field.receiver() {
                Some(receiver) => place = receiver,
                // `.x = 1` with no receiver at all: broken source, the
                // parse error covers it.
                None => return,
            },
            // A deref is a place segment too (`p.* = v;`, and the chain
            // `p.*.x = v;` — how much of it the language accepts is
            // inference's call, like field-root mutability).
            ast::Expr::DerefExpr(deref) => match deref.receiver() {
                Some(receiver) => place = receiver,
                None => return,
            },
            // An index is a place segment (`a[i] = v;`, `m[0][1] = v;`,
            // `p.buf[i].x = v;`) — root mutability is inference's call.
            ast::Expr::IndexExpr(index) => match index.base() {
                Some(base) => place = base,
                None => return,
            },
            _ => break,
        }
    }
    errors.push(SyntaxError {
        message: CAN_ONLY_ASSIGN_TO_A_VARIABLE.to_owned(),
        range: expr.syntax().text_range(),
        fix: None,
    });
}

/// A `let` with no `=` declares a binding that starts uninitialized (M21).
/// Only a bare name may: a destructuring pattern has no single place a later
/// assignment could fill. An immutable one is reserved (X12): it would be
/// assigned exactly once, which the walk that checks it does not prove.
fn validate_deferred_let(let_stmt: &ast::LetStmt, errors: &mut Vec<SyntaxError>) {
    if let_stmt.eq_token().is_some() {
        return;
    }
    match let_stmt.pat() {
        // Nothing is declared, so nothing waits on a value.
        Some(ast::Pat::WildcardPat(_)) => {}
        Some(ast::Pat::BindPat(bind)) => {
            let Some(name) = bind.name() else { return };
            if name.is_hole() || let_stmt.is_mut() {
                return;
            }
            errors.push(SyntaxError {
                message: format!(
                    "an immutable `let` without a value is not supported yet; \
                     write `let mut {};`",
                    name.text()
                ),
                range: let_stmt.syntax().text_range(),
                fix: name.insert_mut_fix(),
            });
        }
        Some(other) => errors.push(SyntaxError {
            message: "a destructuring `let` needs a value: only a single name can be \
                      declared without one"
                .to_owned(),
            range: other.syntax().text_range(),
            fix: None,
        }),
        None => {}
    }
}

/// `mut` on a hole pattern (`let mut _ = ...` / `fn (mut _: T)`) has nothing
/// to act on: a hole binds no name, so it can never be the target of an
/// assignment. Offers a fix that drops the redundant `mut` (and the
/// whitespace between it and `_`) rather than making the user hand-edit.
///
/// `mut` on a destructuring pattern (`let mut struct { x } = ...`) is a
/// different mistake: `mut` binds per-field inside the pattern (`let struct
/// { mut x } = ...`), not to the pattern as a whole — flagged with its own
/// message, no fix (there's no single field to move it to).
fn require_mut_names_a_binding(
    mut_token: Option<SyntaxToken>,
    pat: Option<ast::Pat>,
    errors: &mut Vec<SyntaxError>,
) {
    let Some(mut_token) = mut_token else {
        return;
    };
    // The `_` itself: a whole `_` pattern, or a hole written in a binding
    // position (`::Some(mut _)`).
    let hole = match pat {
        Some(ast::Pat::WildcardPat(wildcard)) => wildcard.syntax().clone(),
        Some(ast::Pat::BindPat(bind)) => {
            let Some(name) = bind.name() else {
                return;
            };
            if !name.is_hole() {
                return;
            }
            name.syntax().clone()
        }
        Some(other) => {
            errors.push(SyntaxError {
                message: "`mut` applies to individual bindings in a destructuring pattern"
                    .to_owned(),
                range: mut_token.text_range().cover(other.syntax().text_range()),
                fix: None,
            });
            return;
        }
        None => return,
    };
    errors.push(SyntaxError {
        message: "`mut` has no effect on `_`: a hole can never be assigned".to_owned(),
        range: mut_token.text_range().cover(hole.text_range()),
        fix: Some(Fix {
            label: "Remove `mut`".to_owned(),
            edits: vec![TextEdit {
                range: TextRange::new(mut_token.text_range().start(), hole.text_range().start()),
                insert: String::new(),
            }],
            new_files: Vec::new(),
        }),
    });
}

/// `pub` superset-parses on any record-type/record-literal field (reserving
/// the syntax for both `type Foo = struct { pub x: usize };` declarations
/// and inline record-type annotations); field visibility isn't supported
/// yet, so it is always rejected — a record *literal*'s fields have no
/// declaration to attach visibility to in the first place, but the message
/// is the same honest "not yet" either way.
fn reject_pub_field(pub_token: Option<SyntaxToken>, errors: &mut Vec<SyntaxError>) {
    let Some(pub_token) = pub_token else {
        return;
    };
    errors.push(SyntaxError {
        message: "field visibility is not supported yet".to_owned(),
        range: pub_token.text_range(),
        fix: None,
    });
}

/// `shared mut` is allowed only on a field of a `type` declaration's
/// struct (G31).
fn reject_shared_mut_field(shared_mut: Option<SyntaxNode>, errors: &mut Vec<SyntaxError>) {
    let Some(shared_mut) = shared_mut else {
        return;
    };
    errors.push(SyntaxError {
        message: "only a field of a `type` declaration's struct can be `shared mut`".to_owned(),
        range: shared_mut.text_range(),
        fix: None,
    });
}

/// The grammar superset-parses a `: Type` annotation on a `type` item (the
/// item shape is shared with `static`/`const`); reject it — a `type`
/// declaration *is* the type, there is nothing to annotate — with a fix
/// that drops the annotation.
fn reject_type_item_annotation(type_item: &ast::TypeItem, errors: &mut Vec<SyntaxError>) {
    let Some(colon) = type_item.colon_token() else {
        return;
    };
    let end = type_item
        .ty()
        .map(|ty| ty.syntax().text_range().end())
        .unwrap_or_else(|| colon.text_range().end());
    let range = TextRange::new(colon.text_range().start(), end);
    errors.push(SyntaxError {
        message: "a `type` declaration takes no type annotation".to_owned(),
        range,
        fix: Some(Fix {
            label: "Remove the annotation".to_owned(),
            edits: vec![TextEdit {
                range,
                insert: String::new(),
            }],
            new_files: Vec::new(),
        }),
    });
}

/// The reservation checks for one `trait` declaration: the live form
/// is the plain non-generic `requires { ... }` constructor. Aliases,
/// `unsafe requires`, `requires::<...>` binders and supertrait clauses
/// parse cleanly and are reserved; a superset-parsed `: Type` annotation
/// is rejected like a `type` item's.
fn validate_trait_item(trait_item: &ast::TraitItem, errors: &mut Vec<SyntaxError>) {
    if let Some(name) = trait_item
        .name()
        .filter(|name| name.text() == FN_BOUND_NAME)
    {
        errors.push(SyntaxError {
            message: "`Fn` is the language's fn bound, so no trait can take its name".to_owned(),
            range: name.syntax().text_range(),
            fix: None,
        });
    }
    if let Some(colon) = trait_item.colon_token() {
        let end = trait_item
            .ty()
            .map(|ty| ty.syntax().text_range().end())
            .unwrap_or_else(|| colon.text_range().end());
        let range = TextRange::new(colon.text_range().start(), end);
        errors.push(SyntaxError {
            message: "a `trait` declaration takes no type annotation".to_owned(),
            range,
            fix: Some(Fix {
                label: "Remove the annotation".to_owned(),
                edits: vec![TextEdit {
                    range,
                    insert: String::new(),
                }],
                new_files: Vec::new(),
            }),
        });
    }
    if let Some(alias) = trait_item.trait_alias() {
        errors.push(SyntaxError {
            message: "trait aliases are not supported yet; \
                      declare the trait with `requires { ... }`"
                .to_owned(),
            range: alias.syntax().text_range(),
            fix: None,
        });
    }
    let Some(requires) = trait_item.requires_def() else {
        return;
    };
    if let Some(token) = requires.unsafe_token() {
        errors.push(SyntaxError {
            message: "`unsafe` traits are not supported yet".to_owned(),
            range: token.text_range(),
            fix: None,
        });
    }
    if let Some(list) = requires.generic_param_list() {
        errors.push(SyntaxError {
            message: "generic traits are not supported yet".to_owned(),
            range: list.syntax().text_range(),
            fix: None,
        });
    }
    for clause in requires.clauses() {
        errors.push(SyntaxError {
            message: "supertrait clauses are not supported yet".to_owned(),
            range: clause.syntax().text_range(),
            fix: None,
        });
    }
}

/// The ladders capabilities are rungs of. What a ladder MEANS is the
/// question its rungs answer in common — disposal is what may become of a
/// value on the way out of a scope — and only rungs of one ladder can
/// contradict each other, which is the one thing this is compared for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ladder {
    Disposal,
    /// Reserved: `send` and `sync`.
    Threading,
    /// Reserved: `destruct`.
    Destruction,
}

/// One capability: a thing you can DO with a value, which LADDER it is a
/// rung of, and where its name may be written. A table of FACTS — every
/// layer that asks phrases its own refusal, so no diagnostic text lives
/// here for another crate to import.
pub struct Capability {
    pub name: &'static str,
    /// The ladder this is a rung of. An `only` clause caps the ladders it
    /// names and leaves every other one at its default, so this is what
    /// decides whether two written names contradict each other or compose:
    /// `access` < `move` < `forget` order one thing (what may become of a
    /// value on the way out of scope), and `send`/`sync` will order another.
    pub ladder: Ladder,
    /// Whether the language HAS this capability yet, as opposed to
    /// reserving the word. A reserved name is refused as reserved rather
    /// than as a typo.
    pub live: bool,
    /// Whether a `type` declaration may name it as its ceiling.
    pub clause: bool,
    /// Whether a generic body may require it of a parameter (`T: forget`).
    pub bound: bool,
}

/// The capability vocabulary — the language's own words, live or reserved.
/// ONE list, asked rather than enumerated: validation reads it to decide
/// what a clause may CEIL and what a bound is asking for, and `hir` reads
/// it for the same two questions one layer down (P10's idiom, the way
/// `keywords!` is the one keyword table).
///
/// Two capabilities exist, and they are the two live rungs of the disposal
/// ladder: `move` is the ceiling a declaration can write, `forget` is that
/// ladder's top and the bound a body can require. The rest are named in the
/// capability doctrine and mean nothing yet, which is why they are here at
/// all: a reservation that is not written down reads as a typo. Rows are in
/// ladder order, lowest rung first.
pub const CAPABILITIES: &[Capability] = &[
    Capability {
        name: "access",
        ladder: Ladder::Disposal,
        live: false,
        clause: false,
        bound: false,
    },
    Capability {
        name: "move",
        ladder: Ladder::Disposal,
        live: true,
        clause: true,
        bound: false,
    },
    Capability {
        name: "forget",
        ladder: Ladder::Disposal,
        live: true,
        clause: false,
        bound: true,
    },
    Capability {
        name: "send",
        ladder: Ladder::Threading,
        live: false,
        clause: false,
        bound: false,
    },
    Capability {
        name: "sync",
        ladder: Ladder::Threading,
        live: false,
        clause: false,
        bound: false,
    },
    Capability {
        name: "destruct",
        ladder: Ladder::Destruction,
        live: false,
        clause: false,
        bound: false,
    },
];

/// The fn bound's name (`F: Fn(A) -> R`, #223). Like a capability it is
/// the language's word, matched without looking at scope, so `F: Fn` never
/// names a trait a file declares.
pub const FN_BOUND_NAME: &str = "Fn";

/// The capability `name` spells, if it spells one. Deliberately scope-free:
/// the vocabulary is the language's, so no file can declare its way into or
/// out of one.
pub fn capability_named(name: &str) -> Option<&'static Capability> {
    CAPABILITIES
        .iter()
        .find(|capability| capability.name == name)
}

/// Whether a bound names a capability rather than a trait. A BARE path
/// only: `forget::<usize>` is not this capability wearing arguments, it is
/// a shape the bound rules already refuse.
fn names_capability(bound: &ast::Type) -> bool {
    let ast::Type::PathType(path) = bound else {
        return false;
    };
    path.variant_name_ref().is_none()
        && path.generic_arg_list().is_none()
        && path
            .name_ref()
            .is_some_and(|name| capability_named(&name.text()).is_some())
}

/// Where a generic type parameter's bounds sit, which decides whether
/// they are live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundHome {
    /// A fn binder (item fns, impl members, requirement signatures).
    Live,
    /// A reserved `with::<...>` or `requires::<...>` binder.
    ReservedBinder,
    /// A `type` declaration's `struct`/`enum` binder: bounded type
    /// declarations are reserved.
    TypeDeclaration,
}

/// The [`BoundHome`] of `type_param`'s bounds.
pub fn type_param_bound_home(type_param: &ast::TypeParam) -> BoundHome {
    let Some(owner) = type_param.syntax().parent().and_then(|list| list.parent()) else {
        return BoundHome::Live;
    };
    if ast::WithGroup::can_cast(owner.kind()) || ast::RequiresDef::can_cast(owner.kind()) {
        BoundHome::ReservedBinder
    } else if ast::RecordExpr::can_cast(owner.kind()) || ast::EnumExpr::can_cast(owner.kind()) {
        BoundHome::TypeDeclaration
    } else {
        BoundHome::Live
    }
}

/// Bound-position rules on one generic type parameter (`T: Display`).
/// Bounds are LIVE on fn binders (item fns, impl members, requirement
/// signatures); a bound on a `type` declaration's `struct`/`enum` binder
/// is reserved (bounded type declarations).
/// Shape rules apply everywhere live: a bound is a bare trait name —
/// turbofished bounds wait for generic traits, and nothing else can be a
/// bound at all. (Whether the name IS a trait is hir's judgement.)
fn validate_type_param_bounds(type_param: &ast::TypeParam, errors: &mut Vec<SyntaxError>) {
    if type_param.colon_token().is_none() {
        return;
    }
    match type_param_bound_home(type_param) {
        // Reserved binder homes carry group-level reservations of their
        // own (`with::<...>`, `requires::<...>`); a bound inside one adds
        // no extra noise.
        BoundHome::ReservedBinder => return,
        // A `type` declaration's binder is live grammar with reserved
        // bounds — say so precisely.
        BoundHome::TypeDeclaration => {
            // A CAPABILITY bound on the data side is not "not yet": it is
            // the thing T22 deleted. A container's capabilities are read
            // off what it CONTAINS — `Option::<T>` is linear exactly when
            // the `T` it was given is — so there is nothing for a
            // data-side parameter to require, now or later.
            let message = if type_param.bounds().any(|bound| names_capability(&bound)) {
                "a `type` declaration's parameters carry no capability bounds: \
                 a container is linear when what it holds is"
            } else {
                "bounds on a `type` declaration's binder are not supported yet"
            };
            errors.push(SyntaxError {
                message: message.to_owned(),
                range: type_param.syntax().text_range(),
                fix: None,
            });
            return;
        }
        BoundHome::Live => {}
    }
    for bound in type_param.bounds() {
        match &bound {
            ast::Type::PathType(path)
                if path.variant_name_ref().is_none()
                    && path.generic_arg_list().is_none()
                    && path
                        .name_ref()
                        .is_none_or(|name| name.text() != FN_BOUND_NAME) => {}
            // `F: Fn(usize) -> ()` — the fn bound (#223): what the argument
            // must be callable as. Its own rules are `hir`'s.
            ast::Type::FnBound(fn_bound) if fn_bound.is_fn() => {}
            ast::Type::PathType(path)
                if path
                    .name_ref()
                    .is_some_and(|name| name.text() == FN_BOUND_NAME) =>
            {
                errors.push(SyntaxError {
                    message: "a fn bound writes its parameters and return type: `Fn(A) -> R`"
                        .to_owned(),
                    range: bound.syntax().text_range(),
                    fix: Some(Fix {
                        label: "Write `Fn() -> ()`".to_owned(),
                        new_files: Vec::new(),
                        edits: vec![TextEdit {
                            range: TextRange::empty(bound.syntax().text_range().end()),
                            insert: "() -> ()".to_owned(),
                        }],
                    }),
                });
            }
            ast::Type::FnBound(_) => {
                errors.push(SyntaxError {
                    message: "only `Fn` takes a parameter list in a bound".to_owned(),
                    range: bound.syntax().text_range(),
                    fix: None,
                });
            }
            ast::Type::FnType(fn_type) => {
                let keyword = fn_type
                    .syntax()
                    .children_with_tokens()
                    .filter_map(|it| it.into_token())
                    .find(|token| token.kind() == SyntaxKind::FN_KW);
                errors.push(SyntaxError {
                    message: "a fn type is not a bound: the fn bound is written `Fn(..) -> ..`"
                        .to_owned(),
                    range: bound.syntax().text_range(),
                    fix: keyword.map(|token| Fix {
                        label: "Write `Fn`".to_owned(),
                        new_files: Vec::new(),
                        edits: vec![TextEdit {
                            range: token.text_range(),
                            insert: "Fn".to_owned(),
                        }],
                    }),
                });
            }
            ast::Type::PathType(path) if path.generic_arg_list().is_some() => {
                errors.push(SyntaxError {
                    message: "generic traits are not supported yet; \
                              a bound is a bare trait name"
                        .to_owned(),
                    range: bound.syntax().text_range(),
                    fix: None,
                });
            }
            _ => {
                errors.push(SyntaxError {
                    message: "only a trait name or `Fn(..) -> ..` can be a bound".to_owned(),
                    range: bound.syntax().text_range(),
                    fix: None,
                });
            }
        }
    }
}

/// Only SCALAR literals are patterns so far — characters and integers. The
/// grammar takes every literal kind (see `grammar::pattern`) so this
/// can say which one was written and that it is a "not yet", rather than
/// the parser handing back a blank "expected a pattern".
///
/// A string pattern wants an equality-on-slices story, and a boolean one
/// wants `if` to have lost its monopoly on two-way dispatch; both are
/// pattern-language work of their own. The two scalars need neither: their
/// dispatch is the same equality chain, and both take the same `_`-arm
/// rule — required at every width as policy (G19), not because listing
/// cannot exhaust them.
fn reject_reserved_literal_pat(literal_pat: &ast::LiteralPat, errors: &mut Vec<SyntaxError>) {
    let Some(kind) = literal_pat.literal().and_then(|lit| lit.kind()) else {
        return;
    };
    let what = match kind {
        ast::LiteralKind::Char(_) | ast::LiteralKind::Int(_) => return,
        ast::LiteralKind::Str(_) => "string",
        ast::LiteralKind::Bool(_) => "boolean",
    };
    errors.push(SyntaxError {
        message: format!(
            "{what} literal patterns are not supported yet; \
             only character (`'x'`) and integer (`0`) literals can be matched"
        ),
        range: literal_pat.syntax().text_range(),
        fix: None,
    });
}

/// `Boxed<usize>` / `f<usize>(3)` — the bare-angle typo for `::<...>`, on
/// either side of the grammar (`PathType`, `PathExpr`). Bare angles are
/// permanently illegal (G06: turbofish everywhere), so the grammar parses
/// the typo into the shape it plainly means — the same `GENERIC_ARG_LIST`
/// the turbofish spelling builds — and this pass names the missing `::`
/// (X03: a never-legal-but-recognizable form is corrected, not refused by
/// the parser). The arguments themselves are judged exactly as a
/// correctly-spelled mention's are; nothing about arity or kinds is said
/// here.
///
/// The tell is the token immediately before the list, never
/// `colon2_token()` — for `f<usize>::assoc` that would find the TRAILING
/// `::`. A second segment's own list hangs inside `MemberGenericArgs`, out
/// of reach of the direct-child `generic_arg_list()` accessors, so it can
/// never be mistaken for the owner's.
///
/// Only a PATH'S OWNER is corrected: the grammar takes the bare form on a
/// first segment, so `Pair::first<usize>` is still read as a comparison
/// and reported as one.
fn reject_bare_angle_generic_args(
    name_ref: Option<ast::NameRef>,
    arg_list: Option<ast::GenericArgList>,
    errors: &mut Vec<SyntaxError>,
) {
    let (Some(name_ref), Some(arg_list)) = (name_ref, arg_list) else {
        return;
    };
    let mut prev = arg_list.syntax().prev_sibling_or_token();
    while let Some(element) = prev {
        if element.kind().is_trivia() {
            prev = element.prev_sibling_or_token();
            continue;
        }
        if element.kind() == SyntaxKind::COLON2 {
            return;
        }
        break;
    }
    let name = name_ref.text();
    errors.push(SyntaxError {
        message: format!("generic arguments use the turbofish: write `{name}::<...>`"),
        // The name and its arguments, not the whole path node: a trailing
        // qualified segment (`f<usize>::assoc`) is not part of the mistake.
        range: name_ref
            .syntax()
            .text_range()
            .cover(arg_list.syntax().text_range()),
        fix: Some(Fix {
            label: "Insert `::`".to_owned(),
            edits: vec![TextEdit {
                range: TextRange::empty(name_ref.syntax().text_range().end()),
                insert: "::".to_owned(),
            }],
            new_files: Vec::new(),
        }),
    });
}

/// Whether a `BorrowExpr`/`BorrowType`/`RawPtrType` node is the RETIRED
/// prefix spelling (`&x` / `&T` / `&raw T`, built by
/// `grammar::prefix_borrow_expr` / `type_core`'s AMP arms) rather than the
/// real postfix `.&` / `.&mut` / `.&raw`. Both shapes complete into the same
/// node kind; the postfix form always carries the operator's own `DOT` as a
/// direct child (`operand DOT AMP ...`), which the prefix form — `AMP`
/// first, no `DOT` anywhere — never produces. An unambiguous, purely
/// structural tell.
fn is_prefix_spelling(node: &SyntaxNode) -> bool {
    !node
        .children_with_tokens()
        .filter_map(|it| it.into_token())
        .any(|t| t.kind() == SyntaxKind::DOT)
}

/// The rewrite a retired prefix borrow needs: delete everything before the
/// operand (the leading `&`/`&mut `) and append the postfix spelling after
/// it. Two edits, so it is a validation-built [`Fix`] rather than a
/// parser-level single insertion.
fn rewrite_to_postfix_fix(node: TextRange, operand: TextRange, suffix: &str) -> Fix {
    Fix {
        label: "Rewrite as postfix".to_owned(),
        edits: vec![
            TextEdit {
                range: TextRange::new(node.start(), operand.start()),
                insert: String::new(),
            },
            TextEdit {
                range: TextRange::empty(operand.end()),
                insert: suffix.to_owned(),
            },
        ],
        new_files: Vec::new(),
    }
}

/// `&x` / `&mut x` — the retired prefix safe borrow, superset-parsed into
/// the node the postfix form produces (see the `BorrowExpr` arm above). A
/// corrective migration diagnostic naming the postfix spelling, with a quick
/// fix that rewrites it; phrased like its `&raw` sibling in
/// `grammar::addr_of_expr`. No rebinding guard is needed on this side (the
/// type side has [`postfix_binds_to_whole_type`]): the operand parses at the
/// postfix tier already, so the only expressions it can END in are the other
/// prefix forms — `&-x`, `&&raw x`, `&&x` — and every one of those is a
/// borrow of something that is not a place, rejected with the same error
/// before and after the rewrite. (The rewrite rebinds there exactly as it
/// would in type position, `&&mut y` becoming `&mut y.&`; nothing rides on
/// it, because neither spelling compiles.)
fn reject_prefix_borrow_expr(borrow: &ast::BorrowExpr, errors: &mut Vec<SyntaxError>) {
    if !is_prefix_spelling(borrow.syntax()) {
        return;
    }
    let range = borrow.syntax().text_range();
    let suffix = if borrow.is_mut() { ".&mut" } else { ".&" };
    let fix = borrow
        .receiver()
        .map(|receiver| rewrite_to_postfix_fix(range, receiver.syntax().text_range(), suffix));
    errors.push(SyntaxError {
        message: "borrows are spelled postfix: `x.&` / `x.&mut`".to_owned(),
        range,
        fix,
    });
}

/// Does a postfix `.&` appended to this type's text bind to the WHOLE type?
/// Only when the type does not already END in a nested type of its own,
/// which the operator would claim instead — and with no type grouping there
/// is no other spelling to fall back on (see G08's "pointer or borrow to a
/// fn type" in `docs/design/grammar-and-syntax.md`). Three type forms end
/// that way: a `fn(..) -> T` (`&fn() -> usize` is a borrow OF a fn,
/// `fn() -> usize.&` a fn RETURNING one), a retired prefix raw pointer
/// (`&raw T.&` is a pointer TO a borrow) and a retired prefix borrow
/// (`&mut T.&` is a MUT borrow of a shared one — appending to `&&mut T`
/// would swap the two borrows' mutability; `&&T` survives only because it
/// is symmetric). The inner spelling migrates first, and once it is postfix
/// the outer's fix is sound again and returns. The match is exhaustive on
/// purpose: a new type form has to be classified, not defaulted.
fn postfix_binds_to_whole_type(ty: &ast::Type) -> bool {
    match ty {
        ast::Type::FnType(it) => it.ret_type().is_none(),
        ast::Type::FnBound(it) => it.ret_type().is_none(),
        ast::Type::RawPtrType(it) => !is_prefix_spelling(it.syntax()),
        ast::Type::BorrowType(it) => !is_prefix_spelling(it.syntax()),
        // Each ends in a token or a closing bracket of its own.
        ast::Type::UnitType(_)
        | ast::Type::NeverType(_)
        | ast::Type::PathType(_)
        | ast::Type::HoleType(_)
        | ast::Type::RecordType(_)
        | ast::Type::ArrayType(_) => true,
    }
}

/// `&T` / `&mut T` — the retired prefix safe borrow TYPE, mirror of
/// [`reject_prefix_borrow_expr`]. The rewrite leaves the region turbofish
/// off: `T.&` needs one everywhere (no elision exists for a hand-written
/// type), and hir's own "must name its region" diagnostic says so with the
/// spelling — a name invented here would be a guess. It is withheld
/// entirely where postfix cannot express the same type
/// ([`postfix_binds_to_whole_type`]); the migration itself still reports.
fn reject_prefix_borrow_type(borrow: &ast::BorrowType, errors: &mut Vec<SyntaxError>) {
    if !is_prefix_spelling(borrow.syntax()) {
        return;
    }
    let range = borrow.syntax().text_range();
    let suffix = if borrow.is_mut() { ".&mut" } else { ".&" };
    let fix = borrow
        .ty()
        .filter(postfix_binds_to_whole_type)
        .map(|ty| rewrite_to_postfix_fix(range, ty.syntax().text_range(), suffix));
    errors.push(SyntaxError {
        message: "borrow types are spelled postfix: `T.&` / `T.&mut`".to_owned(),
        range,
        fix,
    });
}

/// A region argument on an expression-position borrow — `x.&::<@a>`,
/// `p.*.&mut::<@_>`. Regions are written only in type positions, and a
/// borrow is an operation (G11), so the whole list is refused whatever it
/// holds: a borrow's turbofish can only ever have carried a region, so
/// there is no other argument to keep and no name to resolve first, and
/// `@_` says nothing an omitted turbofish does not. The wrong-kind case
/// (`x.&::<usize>`) folds in — a kind message presupposes a slot, and an
/// operation has none; the type side keeps its kind and arity messages
/// because there a slot exists. Twin of `hir::diag::REGION_ARG_AT_MENTION`
/// (the same rule at a call), phrased to read as one sentence with it. The
/// type-position `T.&::<@a>` is untouched. The example follows the
/// operator, so copying it keeps `.&mut` exclusive.
fn region_arg_at_borrow(mutable: bool) -> String {
    let op = if mutable { ".&mut" } else { ".&" };
    format!(
        "regions are inferred at a borrow, never written: drop this argument — \
         a region belongs in a type position, so assert it with an annotation \
         (`let r: _{op}::<@a> = x{op};`)"
    )
}

/// Reports [`region_arg_at_borrow`] with the one-token fix: delete the
/// turbofish. A turbofish is the `::` plus the list, and the `::` is bumped
/// into the borrow node ahead of the list (`grammar::borrow_op_generic_args`),
/// so the range is contiguous. The fix is not semantics-neutral — the
/// argument constrained, so deleting it drops an assertion rather than
/// relocating one; the message names the annotation that keeps it.
fn reject_region_arg_on_borrow_expr(borrow: &ast::BorrowExpr, errors: &mut Vec<SyntaxError>) {
    let (Some(colon2), Some(args)) = (borrow.colon2_token(), borrow.generic_arg_list()) else {
        return;
    };
    let range = TextRange::new(
        colon2.text_range().start(),
        args.syntax().text_range().end(),
    );
    errors.push(SyntaxError {
        message: region_arg_at_borrow(borrow.is_mut()),
        range,
        fix: Some(Fix {
            label: "Drop the region argument".to_owned(),
            edits: vec![TextEdit {
                range,
                insert: String::new(),
            }],
            new_files: Vec::new(),
        }),
    });
}

/// A generic binder is only supported where the item tree can read it: on a
/// fn literal that *is* a `static`/`const` item's initializer (TR06: generics
/// are item-level in v1 — generic closures need scheme-typed bindings and
/// wait for the capture story). Anywhere else — a nested literal, a
/// parenthesized initializer — the binder parses but is rejected honestly.
fn reject_nested_generic_binder(fn_literal: &ast::FnLiteral, errors: &mut Vec<SyntaxError>) {
    let Some(generic_param_list) = fn_literal.generic_param_list() else {
        return;
    };
    if fn_literal
        .syntax()
        .parent()
        .is_some_and(|p| ast::StaticItem::can_cast(p.kind()))
    {
        return;
    }
    // A member's defining fn literal: a TRAIT-IMPL member carries its own
    // binder (a requirement may be a generic fn — Display's `fmt` over
    // `W: Write`), so the whole binder is live there.
    //
    // An INHERENT member's binder is live for REGIONS and TYPES, and
    // reserved for CONSTS. Types were the redundant-sugar case only for as
    // long as a member could not say anything the owner's binder could not
    // already say; `flat_map = fn::<U>(f: fn(T) -> Option::<U>, s: Self)`
    // is the counter-example — `U` varies per CALL, and no binder on
    // `Option` can express that. Consts stay reserved on a different
    // ground entirely, and the message says so: a const argument is part
    // of an INSTANCE's identity, so it would have to reach
    // `ValueExpr::Instantiate`'s argument list and the mangled symbol — and
    // the one place a member's arguments are carried reads them off the
    // receiver's own type, which cannot supply what the receiver does not
    // have. Granting it deletes the error below and nothing else here.
    if fn_literal
        .syntax()
        .parent()
        .is_some_and(|p| ast::Member::can_cast(p.kind()))
    {
        if semantic_member_context(fn_literal.syntax()) == Some(MemberContext::TraitImpl) {
            return;
        }
        for param in generic_param_list.params() {
            let message = match &param {
                ast::GenericParam::RegionParam(_) | ast::GenericParam::TypeParam(_) => continue,
                ast::GenericParam::ConstParam(_) => {
                    "a member's own const parameters are not supported yet \
                     (a const argument is part of an instance's identity, and a \
                     member's arguments are read off the receiver's own type)"
                }
            };
            errors.push(SyntaxError {
                message: message.to_owned(),
                range: param.syntax().text_range(),
                fix: None,
            });
        }
        return;
    }
    errors.push(SyntaxError {
        message: "generic function literals are only supported as item initializers".to_owned(),
        range: generic_param_list.syntax().text_range(),
        fix: None,
    });
}

/// The edits that delete list element `node` together with the comma
/// before it and the whitespace between them, leaving any comment. With no
/// comma (not reached from parsed source, where a parameter list's elements
/// are comma-separated) they delete the element and the whitespace before it.
fn removal_with_separator(node: &SyntaxNode) -> Vec<TextEdit> {
    let end = node.text_range().end();
    let mut cut = node.text_range().start();
    let mut element = node.prev_sibling_or_token();
    let mut comma = None;
    while let Some(e) = element {
        match e.kind() {
            SyntaxKind::WHITESPACE if e.text_range().end() == cut => {
                cut = e.text_range().start();
            }
            SyntaxKind::WHITESPACE | SyntaxKind::COMMENT => {}
            SyntaxKind::COMMA => {
                comma = Some(e.text_range());
                break;
            }
            _ => break,
        }
        element = e.prev_sibling_or_token();
    }
    let delete = |range| TextEdit {
        range,
        insert: String::new(),
    };
    match comma {
        Some(comma) if comma.end() == cut => vec![delete(TextRange::new(comma.start(), end))],
        Some(comma) => vec![delete(comma), delete(TextRange::new(cut, end))],
        None => vec![delete(TextRange::new(cut, end))],
    }
}

/// Region parameters come FIRST in every declared binder list
/// (`fn::<@a, @b, T, U>`), before every type and const parameter.
///
/// The rule exists because regions are ELIDED at every mention: the written
/// turbofish spells the binder's type and const parameters only. Eliding a
/// contiguous PREFIX leaves the written arguments looking exactly like the
/// parameters they spend — `fn::<@b, U>` called `f::<usize>` reads as one
/// argument for one parameter. Eliding an interior slot would not:
/// `fn::<T, @a, U>` called `f::<usize, bool>` would read as a list with a
/// hole silently collapsed out of the middle of it, and a reader would have
/// to know the binder to count. (Checking is *not* what needs the prefix:
/// `instantiate_mention` filters the region slots out under any order. The
/// reader is.)
///
/// Checked on the `GenericParamList` node, so it is one rule at every binder
/// position — fn literals, `struct`/`enum` declarations, trait requirements
/// — and a binder reads the same way wherever it is declared.
fn require_regions_first(list: &ast::GenericParamList, errors: &mut Vec<SyntaxError>) {
    // The first type or const parameter, and the placeholder that stands
    // for it when it has no name (broken code): the ordering is about the
    // KINDS, so a nameless parameter counts as one.
    let mut spellable: Option<(ast::GenericParam, Option<ast::Name>, &str)> = None;
    for param in list.params() {
        match &param {
            ast::GenericParam::TypeParam(p) => {
                spellable.get_or_insert((param.clone(), p.name(), "T"));
            }
            ast::GenericParam::ConstParam(p) => {
                spellable.get_or_insert((param.clone(), p.name(), "N"));
            }
            ast::GenericParam::RegionParam(region) => {
                if let Some((first, earlier, placeholder)) = &spellable {
                    let name = region.name().unwrap_or_else(|| "@".to_owned());
                    let earlier = earlier
                        .as_ref()
                        .map_or_else(|| (*placeholder).to_owned(), |n| n.text());
                    // Moved, bounds and all, to just before the first type
                    // or const parameter; the separator it leaves behind
                    // goes with it, and a comment beside it stays.
                    let range = param.syntax().text_range();
                    let mut edits = vec![TextEdit {
                        range: TextRange::empty(first.syntax().text_range().start()),
                        insert: format!("{}, ", param.syntax().text()),
                    }];
                    edits.extend(removal_with_separator(param.syntax()));
                    let fix = Some(Fix {
                        label: format!("Move `{name}` before `{earlier}`"),
                        edits,
                        new_files: Vec::new(),
                    });
                    errors.push(SyntaxError {
                        message: format!(
                            "region parameters come first in a binder; \
                             move `{name}` before `{earlier}`"
                        ),
                        range,
                        fix,
                    });
                }
            }
        }
    }
}

/// A generic binder on a `struct`/`enum` literal is only meaningful where
/// the literal declares a type — directly as a `type` item's value
/// (`type Pair = struct::<T> { ... }`). A record *literal* in value
/// position never takes one; the binder parses (superset) and is rejected
/// here. (A misplaced `enum` literal is additionally rejected as a whole by
/// [`require_enum_declares_a_type`].)
fn reject_stray_type_binder(
    list: Option<ast::GenericParamList>,
    literal: &SyntaxNode,
    errors: &mut Vec<SyntaxError>,
) {
    let Some(list) = list else {
        return;
    };
    if literal
        .parent()
        .is_some_and(|p| ast::TypeItem::can_cast(p.kind()))
    {
        return;
    }
    errors.push(SyntaxError {
        message: "a generic binder is only supported on a `type` declaration's `struct`/`enum`"
            .to_owned(),
        range: list.syntax().text_range(),
        fix: None,
    });
}

/// `unsafe static x = 1;`: `unsafe` on a `static` with neither `extern`
/// nor `export` has nothing to vouch for.
fn reject_unmarked_vouch(item: &ast::StaticItem, errors: &mut Vec<SyntaxError>) {
    let Some(head) = item.head() else {
        return;
    };
    let Some(vouch) = head.unsafe_token() else {
        return;
    };
    if head.extern_token().is_some() || head.export_token().is_some() || parser_reported(item) {
        return;
    }
    errors.push(SyntaxError {
        message: UNSAFE_WITHOUT_MARKER.to_owned(),
        range: vouch.text_range(),
        fix: None,
    });
}

/// Whether the parser has already reported an unreadable item, so the
/// validator should not pile on.
fn parser_reported(item: &ast::StaticItem) -> bool {
    item.syntax()
        .children()
        .any(|child| child.kind() == SyntaxKind::ERROR)
}

/// The `unsafe` before an `extern` or `export` marker (G33), reporting
/// its absence with the fix that writes it.
fn require_vouch(
    head: &ast::ItemHead,
    marker: &SyntaxToken,
    errors: &mut Vec<SyntaxError>,
) -> Option<SyntaxToken> {
    let vouch = head.unsafe_token();
    if vouch.is_none() {
        let marker_text = marker.text();
        errors.push(SyntaxError {
            message: format!(
                "declaring an `{marker_text}` item is a VOUCH: write `unsafe` before \
                 `{marker_text}`"
            ),
            range: marker.text_range(),
            fix: Some(Fix {
                label: format!("Write `unsafe {marker_text}`"),
                edits: vec![TextEdit {
                    range: TextRange::empty(marker.text_range().start()),
                    insert: "unsafe ".to_owned(),
                }],
                new_files: Vec::new(),
            }),
        });
    }
    vouch
}

/// `unsafe extern static read: unsafe fn(u8.&raw, usize) -> isize;`
fn validate_extern_static(item: &ast::StaticItem, errors: &mut Vec<SyntaxError>) {
    let Some(head) = item.head() else {
        return;
    };
    let Some(marker) = head.extern_token() else {
        return;
    };
    if parser_reported(item) {
        return;
    }
    if item.is_const() {
        errors.push(const_marked(&head, &marker));
        return;
    }
    let vouch = require_vouch(&head, &marker, errors);
    validate_extern_provider(&head, &marker, errors);
    reject_misordered_head(&head, &marker, vouch.as_ref(), errors);
    if let Some(eq) = item.eq_token() {
        let end = item
            .body()
            .map(|body| body.syntax().text_range().end())
            .unwrap_or_else(|| eq.text_range().end());
        let range = TextRange::new(eq.text_range().start(), end);
        errors.push(SyntaxError {
            message: "an `extern` item has no initializer: the declaration is the \
                      whole contract, and an `extern` item sets nothing to anything"
                .to_owned(),
            range,
            fix: Some(Fix {
                label: "Remove the initializer".to_owned(),
                edits: vec![TextEdit {
                    // From the END OF THE DECLARATION — its annotation when
                    // it has one, its name otherwise. Cutting from the name
                    // would take the type with it, and the type is the whole
                    // contract.
                    range: TextRange::new(
                        item.ty()
                            .map(|ty| ty.syntax().text_range().end())
                            .or_else(|| item.name().map(|n| n.syntax().text_range().end()))
                            .unwrap_or_else(|| range.start()),
                        end,
                    ),
                    insert: String::new(),
                }],
                new_files: Vec::new(),
            }),
        });
    }
    // Everything below is about the CONTRACT, and only an item that
    // actually is `extern` has one: `extern static x: T = v;` is an
    // ordinary item with a written value (the value wins, the marker is
    // dropped), so refusing its annotation for having a `_` the body fills
    // — or for not being a function type — would be a sentence that is not
    // true of the program it is printed on.
    if !item.declares_extern() {
        return;
    }
    match item.ty() {
        Some(ty) => validate_extern_annotation(&ty, errors),
        None => errors.push(SyntaxError {
            message: "an `extern` item must declare its type: \
                      `unsafe extern(provider) static name: fn(...) -> T;`"
                .to_owned(),
            range: item
                .name()
                .map(|n| n.syntax().text_range())
                .unwrap_or_else(|| marker.text_range()),
            fix: None,
        }),
    }
}

/// `unsafe export("_start") static start = fn () -> () { ... };`: the
/// item's value is defined here and the host calls it by the written name.
/// The name is required (G33): renaming the item must not change what the
/// host finds.
fn validate_export_static(item: &ast::StaticItem, errors: &mut Vec<SyntaxError>) {
    let Some(head) = item.head() else {
        return;
    };
    let Some(marker) = head.export_token() else {
        return;
    };
    if parser_reported(item) {
        return;
    }
    if head.extern_token().is_some() {
        errors.push(SyntaxError {
            message: "an item is `extern` (the other side defines it) or `export` (this side \
                      defines it and the other side calls it), not both"
                .to_owned(),
            range: marker.text_range(),
            fix: None,
        });
        return;
    }
    if item.is_const() {
        errors.push(const_marked(&head, &marker));
        return;
    }
    let vouch = require_vouch(&head, &marker, errors);
    reject_misordered_head(&head, &marker, vouch.as_ref(), errors);
    let Some(list) = head.export_name() else {
        // The item's own name is the likely intent, and the one edit; an
        // unnamed item has none to offer.
        let fix = item.name().filter(|name| !name.is_hole()).map(|name| {
            let name = name.syntax().text().to_string();
            Fix {
                label: format!("Write `export(\"{name}\")`"),
                edits: vec![TextEdit {
                    range: TextRange::empty(marker.text_range().end()),
                    insert: format!("(\"{name}\")"),
                }],
                new_files: Vec::new(),
            }
        });
        errors.push(SyntaxError {
            message: EXPORT_NEEDS_NAME.to_owned(),
            range: marker.text_range(),
            fix,
        });
        return;
    };
    for (i, string) in list.strings().enumerate() {
        if i >= 1 {
            errors.push(SyntaxError {
                message: "an `export` item has one name: `export(\"name\")`".to_owned(),
                range: string.text_range(),
                fix: Some(Fix::removal(
                    format!("Remove {}", string.text()),
                    crate::list_element_range(string.clone()),
                )),
            });
        } else if string.text() == "\"\"" {
            errors.push(SyntaxError {
                message: "an `export` item's name cannot be empty".to_owned(),
                range: string.text_range(),
                fix: None,
            });
        }
    }
}

pub const EXPORT_NEEDS_NAME: &str =
    "an `export` item must name what the host calls it: `unsafe export(\"name\") static ...`";

/// `extern(provider[, "foreign name"])`: every `extern` item names who
/// provides it, with no default (E4), and at most one foreign name (E3).
/// The provider is a record literal or the name of a const holding one;
/// what the record says (its fields, a name's meaning) is hir's to judge,
/// since a name needs resolving. The foreign name is the other side's
/// spelling, so the only thing this side can judge is that it is there.
fn validate_extern_provider(
    head: &ast::ItemHead,
    marker: &SyntaxToken,
    errors: &mut Vec<SyntaxError>,
) {
    let Some(list) = head.extern_provider() else {
        errors.push(SyntaxError {
            message: EXTERN_NEEDS_PROVIDER.to_owned(),
            range: marker.text_range(),
            fix: None,
        });
        return;
    };
    // `extern "c"`, Rust's spelling.
    if let Some(string) = list.bare_string() {
        let record = format!("struct {{ lib = {} }}", string.text());
        errors.push(SyntaxError {
            message: format!(
                "an `extern` item's provider is a record in parentheses: `extern({record})`"
            ),
            range: list.syntax().text_range(),
            fix: Some(Fix {
                label: format!("Write `extern({record})`"),
                edits: vec![TextEdit {
                    // From `extern`'s end: the space before the string goes.
                    range: TextRange::new(
                        marker.text_range().end(),
                        list.syntax().text_range().end(),
                    ),
                    insert: format!("({record})"),
                }],
                new_files: Vec::new(),
            }),
        });
        return;
    }
    for (i, arg) in list.args().enumerate() {
        let range = arg.syntax().text_range();
        match i {
            0 => validate_provider_arg(&arg, errors),
            1 => match list.foreign_name() {
                Some(string) if string.text() == "\"\"" => errors.push(SyntaxError {
                    message: EXTERN_FOREIGN_NAME_EMPTY.to_owned(),
                    range,
                    fix: None,
                }),
                Some(_) => {}
                None => errors.push(SyntaxError {
                    message: EXTERN_FOREIGN_NAME_FORM.to_owned(),
                    range,
                    fix: None,
                }),
            },
            _ => {
                errors.push(SyntaxError {
                    message: "an `extern` item names a provider and at most one foreign name: \
                              `extern(provider, \"name\")`"
                        .to_owned(),
                    range,
                    fix: Some(Fix::removal(
                        format!("Remove `{}`", arg.syntax().text()),
                        crate::list_element_range(arg.syntax().clone()),
                    )),
                });
            }
        }
    }
}

/// The provider argument's form: a record literal, or one name (a const,
/// possibly imported). A string is the earlier spelling's provider, which
/// reads as a library's name, so the fix wraps it into the record.
fn validate_provider_arg(arg: &ast::Expr, errors: &mut Vec<SyntaxError>) {
    let range = arg.syntax().text_range();
    match arg {
        ast::Expr::RecordExpr(_) => {}
        ast::Expr::PathExpr(path) if path.plain_name().is_some() => {}
        ast::Expr::Literal(literal) if matches!(literal.kind(), Some(ast::LiteralKind::Str(_))) => {
            let record = format!("struct {{ lib = {} }}", literal.syntax().text());
            errors.push(SyntaxError {
                message: format!("an `extern` item's provider is a record: `{record}`"),
                range,
                fix: Some(Fix {
                    label: format!("Write `{record}`"),
                    edits: vec![TextEdit {
                        range,
                        insert: record,
                    }],
                    new_files: Vec::new(),
                }),
            });
        }
        _ => errors.push(SyntaxError {
            message: EXTERN_PROVIDER_FORM.to_owned(),
            range,
            fix: None,
        }),
    }
}

/// An `extern` item's foreign name written as `""`.
pub const EXTERN_FOREIGN_NAME_EMPTY: &str = "an `extern` item's foreign name cannot be empty";

/// An `extern` item's foreign name written as anything but a string.
pub const EXTERN_FOREIGN_NAME_FORM: &str =
    "an `extern` item's foreign name is a string literal: `extern(provider, \"name\")`";

/// What an `extern` item's provider argument may be.
pub const EXTERN_PROVIDER_FORM: &str = "an `extern` item's provider is a record literal, \
     `struct { lib = \"c\" }`, or the name of a const holding one";

/// The one sentence an `extern` item without a provider gets, here and from
/// every backstop that meets one.
pub const EXTERN_NEEDS_PROVIDER: &str =
    "an `extern` item must name its provider: `unsafe extern(struct { lib = \"c\" }) static ...`";

/// The rules an `extern` item's ANNOTATION answers to.
fn validate_extern_annotation(ty: &ast::Type, errors: &mut Vec<SyntaxError>) {
    match ty {
        ast::Type::FnType(fn_type) => {
            // NOTHING in the contract may be left to inference. A `_` in an
            // ordinary annotation names a type the body determines; an
            // `extern` item has no body, and this type is what the host is judged
            // against and what the backend emits — so an unwritten piece of
            // it is unwritten for good.
            for hole in fn_type
                .syntax()
                .descendants()
                .filter(|node| node.kind() == SyntaxKind::HOLE_TYPE)
            {
                errors.push(SyntaxError {
                    message: "an `extern` item's type must be written in full: the declaration \
                              is the whole contract, and there is no body for `_` to be \
                              inferred from"
                        .to_owned(),
                    range: hole.text_range(),
                    fix: None,
                });
            }
            if fn_type.ret_type().is_none() {
                let end = fn_type.syntax().text_range().end();
                errors.push(SyntaxError {
                    message: "an `extern` item's return type must be written: there is no body \
                              to infer it from"
                        .to_owned(),
                    range: fn_type.syntax().text_range(),
                    fix: Some(Fix {
                        label: "Write `-> ()`".to_owned(),
                        edits: vec![TextEdit {
                            range: TextRange::empty(end),
                            insert: " -> ()".to_owned(),
                        }],
                        new_files: Vec::new(),
                    }),
                });
            }
            if let Some(binder) = fn_type.generic_param_list() {
                errors.push(SyntaxError {
                    message: "an `extern` item cannot be generic: it has exactly one machine \
                              signature, and there is nothing to monomorphize it into"
                        .to_owned(),
                    range: binder.syntax().text_range(),
                    fix: None,
                });
            }
        }
        // `extern` DATA is newly expressible and is RESERVED (G22) —
        // parse-and-reserve, so granting it later deletes a diagnostic
        // instead of inventing a syntax.
        other => errors.push(SyntaxError {
            message: "`extern` data is not supported yet — an `extern` item must \
                      have a function type"
                .to_owned(),
            range: other.syntax().text_range(),
            fix: None,
        }),
    }
}

/// The one sentence every misplaced `extern` marker gets: the marker
/// declares a NAME the host provides a value for, and only a `static`
/// declares one of those.
const EXTERN_ONLY_ON_STATIC: &str =
    "only a `static` can be `extern`: an `extern` item declares one name with one type";

const EXPORT_ONLY_ON_STATIC: &str =
    "only a `static` can be `export`: an `export` item gives one value a name the host calls";

const UNSAFE_WITHOUT_MARKER: &str = "only an `extern` or `export` item can be `unsafe`: the marker \
     vouches for its declared signature or its exported name";

/// Rules that hold of EVERY fn type, wherever it is written — an `extern` item's
/// annotation is one fn type among many and gets no parameter grammar of
/// its own (its extra refusals are in [`validate_extern_static`]).
///
/// The colon-declared MEMBER signature is excused from one rule: its binder
/// is live (a trait requirement may be a generic fn).
fn validate_fn_type(fn_type: &ast::FnType, errors: &mut Vec<SyntaxError>) {
    // A `fn` with a body after a construction field's `:` is a literal kept
    // as an error node (the `:` error says what to write), not a fn type:
    // its parameters may well be named, its binder is live.
    if fn_type.syntax().parent().map(|p| p.kind()) == Some(SyntaxKind::ERROR) {
        return;
    }
    match fn_type.param_list() {
        Some(list) => {
            for param in list.params() {
                reject_fn_type_param_pattern(&param, errors);
            }
        }
        None => errors.push(SyntaxError {
            message: "expected `(`: function types are written `fn(...) -> ...`".to_owned(),
            range: fn_head(fn_type),
            fix: None,
        }),
    }
    let is_member_signature =
        fn_type.syntax().parent().map(|p| p.kind()) == Some(SyntaxKind::MEMBER);
    // A generic function is declared by an ITEM; a type mentions instances
    // of one. (An `extern` item's own version of this refusal says more and fires
    // instead — see `validate_extern_static`.)
    let is_extern_annotation = fn_type
        .syntax()
        .parent()
        .and_then(ast::StaticItem::cast)
        .is_some_and(|item| item.is_extern());
    if let Some(binder) = fn_type.generic_param_list()
        && !is_extern_annotation
        && !is_member_signature
    {
        errors.push(SyntaxError {
            message: "a function type has no generic binder: a generic function is \
                      declared by an item, and a type names one of its instances"
                .to_owned(),
            range: binder.syntax().text_range(),
            fix: None,
        });
    }
}

/// A fn type's head: its start through `fn` and the binder, where the `(`
/// was wanted.
fn fn_head(fn_type: &ast::FnType) -> TextRange {
    let start = fn_type.syntax().text_range().start();
    let end = match fn_type.generic_param_list() {
        Some(binder) => Some(binder.syntax().text_range().end()),
        None => fn_type.fn_token().map(|t| t.text_range().end()),
    };
    TextRange::new(start, end.unwrap_or(start))
}

/// A fn type's parameter is a bare type: a leading `mut`, a `name:` or a
/// pattern before a `:` (`struct { x }: T`) is refused. The fix keeps only
/// the type after it; with none (`x:`) there is no fix.
fn reject_fn_type_param_pattern(param: &ast::Param, errors: &mut Vec<SyntaxError>) {
    // The refused part ends at the (last) `:`, or at a `mut` written alone.
    let Some(end) =
        (param.colon_token().or_else(|| param.mut_token())).map(|t| t.text_range().end())
    else {
        return;
    };
    let start = param.syntax().text_range().start();
    let fix = param.ty().map(|ty| Fix {
        label: "Keep only the type".to_owned(),
        edits: vec![TextEdit {
            range: TextRange::new(start, ty.syntax().text_range().start()),
            insert: String::new(),
        }],
        new_files: Vec::new(),
    });
    errors.push(SyntaxError {
        message: FN_TYPE_PARAM_IS_BARE.to_owned(),
        range: TextRange::new(start, end),
        fix,
    });
}

const FN_TYPE_PARAM_IS_BARE: &str =
    "a function type's parameters are bare types, not patterns: write `fn(usize, str)`";

/// `unsafe unsafe extern static`, `static const`: each marker and keyword
/// is written once, and an item has one keyword. One error per extra token,
/// its fix removing it.
fn validate_item_head(head: &ast::ItemHead, errors: &mut Vec<SyntaxError>) {
    let is_keyword = |t: &SyntaxToken| !ast::is_item_marker(t.kind());
    for (i, token) in head.tokens().enumerate() {
        let earlier = || head.tokens().take(i);
        let message = if earlier().any(|t| t.kind() == token.kind()) {
            format!("`{}` is written once, not twice", token.text())
        } else if let Some(keyword) = earlier().find(is_keyword).filter(|_| is_keyword(&token)) {
            format!(
                "`{}` after `{}`: an item has one keyword",
                token.text(),
                keyword.text()
            )
        } else {
            continue;
        };
        // A repeated `extern` or `export` takes its string list with it.
        let last: SyntaxElement = match token.next_sibling_or_token() {
            Some(next)
                if matches!(
                    next.kind(),
                    SyntaxKind::EXTERN_PROVIDER | SyntaxKind::EXPORT_NAME
                ) =>
            {
                next
            }
            _ => token.clone().into(),
        };
        // Remove a space next to it too, or the fix leaves two. The last
        // token of the head has its space outside the head, so take the one
        // before it.
        let space = |it: Option<SyntaxElement>| it.filter(|it| it.kind() == SyntaxKind::WHITESPACE);
        let remove = match (
            space(last.next_sibling_or_token()),
            space(token.prev_sibling_or_token()),
        ) {
            (Some(next), _) => TextRange::new(token.text_range().start(), next.text_range().end()),
            (None, Some(prev)) => {
                TextRange::new(prev.text_range().start(), last.text_range().end())
            }
            (None, None) => TextRange::new(token.text_range().start(), last.text_range().end()),
        };
        errors.push(SyntaxError {
            message,
            range: token.text_range(),
            fix: Some(Fix {
                label: format!("Remove `{}`", token.text()),
                edits: vec![TextEdit {
                    range: remove,
                    insert: String::new(),
                }],
                new_files: Vec::new(),
            }),
        });
    }
}

/// `extern` or `export` on a `const`: the marked item is a `static`.
fn const_marked(head: &ast::ItemHead, marker: &SyntaxToken) -> SyntaxError {
    let fix = head.kind().map(|keyword| Fix {
        label: "Change `const` to `static`".to_owned(),
        edits: vec![TextEdit {
            range: keyword.text_range(),
            insert: "static".to_owned(),
        }],
        new_files: Vec::new(),
    });
    SyntaxError {
        message: match marker.kind() {
            SyntaxKind::EXPORT_KW => EXPORT_ONLY_ON_STATIC,
            _ => EXTERN_ONLY_ON_STATIC,
        }
        .to_owned(),
        range: marker.text_range(),
        fix,
    }
}

/// `extern unsafe static`, `static unsafe extern`, `static export(..)`: the
/// head reads in one order, the markers before the keyword and `unsafe`
/// first. One error for the whole head, its fix rewriting the head in that
/// order.
fn reject_misordered_head(
    head: &ast::ItemHead,
    marker: &SyntaxToken,
    vouch: Option<&SyntaxToken>,
    errors: &mut Vec<SyntaxError>,
) {
    let Some(keyword) = head.kind() else {
        return;
    };
    let start = |token: &SyntaxToken| token.text_range().start();
    let in_order =
        start(marker) < start(&keyword) && vouch.is_none_or(|vouch| start(vouch) < start(marker));
    if in_order {
        return;
    }
    // The marker's list rides with it.
    let list = match marker.kind() {
        SyntaxKind::EXPORT_KW => head.export_name().map(|it| it.syntax().clone()),
        _ => head.extern_provider().map(|it| it.syntax().clone()),
    };
    let marked = format!(
        "{}{}",
        marker.text(),
        list.map(|list| list.text().to_string()).unwrap_or_default()
    );
    let ordered = match vouch {
        Some(_) => format!("unsafe {marked} {}", keyword.text()),
        None => format!("{marked} {}", keyword.text()),
    };
    let message = format!(
        "the markers come first, `unsafe` before `{}`: write `{ordered}`",
        marker.text()
    );
    errors.push(SyntaxError {
        message,
        range: head.syntax().text_range(),
        fix: Some(Fix {
            label: format!("Write `{ordered}`"),
            edits: vec![TextEdit {
                range: head.syntax().text_range(),
                insert: ordered,
            }],
            new_files: Vec::new(),
        }),
    });
}

/// Rejects `unsafe`, `extern` or `export` on a `type` or `trait` item, reporting one
/// marker: `extern` or `export` if written, which says more than the vouch.
/// A trait's `unsafe requires` is inside `REQUIRES_DEF`, not here.
fn reject_markers(head: Option<ast::ItemHead>, errors: &mut Vec<SyntaxError>) {
    let Some(token) = head.and_then(|head| {
        (head.markers())
            .find(|t| t.kind() != SyntaxKind::UNSAFE_KW)
            .or_else(|| head.unsafe_token())
    }) else {
        return;
    };
    let message = match token.kind() {
        SyntaxKind::EXTERN_KW => EXTERN_ONLY_ON_STATIC,
        SyntaxKind::EXPORT_KW => EXPORT_ONLY_ON_STATIC,
        _ => UNSAFE_WITHOUT_MARKER,
    };
    errors.push(SyntaxError {
        message: message.to_owned(),
        range: token.text_range(),
        fix: None,
    });
}

/// The grammar parses any expression where the language requires a block;
/// reject the superset with a wrap-in-braces fix.
fn require_block(expr: &ast::Expr, rule: &str, errors: &mut Vec<SyntaxError>) {
    if matches!(expr, ast::Expr::BlockExpr(_)) {
        return;
    }
    let range = expr.syntax().text_range();
    errors.push(SyntaxError {
        message: format!("{rule}; wrap this expression in `{{ }}`"),
        range,
        fix: Some(Fix {
            label: "Wrap in `{ }`".to_owned(),
            edits: vec![
                TextEdit {
                    range: TextRange::empty(range.start()),
                    insert: "{ ".to_owned(),
                },
                TextEdit {
                    range: TextRange::empty(range.end()),
                    insert: " }".to_owned(),
                },
            ],
            new_files: Vec::new(),
        }),
    });
}

/// `mut x = pattern`: the field name only selects the field, so `mut` has
/// no binding to mark; the pattern's own binders take it (`x = mut y`).
fn reject_mut_on_field_with_pattern(field: &ast::RecordPatField, errors: &mut Vec<SyntaxError>) {
    let (Some(mut_token), Some(eq)) = (field.mut_token(), field.eq_token()) else {
        return;
    };
    let remove_mut = TextEdit {
        range: TextRange::new(
            mut_token.text_range().start(),
            field
                .field_name()
                .map_or(mut_token.text_range().end(), |n| {
                    n.syntax().text_range().start()
                }),
        ),
        insert: String::new(),
    };
    // A plain binder after `=` takes the `mut` instead.
    let (label, edits) = match field.pat() {
        Some(ast::Pat::BindPat(bind)) if bind.mut_token().is_none() => (
            "Move `mut` to the binding",
            vec![
                remove_mut,
                TextEdit {
                    range: TextRange::empty(bind.syntax().text_range().start()),
                    insert: "mut ".to_owned(),
                },
            ],
        ),
        _ => ("Remove `mut`", vec![remove_mut]),
    };
    errors.push(SyntaxError {
        message: "`mut` marks a binding, and `name = pattern` binds nothing itself; \
                  put `mut` on a binding inside the pattern (`x = mut y`), or drop it"
            .to_owned(),
        range: TextRange::new(mut_token.text_range().start(), eq.text_range().end()),
        fix: Some(Fix {
            label: label.to_owned(),
            edits,
            new_files: Vec::new(),
        }),
    });
}

/// The layout rules a fixed layout can name.
pub const LAYOUT_RULES: &[&str] = &["ordered"];

/// `struct(ordered)` or `enum(ordered, Tag)` with no payload on any variant,
/// as a `type` declaration's literal.
fn validate_layout_clause(layout: &ast::LayoutClause, errors: &mut Vec<SyntaxError>) {
    if let Some(rule) = layout.rule_token()
        && !LAYOUT_RULES.contains(&rule.text())
    {
        errors.push(SyntaxError {
            message: format!(
                "`{}` is not a layout rule; the one rule is `ordered`",
                rule.text()
            ),
            range: rule.text_range(),
            fix: Some(Fix {
                label: "Write `ordered`".to_owned(),
                edits: vec![TextEdit {
                    range: rule.text_range(),
                    insert: "ordered".to_owned(),
                }],
                new_files: Vec::new(),
            }),
        });
    }
    let Some(owner) = layout.syntax().parent() else {
        return;
    };
    if owner
        .parent()
        .is_none_or(|item| item.kind() != SyntaxKind::TYPE_ITEM)
    {
        // A layout fixes a declared type; a record value takes its type's.
        errors.push(SyntaxError {
            message: "a layout belongs on a `type` declaration's literal: \
                      `type T = struct(ordered) { .. }`"
                .to_owned(),
            range: layout.syntax().text_range(),
            fix: Some(Fix {
                label: "Remove the layout".to_owned(),
                edits: vec![TextEdit {
                    range: layout.syntax().text_range(),
                    insert: String::new(),
                }],
                new_files: Vec::new(),
            }),
        });
        return;
    }
    if ast::RecordExpr::can_cast(owner.kind()) {
        if let Some(tag) = layout.tag_type() {
            // From the comma after the rule to the end of the tag.
            let start = (tag.syntax().siblings_with_tokens(rowan::Direction::Prev))
                .find(|it| it.kind() == SyntaxKind::COMMA)
                .map_or(tag.syntax().text_range().start(), |comma| {
                    comma.text_range().start()
                });
            let range = TextRange::new(start, tag.syntax().text_range().end());
            errors.push(SyntaxError {
                message: "a `struct` has no tag type; only an `ordered` enum names one".to_owned(),
                range: tag.syntax().text_range(),
                fix: Some(Fix {
                    label: "Remove the tag type".to_owned(),
                    edits: vec![TextEdit {
                        range,
                        insert: String::new(),
                    }],
                    new_files: Vec::new(),
                }),
            });
        }
    } else if let Some(en) = ast::EnumExpr::cast(owner) {
        if layout.tag_type().is_none() {
            errors.push(SyntaxError {
                message: "an `ordered` enum names its tag type: `enum(ordered, u8)`".to_owned(),
                range: layout.syntax().text_range(),
                fix: None,
            });
        }
        for variant in en.variants() {
            if let Some(payload) = variant.payload_types().next() {
                errors.push(SyntaxError {
                    message: "a variant of an `ordered` enum carries no payload".to_owned(),
                    range: payload.syntax().text_range(),
                    fix: None,
                });
            }
        }
    }
}
