//! The Must grammar, written against `Parser`. Resilience rules:
//! the parser never bails; unexpected tokens end up wrapped in `ERROR` nodes;
//! sub-parsers refuse to consume tokens their caller can recover on.

use crate::BRACE_RULE;
use crate::SyntaxKind;
use crate::SyntaxKind::*;
use crate::parser::{CompletedMarker, Parser};

/// Tokens an expression parser must not consume on error: the enclosing
/// construct knows what to do with them.
fn at_expr_recovery(p: &Parser<'_>) -> bool {
    // Not `UNSAFE_KW`: `unsafe { ... }` is also an expression.
    matches!(
        p.current(),
        EOF | R_BRACE
            | R_PAREN
            | R_BRACKET
            | SEMICOLON
            | COMMA
            | CONST_KW
            | USE_KW
            | LET_KW
            | ELSE_KW
            | WITH_KW
            | ONLY_KW
            | IMPL_KW
            | FOR_KW
    ) || only_starts_item(p.current())
}

/// THE BRACE RULE, asked of the TOKEN: a value that already ended in `}`
/// closes itself, so the separator that would have ended it is not demanded.
/// `item`, `member` and `expr_stmt_or_tail` ask this one question at three
/// levels, so every brace-ended form — `fn () { }`, `struct { a = 1 }`,
/// `enum { A }`, `if`, `match`, `loop`, `unsafe { ... }`, a bare block —
/// self-terminates, and any added later does so with no edit here.
/// `match_arm` is the fourth site and spells it itself: an arm's separator
/// is `,`, and an arm body ends in a real `}` or not at all, so it asks
/// `R_BRACE` alone rather than this function's `SEMICOLON` half.
///
/// `SEMICOLON` as the previous token can only come from broken nesting (an
/// unclosed block that swallowed one). Demanding another `;` against it is
/// pure noise, so it answers yes too. At the statement level that half is
/// INERT and kept for parity: `builder::error` already drops an after-prev
/// report whose anchor token carries an error, and an unclosed block has
/// reported "expected `}`" against that `;` first — so the answer is one
/// rule, asked the same way, at all three levels rather than two spellings
/// of nearly the same rule.
fn value_closed_itself(p: &Parser<'_>) -> bool {
    matches!(p.prev(), Some(R_BRACE | SEMICOLON))
}

pub(crate) fn source_file(p: &mut Parser<'_>) {
    let m = p.start();
    while !p.at(EOF) {
        match p.current() {
            kind if only_starts_item(kind) || matches!(kind, CONST_KW | UNSAFE_KW) => item(p),
            USE_KW => use_item(p),
            _ => p.err_and_bump(
                "expected an item (`static`, `const`, `type`, `trait`, `extern`, `export`, `unsafe` or `use`)",
            ),
        }
    }
    m.complete(p, SOURCE_FILE);
}

fn item(p: &mut Parser<'_>) {
    let m = p.start();
    let head = item_head(p);
    // `type Foo = expr;` shares the whole item shape with `static`/`const`
    // (superset parsing: a `: Type` annotation on a `type` item parses too;
    // validation rejects it with a removal fix). Only the node kind — and
    // for `trait` items the RHS grammar — differs.
    let node = match head.kind {
        Some(TYPE_KW) => TYPE_ITEM,
        Some(TRAIT_KW) => TRAIT_ITEM,
        _ => STATIC_ITEM,
    };
    if head.kind.is_none() {
        // A marker with no item keyword after it (`extern fn g(...)`, a lone
        // `unsafe`): report once and take the rest of the item as `ERROR`.
        p.error(if head.is_extern {
            "expected `static` after `extern`: an `extern` item declares one name with one type"
        } else if head.is_export {
            "expected `static` after `export`: an `export` item gives one value a name the host calls"
        } else {
            "expected `extern` or `export` after `unsafe`: the marker vouches for an \
             `extern` item's declared signature or an `export` item's name"
        });
        let e = p.start();
        while !p.at(EOF) && !p.at(SEMICOLON) && !at_item_recovery(p) {
            p.bump_any();
        }
        e.complete(p, ERROR);
        p.eat(SEMICOLON);
        m.complete(p, node);
        return;
    }
    let is_extern = head.is_extern;
    name_or_hole(p, "expected a name for the item");
    if p.eat(COLON) {
        type_(p);
    }
    let has_eq = p.eat(EQ);
    if has_eq || (node == TRAIT_ITEM && at_trait_constructor(p)) {
        if node == TRAIT_ITEM {
            trait_rhs(p, has_eq);
        } else if node == TYPE_ITEM && p.at(STRUCT_KW) && at_type_literal_head(p) {
            record_expr(p, FieldShape::Type);
        } else {
            expr(p);
        }
        trailing_clauses(p);
        if value_closed_itself(p) {
            p.eat(SEMICOLON);
        } else {
            p.expect_after_prev(SEMICOLON);
        }
    } else if is_extern {
        // THE DECLARATION IS THE WHOLE CONTRACT: an `extern` item sets nothing to
        // anything — it promises that a name of this type exists, and the
        // linker (or the host, or the environment) is what provides it. So
        // there is no `=` to demand, and the `;` closes the item. The
        // trailing clauses still parse here: an `extern` item is the fifth item
        // head, and a clause written on one earns the same one-sentence
        // refusal the other four give instead of a parse cascade.
        trailing_clauses(p);
        p.expect_after_prev(SEMICOLON);
    } else {
        p.error("expected `=` followed by the item's value");
        p.eat(SEMICOLON);
    }
    m.complete(p, node);
}

/// `use dir::file::name;` or `use file::{a, b as c};`
fn use_item(p: &mut Parser<'_>) {
    let m = p.start();
    p.bump(USE_KW);
    let mut segments = 0;
    while p.at(IDENT) && p.nth(1) == COLON2 {
        name_ref(p);
        p.bump(COLON2);
        segments += 1;
    }
    if segments == 0 {
        p.error("expected a file to import from, followed by `::`");
    }
    if p.at(L_BRACE) {
        p.bump(L_BRACE);
        let ends_list =
            |p: &Parser<'_>| p.at(EOF) || p.at(R_BRACE) || p.at(SEMICOLON) || at_item_recovery(p);
        while !ends_list(p) {
            if p.at(IDENT) {
                use_name(p);
            } else {
                p.err_and_bump("expected a name to import");
            }
            if !ends_list(p) {
                p.expect(COMMA, "`,` or `}`");
            }
        }
        p.expect_after_prev(R_BRACE);
    } else if p.at(IDENT) {
        use_name(p);
    } else if segments > 0 {
        p.error("expected a name to import, or `{` and a list of them");
    }
    p.expect_after_prev(SEMICOLON);
    m.complete(p, USE_ITEM);
}

/// `name` or `name as other`.
fn use_name(p: &mut Parser<'_>) {
    let m = p.start();
    name_ref(p);
    if p.eat(AS_KW) {
        if p.at(IDENT) {
            let nm = p.start();
            p.bump(IDENT);
            nm.complete(p, NAME);
        } else {
            p.error("expected a name after `as`");
        }
    }
    m.complete(p, USE_NAME);
}

/// The clauses that trail an item's head: attachment `with`-chains
/// (`type X = struct { ... } with { elements } with { ... };`, TR01) and
/// the capability CEILING `only move` (G21), in either order
/// (`} only move with { ... }` and `} with { ... } only move` both parse)
/// — one loop, so the pair reads as a pair and no order is privileged by
/// the grammar.
///
/// An element written without its group (`type P = struct { ... } impl
/// Self { ... };`) is superset too: validation reports the missing
/// `with { ... }`, instead of an "expected an item" cascade.
///
/// Superset on every item head, `extern` included: validation rejects a
/// clause wherever it is not at home, in that head's own words. An `extern` item
/// is why this is a function and not a loop written once — it has no
/// `= rhs` for a clause to trail, so it needs the same call from its own
/// arm.
fn trailing_clauses(p: &mut Parser<'_>) {
    let at_element = |p: &Parser<'_>| {
        p.at(IMPL_KW) || p.at(FOR_KW) || (p.at(UNSAFE_KW) && matches!(p.nth(1), IMPL_KW | FOR_KW))
    };
    while p.at(WITH_KW) || p.at(ONLY_KW) || at_element(p) || p.at_word("without") {
        if p.at(WITH_KW) {
            with_group(p);
        } else if at_element(p) {
            element(p);
        } else if p.at(ONLY_KW) {
            only_clause(p);
        } else {
            retired_without_clause(p);
        }
    }
}

// ---- trait declarations (sealed trait-syntax grammar, TR01) ------------

/// The RHS of a `trait` item: the `requires` constructor
/// (`requires ::<binders>? clause,* { member* }`, optionally
/// `unsafe`-headed) or a trait-alias composition (`Eq + PartialOrd` —
/// parse-and-reserve). Only the plain non-generic `requires { ... }` form
/// is semantically supported; binders, clauses, `unsafe` and aliases
/// parse cleanly and are rejected by validation.
fn trait_rhs(p: &mut Parser<'_>, has_eq: bool) {
    if at_trait_constructor(p) {
        requires_def(p, has_eq);
        return;
    }
    // Alias RHS: `Trait + Trait + ...` — reserved.
    let m = p.start();
    if p.at(IDENT) {
        type_(p);
        while p.eat(PLUS) {
            type_(p);
        }
    } else {
        p.error("expected `requires { ... }` or a trait-alias composition");
    }
    m.complete(p, TRAIT_ALIAS);
}

/// At `unsafe? requires` or `unsafe? {`: a trait constructor, its
/// `requires` possibly missing.
fn at_trait_constructor(p: &Parser<'_>) -> bool {
    let n = usize::from(p.at(UNSAFE_KW));
    matches!(p.nth(n), REQUIRES_KW | L_BRACE)
}

/// `unsafe? requires ::<binders>? clause,* { member* }` — the trait
/// constructor. Clauses (`Self: Iterator`) constrain like a `with`
/// clause; the brace holds the requirement members (the shared member
/// grammar: colon-declares are the live form, equals-defines are
/// reserved defaults).
fn requires_def(p: &mut Parser<'_>, has_eq: bool) {
    let m = p.start();
    // A missing `=` or `requires` is one error at the first gap, and the
    // constructor parses as if both were there.
    if !has_eq {
        let at_unsafe = p.at(UNSAFE_KW);
        let keyword_missing = p.nth(usize::from(at_unsafe)) != REQUIRES_KW;
        let (label, insert) = match (at_unsafe, keyword_missing) {
            (false, false) => ("Insert `=`", "= requires"),
            (false, true) => ("Insert `= requires`", "= requires {"),
            (true, false) => ("Insert `=`", "= unsafe"),
            (true, true) => ("Insert `= requires`", "= unsafe requires"),
        };
        p.error_replacing_current(
            "expected `=`: a trait is declared `trait Name = requires { ... }`",
            label,
            insert,
        );
    }
    p.eat(UNSAFE_KW);
    if !p.eat(REQUIRES_KW) && has_eq {
        p.error_replacing_current(
            "expected `requires` before `{`: a trait lists its members in `requires { ... }`",
            "Insert `requires`",
            "requires {",
        );
    }
    if p.at(COLON2) && p.nth(1) == L_ANGLE {
        generic_param_list(p);
    }
    // Supertrait clauses: `Self: Bound + Bound, ...` — each opens with an
    // IDENT (the brace opens the member block, so the boundary is
    // token-recognizable).
    while p.at(IDENT) {
        requires_clause(p);
        if !p.at(L_BRACE) && !p.eat(COMMA) {
            break;
        }
    }
    if p.at(L_BRACE) {
        p.bump(L_BRACE);
        while !p.at(R_BRACE) && !p.at(EOF) {
            if at_member_recovery(p) {
                break;
            }
            let before = p.pos();
            member(p);
            if p.pos() == before {
                p.err_and_bump("expected a member");
            }
        }
        p.expect_after_prev(R_BRACE);
    } else {
        p.error("expected `{` followed by the trait's members");
    }
    m.complete(p, REQUIRES_DEF);
}

/// One supertrait clause: `Self: Bound + Bound` (parse-and-reserve).
fn requires_clause(p: &mut Parser<'_>) {
    let m = p.start();
    name_ref(p);
    if p.eat(COLON) {
        type_(p);
        while p.eat(PLUS) {
            type_(p);
        }
    } else {
        p.error("expected `:` after the clause's name");
    }
    m.complete(p, REQUIRES_CLAUSE);
}

// ---- attachment `with`-chains (sealed trait-syntax grammar, TR01) ------
//
// `with { impl Self { members } }` (inherent members) and `with { impl
// Trait { members } }` / `with { impl Type { members } }` (trait impls,
// at either home) are semantically supported; the FULL element grammar
// parses cleanly — element boundaries recognizable from tokens alone,
// heads readable while member bodies stay ordinary expressions — with
// modifier heads, markers and generic-owner impls rejected by validation
// ("not supported yet", the house parse-and-reserve pattern).

/// `with ::<binders>? clause,* { element* }` — one attachment group. The
/// turbofish DECLARES fresh binders, a clause CONSTRAINS (`T: Bound`) or
/// PINS (`T = usize`) an in-scope name; both are reserved (only the plain
/// `with { ... }` form is supported). The brace holds the group's
/// elements.
fn with_group(p: &mut Parser<'_>) {
    let m = p.start();
    p.bump(WITH_KW);
    if p.at(COLON2) && p.nth(1) == L_ANGLE {
        generic_param_list(p);
    }
    // Clause list: `T: Bound + Bound, U = usize, @b: @a, ...` — each clause
    // opens with an IDENT or a region (the brace opens the element block, so
    // the boundary is token-recognizable).
    while p.at(IDENT) || p.at(REGION_IDENT) {
        with_clause(p);
        if !p.at(L_BRACE) && !p.eat(COMMA) {
            break;
        }
    }
    if p.at(L_BRACE) {
        element_block(p);
    } else {
        p.error("expected `{` followed by the group's elements");
    }
    m.complete(p, WITH_GROUP);
}

/// One group clause: `T: Bound + Bound` (constrain), `T = usize` (pin), or
/// the outlives form `@b: @a + @c` (constrain, region-headed — a region
/// head takes only region bounds). Reserved (only plain groups are
/// supported).
fn with_clause(p: &mut Parser<'_>) {
    let m = p.start();
    if p.at(REGION_IDENT) {
        p.bump(REGION_IDENT);
        if p.eat(COLON) {
            region_bound(p);
            while p.eat(PLUS) {
                region_bound(p);
            }
        } else {
            p.error("expected `:` followed by the regions `@…` must outlive");
        }
        m.complete(p, WITH_CLAUSE);
        return;
    }
    name_ref(p);
    if p.eat(COLON) {
        type_(p);
        while p.eat(PLUS) {
            type_(p);
        }
    } else if p.eat(EQ) {
        type_(p);
    } else {
        p.error("expected `:` (constrain) or `=` (pin) after the clause's name");
    }
    m.complete(p, WITH_CLAUSE);
}

/// `{ element* }` — a group's (or modifier head's) element block.
fn element_block(p: &mut Parser<'_>) {
    p.bump(L_BRACE);
    while !p.at(R_BRACE) && !p.at(EOF) {
        if at_item_recovery(p) {
            break;
        }
        let before = p.pos();
        element(p);
        if p.pos() == before {
            p.err_and_bump("expected an element (`impl`, `unsafe` or `for`)");
        }
    }
    p.expect_after_prev(R_BRACE);
}

/// What [`item_head`] read: the parser's summary of the `ITEM_HEAD` it built.
struct ParsedHead {
    /// The first `static`, `const`, `type` or `trait`, which picks the
    /// item's kind; `None` when only markers were written.
    kind: Option<SyntaxKind>,
    is_extern: bool,
    is_export: bool,
}

/// `unsafe extern static`: the markers and the item keyword, as one
/// `ITEM_HEAD`. Markers and keywords parse in any order and any number, so
/// the tree always reads; the first keyword picks the item's kind, and
/// validation judges the head.
fn item_head(p: &mut Parser<'_>) -> ParsedHead {
    let m = p.start();
    let mut head = ParsedHead {
        kind: None,
        is_extern: false,
        is_export: false,
    };
    loop {
        match p.current() {
            UNSAFE_KW => {}
            EXTERN_KW => {
                head.is_extern = true;
                p.bump_any();
                if p.at(L_PAREN) {
                    extern_provider(p);
                } else if p.at(STRING) {
                    // `extern "p"`, Rust's spelling: kept as the provider so
                    // validation can offer the parentheses.
                    let m = p.start();
                    p.bump_any();
                    m.complete(p, EXTERN_PROVIDER);
                }
                continue;
            }
            EXPORT_KW => {
                head.is_export = true;
                p.bump_any();
                if p.at(L_PAREN) {
                    export_name(p);
                }
                continue;
            }
            STATIC_KW | CONST_KW | TYPE_KW | TRAIT_KW => {
                head.kind.get_or_insert(p.current());
            }
            _ => break,
        }
        p.bump_any();
    }
    m.complete(p, ITEM_HEAD);
    head
}

/// `(wasi, "fd_read")`: who provides an `extern` item (a const record such
/// as `struct { lib = "c" }`, or a name for one), and optionally the name it
/// goes by there (E1–E3). Superset-parsed as a comma-separated list of
/// expressions; validation judges how many and of what shape, hir what a
/// name means.
fn extern_provider(p: &mut Parser<'_>) {
    marker_list(p, EXTERN_PROVIDER, EXPECTED_PROVIDER, at_expr_start, |p| {
        expr(p);
    });
}

/// `("_start")`: the name the host calls an `export` item by.
/// Superset-parsed as a comma-separated list of string literals;
/// validation judges how many.
fn export_name(p: &mut Parser<'_>) {
    marker_list(
        p,
        EXPORT_NAME,
        EXPECTED_EXPORT_STRING,
        |p| p.at(STRING),
        |p| {
            p.bump_any();
        },
    );
}

/// The parenthesized list a head marker carries, as a node of `kind`: a
/// comma-separated list of what `at_element` recognizes and `element`
/// parses. The list ends at `)`, or where an item or the `static` it
/// marks begins.
fn marker_list(
    p: &mut Parser<'_>,
    kind: SyntaxKind,
    expected: &str,
    at_element: fn(&Parser<'_>) -> bool,
    element: fn(&mut Parser<'_>),
) {
    let m = p.start();
    p.bump(L_PAREN);
    let mut first = true;
    loop {
        if p.at(R_PAREN) && !first {
            // A trailing comma.
            break;
        } else if p.at(R_PAREN) || p.at(COMMA) {
            p.error(expected);
        } else if p.at(EOF) || at_item_recovery(p) || p.at(STATIC_KW) || p.at(SEMICOLON) {
            p.error(expected);
            break;
        } else if at_element(p) {
            element(p);
        } else {
            p.err_and_bump(expected);
        }
        first = false;
        if !p.eat(COMMA) {
            break;
        }
    }
    p.expect_after_prev(R_PAREN);
    m.complete(p, kind);
}

const EXPECTED_PROVIDER: &str = "expected the provider (`struct { lib = \"c\" }`, or a const \
     naming one), then optionally the item's foreign name as a string literal";

const EXPECTED_EXPORT_STRING: &str =
    "expected a string literal: the name the host calls this item by";

/// Whether the current token can only mean an enclosing item continues.
/// The one item-keyword recovery set, asked wherever a nested construct
/// has to give up (the element loop, an arm body's skip): nothing
/// element-shaped and nothing expression-shaped starts with an item
/// keyword, so a copy of this list is only a chance for two copies to
/// disagree.
///
/// `unsafe` counts only before a vouched marker ([`at_vouched_item`]): a
/// bare `unsafe` in a `with` group is the `unsafe impl`/`unsafe for`
/// modifier ([`element`]).
fn at_item_recovery(p: &Parser<'_>) -> bool {
    only_starts_item(p.current())
        || matches!(p.current(), LET_KW | CONST_KW | USE_KW)
        || at_vouched_item(p)
}

/// Whether the parser is at `unsafe extern` or `unsafe export`: the one
/// place `unsafe` starts an item (G33) rather than an expression or a
/// modifier.
fn at_vouched_item(p: &Parser<'_>) -> bool {
    p.at(UNSAFE_KW) && matches!(p.nth(1), EXTERN_KW | EXPORT_KW)
}

/// Whether `kind` is a keyword that can only start an item: `static`,
/// `type`, `trait`, `extern` or `export`.
fn only_starts_item(kind: SyntaxKind) -> bool {
    matches!(kind, STATIC_KW | TYPE_KW | TRAIT_KW | EXTERN_KW | EXPORT_KW)
}

/// The member-loop recovery set: like [`at_item_recovery`] minus the
/// member-shaped keyword openers — `type Item ...;` and `const N: usize;`
/// are (reserved) members, so those prefixes stay inside the body.
fn at_member_recovery(p: &Parser<'_>) -> bool {
    (only_starts_item(p.current()) && !p.at(TYPE_KW))
        || p.at(LET_KW)
        || (p.at(CONST_KW) && !(p.nth(1) == IDENT && p.nth(2) == COLON))
}

/// One element of a `with` group: an `impl` element, or a modifier head
/// (`unsafe`, `for ⟨Type⟩`) applying to the next element or a brace group
/// (TR01; composition is `for` outside `unsafe`). Both modifier heads are
/// reserved — the one supported form is the plain `impl` element.
fn element(p: &mut Parser<'_>) {
    match p.current() {
        IMPL_KW => impl_element(p),
        UNSAFE_KW => {
            let m = p.start();
            p.bump(UNSAFE_KW);
            element_or_group(p);
            m.complete(p, UNSAFE_ELEMENT);
        }
        FOR_KW => {
            let m = p.start();
            p.bump(FOR_KW);
            type_(p);
            element_or_group(p);
            m.complete(p, FOR_ELEMENT);
        }
        SEMICOLON => p.bump_any(),
        _ => {}
    }
}

/// A modifier head's payload: the next element, or `{ element* }`.
fn element_or_group(p: &mut Parser<'_>) {
    if p.at(L_BRACE) {
        element_block(p);
    } else if matches!(p.current(), IMPL_KW | UNSAFE_KW | FOR_KW) {
        element(p);
    } else {
        p.error("expected an element (`impl`, `unsafe` or `for`) or `{`");
    }
}

/// `impl ⟨head⟩ { member* }` (or the body-elided marker form
/// `impl ⟨head⟩;`). The head is a type mention: `Self` (inherent) or a
/// bare trait/type name (a trait impl) is supported; a generic-owner
/// name or a marker is superset-parsed and rejected by validation, a
/// missing head included (where the owner says whether `Self` fits).
fn impl_element(p: &mut Parser<'_>) {
    let m = p.start();
    p.bump(IMPL_KW);
    if !p.at(L_BRACE) && !p.at(SEMICOLON) {
        type_(p);
    }
    if p.at(L_BRACE) {
        p.bump(L_BRACE);
        while !p.at(R_BRACE) && !p.at(EOF) {
            if at_member_recovery(p) {
                break;
            }
            let before = p.pos();
            member(p);
            if p.pos() == before {
                p.err_and_bump("expected a member");
            }
        }
        p.expect_after_prev(R_BRACE);
    } else if !p.eat(SEMICOLON) {
        p.error("expected `{` followed by the impl's members, or `;`");
    }
    m.complete(p, IMPL_ELEMENT);
}

/// One member, the shared member grammar: equals-defines (`name =
/// fn(...) -> R { ... };` — an impl-body member, or a reserved default in
/// a requires body), colon-declares (`name: fn(...);` — a trait's
/// requirement form; rejected in impl bodies). `type Item = T;` and
/// `const N: usize;` members parse into the same node (reserved:
/// associated types/consts), distinguished by their leading keyword token.
fn member(p: &mut Parser<'_>) {
    match p.current() {
        SEMICOLON => {
            p.bump_any();
            return;
        }
        IDENT | TYPE_KW => {}
        CONST_KW if p.nth(1) == IDENT => {}
        _ => {
            p.error("expected a member");
            return;
        }
    }
    let m = p.start();
    // Reserved leading keywords: `type Item ...;` / `const N: usize;`.
    if p.at(TYPE_KW) || p.at(CONST_KW) {
        p.bump_any();
    }
    name_or_hole(p, "expected a member name");
    if p.eat(COLON) {
        // A requirement's signature sits in a TYPE position: a plain fn type
        // ([`anon_fn_type`]), `push: fn(str, Self) -> Self;`. It may carry a
        // binder: `fn::<W: Write>(W) -> W`.
        type_(p);
    }
    if p.eat(EQ) {
        expr(p);
    }
    if value_closed_itself(p) {
        p.eat(SEMICOLON);
    } else {
        p.expect_after_prev(SEMICOLON);
    }
    m.complete(p, MEMBER);
}

/// A `NAME`: an identifier or `_`, with `msg` as the error when neither
/// follows.
fn name_or_hole(p: &mut Parser<'_>, msg: &str) {
    match p.current() {
        IDENT | HOLE => {
            let m = p.start();
            p.bump_any();
            m.complete(p, NAME);
        }
        _ => p.error(msg),
    }
}

/// A pattern, the one grammar for match arms, `let`s, parameters and every
/// pattern nested in one: `mut? name` (`BIND_PAT`), `_` (`WILDCARD_PAT`), a
/// `struct { ... }` record (`RECORD_PAT`), `Name(pattern)` unwrapping a
/// newtype (`NEWTYPE_PAT`), an array (`ARRAY_PAT`), a variant pattern
/// (`VARIANT_PAT`) and a literal (`LITERAL_PAT`). A bare name is always a
/// binding, never a variant. `..` is no pattern here.
fn pattern(p: &mut Parser<'_>, msg: &str) {
    if !try_pattern(p, msg) {
        p.error(msg);
    }
}

/// [`pattern`] without the error: `false`, having eaten nothing,
/// when the current token starts no pattern.
fn try_pattern(p: &mut Parser<'_>, msg: &str) -> bool {
    match p.current() {
        IDENT if p.nth(1) == L_PAREN => {
            newtype_pat(p);
        }
        IDENT if p.nth(1) == COLON2 => variant_pat(p),
        COLON2 => variant_pat(p),
        HOLE => wildcard_pat(p),
        IDENT => bind_pat(p, msg),
        // After `mut` only a name can follow.
        MUT_KW => bind_pat(p, "expected a binding name"),
        STRUCT_KW if p.nth(1) == L_BRACE => {
            record_pat(p);
        }
        L_BRACKET => array_pat(p),
        INT_NUMBER | STRING | CHAR | TRUE_KW | FALSE_KW => literal_pat(p),
        MINUS if sign_begins_literal_pat(p.nth(1)) => literal_pat(p),
        _ => return false,
    }
    true
}

/// `[a, b, c]` — destructures a fixed-length array, one pattern per
/// element.
fn array_pat(p: &mut Parser<'_>) {
    let m = p.start();
    p.bump(L_BRACKET);
    comma_list(p, R_BRACKET, |p| pattern(p, "expected a pattern"));
    m.complete(p, ARRAY_PAT);
}

/// `struct { x, y = pattern, mut w, .. }` — a record-destructuring
/// pattern, construction's mirror image. The caller has already confirmed
/// `p.at(STRUCT_KW) && p.nth(1) == L_BRACE`.
fn record_pat(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(STRUCT_KW);
    p.bump(L_BRACE);
    comma_list(p, R_BRACE, |p| {
        if p.at(DOT2) {
            let rest = p.start();
            p.bump(DOT2);
            rest.complete(p, REST_PAT);
        } else {
            record_pat_field(p);
        }
    });
    m.complete(p, RECORD_PAT)
}

/// One field of a record pattern: `mut? name` binds the field to a name of
/// its own, `name = pattern` matches it against a pattern. The field name
/// is an identifier (no field is called `_`; ignoring one is `name = _`),
/// wrapped in `NAME` (a declaration, not a reference) because the
/// shorthand spelling reuses the same token as the bound name's declaration
/// site, exactly like a bare `BIND_PAT` does.
fn record_pat_field(p: &mut Parser<'_>) {
    let m = p.start();
    p.eat(MUT_KW);
    match p.current() {
        IDENT => {
            name(p);
        }
        HOLE => p.err_and_bump("expected a field name"),
        _ => p.error("expected a field name"),
    }
    if p.eat(EQ) {
        pattern(p, "expected a pattern");
    }
    m.complete(p, RECORD_PAT_FIELD);
}

/// `Name(pattern)` — unwraps a newtype and destructures its underlying
/// shape. The caller has already confirmed `p.at(IDENT) && p.nth(1) ==
/// L_PAREN`.
fn newtype_pat(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    name_ref(p);
    p.bump(L_PAREN);
    pattern(p, "expected a pattern");
    p.expect_after_prev(R_PAREN);
    m.complete(p, NEWTYPE_PAT)
}

fn name_ref(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(IDENT);
    m.complete(p, NAME_REF)
}

/// A name being declared: the `IDENT` wrapped in `NAME`.
fn name(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(IDENT);
    m.complete(p, NAME)
}

/// `elem (, elem)* ,? close`, after the opener. A missing `,` is reported
/// and the list goes on; a trailing `,` is fine; a round that reads nothing
/// (no element, no `,`) or reaches the end of the file ends the list and
/// demands the closer.
fn comma_list(p: &mut Parser<'_>, close: SyntaxKind, mut elem: impl FnMut(&mut Parser<'_>)) {
    while !p.at(close) && !p.at(EOF) {
        let before = p.pos();
        elem(p);
        list_separator(p, close);
        if p.pos() == before {
            break;
        }
    }
    p.expect_after_prev(close);
}

/// The `,` after a list element, unless the list ends here (at `close` or
/// the end of the file). A missing one names both tokens that could follow.
fn list_separator(p: &mut Parser<'_>, close: SyntaxKind) {
    if p.at(close) || p.at(EOF) || p.eat(COMMA) {
        return;
    }
    p.error(format!(
        "expected `,` or `{}`",
        close.spelling().expect("a closer has one spelling")
    ));
}

// ---- expressions ----

pub(crate) fn expr(p: &mut Parser<'_>) -> Option<CompletedMarker> {
    expr_bp(p, 0)
}

fn expr_bp(p: &mut Parser<'_>, min_bp: u8) -> Option<CompletedMarker> {
    let lhs = primary_expr(p)?;
    Some(expr_continue(p, lhs, min_bp))
}

/// The postfix segments and binary operators after an already-parsed
/// operand `lhs`.
fn expr_continue(p: &mut Parser<'_>, mut lhs: CompletedMarker, min_bp: u8) -> CompletedMarker {
    loop {
        // Calls bind tighter than any binary operator.
        if p.at(L_PAREN) {
            let m = lhs.precede(p);
            arg_list(p);
            lhs = m.complete(p, CALL_EXPR);
            continue;
        }
        // Postfix deref `p.*` sits in the field-access tier: it chains as
        // just another postfix segment (`p.*.x`, `q.*.buf.*`), which is the
        // whole point of the spelling — no parens, ever. Lexed as DOT STAR;
        // checked before the field arm so a `.` followed by `*` never
        // half-parses as a broken field access.
        if p.at(DOT) && p.nth(1) == STAR {
            let m = lhs.precede(p);
            p.bump(DOT);
            p.bump(STAR);
            lhs = m.complete(p, DEREF_EXPR);
            continue;
        }
        // Postfix address-of `x.&raw` — the dual of `.*`, sitting in the
        // same field-access tier so it chains greedily (`x.&raw.*`,
        // `p.*.&raw`) — and its SAFE siblings
        // `x.&` / `x.&mut` (DOT AMP without `raw`). Those still ACCEPT the
        // borrow operator's turbofish (`x.&mut::<@a>`) even though a
        // region there is refused: parsing the superset is what lets
        // validation name the argument and offer to delete it, rather than
        // the parser inventing a recovery. Lexed DOT AMP raw, or DOT AMP
        // [mut]. Checked before the plain field arm so the `.` never
        // half-parses as a broken field access.
        if p.at(DOT) && p.nth(1) == AMP {
            let m = lhs.precede(p);
            p.bump(DOT);
            p.bump(AMP);
            if p.at(RAW_KW) {
                p.bump(RAW_KW);
                lhs = m.complete(p, ADDR_OF_EXPR);
            } else {
                p.eat(MUT_KW);
                borrow_op_generic_args(p);
                lhs = m.complete(p, BORROW_EXPR);
            }
            continue;
        }
        // Indexing sits in the call/field tier too, so `a[0][1]`, `m[i].x`
        // and `f()[0]` all chain naturally. A `[` after an expression is
        // always an index — array *literals* only start expressions
        // (`primary_expr`), so there is no ambiguity to disambiguate.
        if p.at(L_BRACKET) {
            let m = lhs.precede(p);
            p.bump(L_BRACKET);
            expr(p);
            p.expect_after_prev(R_BRACKET);
            lhs = m.complete(p, INDEX_EXPR);
            continue;
        }
        // Field access sits in the same tier as calls, so `a.b.c`, `f().x`
        // and `a.b()` all fall out of this loop naturally.
        if p.at(DOT) {
            let m = lhs.precede(p);
            p.bump(DOT);
            // `name_ref` asserts it is at IDENT, so guard first.
            if p.at(IDENT) {
                name_ref(p);
                // `s.flat_map::<usize>(f)` — the MEMBER's own turbofish, in
                // the one position a dot-call can spell it. Parsed into the
                // same `MEMBER_GENERIC_ARGS` node the qualified spelling
                // uses (`Option::flat_map::<usize>`), so the two forms are
                // one thing to everything downstream; whether the name
                // turns out to be a member at all is inference's question.
                member_generic_args(p);
            } else {
                p.error("expected a field name after `.`");
            }
            lhs = m.complete(p, FIELD_EXPR);
            continue;
        }
        let (l_bp, r_bp) = match p.current() {
            EQ2 | NEQ | L_ANGLE | R_ANGLE | LTEQ | GTEQ => (1, 2),
            PLUS | MINUS => (3, 4),
            STAR | SLASH | PERCENT => (5, 6),
            _ => break,
        };
        if l_bp < min_bp {
            break;
        }
        let m = lhs.precede(p);
        p.bump_any(); // the operator
        if expr_bp(p, r_bp).is_none() {
            // error already reported; complete what we have
        }
        lhs = m.complete(p, BIN_EXPR);
    }
    lhs
}

fn primary_expr(p: &mut Parser<'_>) -> Option<CompletedMarker> {
    // `const` only starts an expression as a fn literal's modifier (see
    // `at_fn_literal`) or immediately followed by `{` (a const block). Any
    // other `const` is left for the caller to recover on (see
    // `at_expr_recovery` and the CONST_KW arm in `block_expr`'s statement
    // loop) — most commonly a misplaced item.
    if p.at(CONST_KW) {
        if at_fn_literal(p) {
            return Some(fn_literal(p));
        }
        if p.nth(1) == L_BRACE {
            return Some(const_block_expr(p));
        }
    }
    // `struct` only starts an expression when a record literal's head follows
    // it ([`at_type_literal_head`]). Unlike `const`, a dangling `struct` has no
    // second life as an item keyword, so otherwise we deliberately let it
    // fall through to the catch-all below, which consumes it as a garbage
    // token with "expected an expression" — there is nothing else useful a
    // caller could do with it.
    if p.at(STRUCT_KW) && at_type_literal_head(p) {
        return Some(record_expr(p, FieldShape::Value));
    }
    // `enum { ... }` — same dispatch scheme as `struct`. Grammar-wise it is
    // an expression (a `type` item's RHS parses with `expr`); validation
    // rejects it everywhere but as a `type` declaration's value.
    if p.at(ENUM_KW) && at_type_literal_head(p) {
        return Some(enum_expr(p));
    }
    // The RETIRED prefix `&raw x` — kept only to emit the
    // migration diagnostic (see `addr_of_expr`); the live spelling is
    // postfix `x.&raw`. Checked first so `raw` claims this
    // shape ahead of the general prefix-borrow arm below.
    if p.at(AMP) && p.nth(1) == RAW_KW {
        return Some(addr_of_expr(p));
    }
    // The RETIRED prefix safe borrow `&x` / `&mut x`. Safe borrows are now
    // spelled postfix (`x.&` / `x.&mut`); the prefix form superset-parses
    // into the same `BORROW_EXPR` node the postfix form produces (never a
    // silent reinterpretation) so downstream stays coherent — a migration
    // diagnostic (with a rewrite-to-postfix quick fix) is validation's job,
    // keyed off the missing leading `DOT` (see `validation.rs`).
    if p.at(AMP) {
        return Some(prefix_borrow_expr(p));
    }
    // `-x` — unary minus on numbers. Same operand tier as the retired
    // prefix borrows above: a primary expression plus its postfix chain, so
    // `-a.b` negates the field and `-x + y` stays a sum of the negation.
    if p.at(MINUS) {
        let m = p.start();
        p.bump(MINUS);
        expr_bp(p, 7);
        return Some(m.complete(p, NEG_EXPR));
    }
    let m = match p.current() {
        INT_NUMBER | STRING | CHAR | TRUE_KW | FALSE_KW => {
            let m = p.start();
            p.bump_any();
            m.complete(p, LITERAL)
        }
        // `::Variant` / `::Variant(args)` — the elided sigil in EXPRESSION
        // position, the mirror of the pattern spelling: a variant of the
        // *expected* type's enum, enum segment dropped. Same node shape as
        // `VARIANT_PAT`'s sigil arm (one `NameRef`, `COLON2` before it),
        // and the payload form is left to the ordinary postfix loop — so
        // `::Some(v)` is a `CALL_EXPR` over this node exactly as
        // `Option::Some(v)` is one over a `PATH_EXPR`.
        COLON2 => {
            let m = p.start();
            p.bump(COLON2);
            if p.at(IDENT) {
                name_ref(p);
            } else {
                p.error("expected a variant name after `::`");
            }
            m.complete(p, ELIDED_VARIANT_EXPR)
        }
        IDENT => {
            let m = p.start();
            name_ref(p);
            // `Shape::Circle` — a two-segment variant path. Exactly two
            // segments for now: a further plain `::` is left for the
            // caller to stumble over (there is nothing deeper to name
            // yet) — a turbofish immediately following the second segment
            // is its own case below.
            // `f::<usize, 42>` — a turbofish argument list, gated on the
            // same unambiguous `COLON2 L_ANGLE` lookahead as a generic
            // binder: nothing else follows `::` with `<`.
            if p.at(COLON2) {
                p.bump(COLON2);
                if p.at(L_ANGLE) {
                    generic_arg_list(p);
                    trailing_qualified_segment(p);
                } else if p.at(IDENT) {
                    name_ref(p);
                    member_generic_args(p);
                } else {
                    p.error("expected a variant name after `::`");
                }
            } else if bare_angle_generic_args_expr(p) {
                // `f<T>(...)` / `f<T>::assoc` — the same bare-angle typo
                // type position takes, parsed into the same shape and
                // corrected the same way; only the gate differs, because
                // `<` is a real operator here and some spellings of a
                // comparison are indistinguishable from a call.
                generic_arg_list(p);
                trailing_qualified_segment(p);
            }
            m.complete(p, PATH_EXPR)
        }
        L_PAREN if p.nth(1) == R_PAREN => {
            let m = p.start();
            p.bump(L_PAREN);
            p.bump(R_PAREN);
            m.complete(p, UNIT_EXPR)
        }
        L_PAREN => {
            let m = p.start();
            p.bump(L_PAREN);
            expr(p);
            p.expect_after_prev(R_PAREN);
            m.complete(p, PAREN_EXPR)
        }
        // A bare `{` is always a block. Record literals are introduced by the
        // `struct` keyword (handled above), so no lookahead is needed here.
        L_BRACE => block_expr(p),
        L_BRACKET => array_expr(p),
        FN_KW => fn_literal(p),
        UNSAFE_KW => unsafe_block_expr(p),
        IF_KW => if_expr(p),
        MATCH_KW => match_expr(p),
        LOOP_KW => loop_expr(p),
        BREAK_KW => break_expr(p),
        CONTINUE_KW => continue_expr(p),
        RETURN_KW => return_expr(p),
        _ => {
            if at_expr_recovery(p) {
                p.error("expected an expression");
            } else {
                p.err_and_bump("expected an expression");
            }
            return None;
        }
    };
    Some(m)
}

/// Whether the parser is at a `fn` literal, counting the `const` modifier.
fn at_fn_literal(p: &Parser<'_>) -> bool {
    match p.current() {
        FN_KW => true,
        CONST_KW => p.nth(1) == FN_KW,
        _ => false,
    }
}

fn fn_literal(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.eat(CONST_KW); // optional `const` marker; the caller has checked `at_fn_literal`
    p.bump(FN_KW);
    // `fn::<T, const V: usize>(...)` — the generic binder list. Gated on the
    // unambiguous two-token `COLON2 L_ANGLE` lookahead: nothing else legally
    // follows `fn` with a `::`.
    if p.at(COLON2) && p.nth(1) == L_ANGLE {
        generic_param_list(p);
    }
    // In valid code bodies are blocks, so `(` after `fn` can only be
    // parameters — no lookahead needed anywhere in here.
    if p.at(L_PAREN) {
        param_list(p);
    }
    if p.at(THIN_ARROW) {
        ret_type(p);
    }
    if p.at(L_BRACE) {
        block_expr(p);
    } else if at_expr_recovery(p) {
        p.error(format!("expected `{{`: {BRACE_RULE}"));
    } else {
        // Superset parsing: take any expression as the body so the tree
        // keeps the user's intent (inference and hover still work);
        // validation rejects it with a wrap-in-braces fix.
        expr(p);
    }
    m.complete(p, FN_LITERAL)
}

fn if_expr(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(IF_KW);
    expr(p); // the condition
    branch(p, "`if` branches");
    if p.eat(ELSE_KW) {
        if p.at(IF_KW) {
            if_expr(p);
        } else {
            branch(p, "`else` branches");
        }
    }
    m.complete(p, IF_EXPR)
}

/// `match scrutinee { arms }` — the basic braced form (the docs sketch
/// further forms: `match x => pat;`, `if match`, `match ... else`; those
/// land later as one coherent pattern-language feature).
fn match_expr(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(MATCH_KW);
    // The scrutinee. `{` is not a postfix operator, so the expression
    // parser stops exactly at the arm list.
    expr(p);
    if p.at(L_BRACE) {
        p.bump(L_BRACE);
        while !p.at(R_BRACE) && !p.at(EOF) {
            // Recover at the enclosing item, same as block statements:
            // an item keyword inside an arm list means the `}` is missing.
            // `unsafe` too: no pattern starts with it.
            if only_starts_item(p.current())
                || matches!(p.current(), UNSAFE_KW | USE_KW)
                || (p.at(CONST_KW) && !matches!(p.nth(1), FN_KW | L_BRACE))
            {
                break;
            }
            let before = p.pos();
            match_arm(p);
            if p.pos() == before {
                p.err_and_bump("expected a match arm");
            }
        }
        p.expect_after_prev(R_BRACE);
    } else {
        p.error("expected `{` followed by the match arms");
    }
    m.complete(p, MATCH_EXPR)
}

fn match_arm(p: &mut Parser<'_>) {
    let m = p.start();
    let before = p.pos();
    match_pattern(p);
    if p.pos() == before {
        // The pattern read nothing, so there is no arm here. Reading a
        // body anyway would judge it against the match's RESULT type and
        // invent a second error naming a type the user never wrote, so
        // take what is left of the arm as ERROR and recover at the next
        // one.
        let e = p.start();
        skip_arm_body(p);
        e.complete(p, ERROR);
        p.eat(COMMA);
        m.complete(p, MATCH_ARM);
        return;
    }
    p.expect(FAT_ARROW, "`=>`");
    expr(p);
    if p.at(SEMICOLON) {
        stray_arm_semicolon(p);
        m.complete(p, MATCH_ARM);
        return;
    }
    // Brace rule, as for items: an arm whose body ends in `}` doesn't need
    // the `,`. A trailing comma before the closing `}` is fine.
    if !p.at(R_BRACE) {
        if matches!(p.prev(), Some(R_BRACE)) {
            p.eat(COMMA);
        } else {
            p.expect(COMMA, "`,`");
        }
    }
    m.complete(p, MATCH_ARM);
}

/// A `;` after an arm's body (`::End => break;`). The body is an
/// expression and `,` ends the arm, so the `;` is the one error: removed
/// when a `,` or the list's `}` follows, else it stands in for the `,`.
fn stray_arm_semicolon(p: &mut Parser<'_>) {
    if matches!(p.nth(1), COMMA | R_BRACE) {
        p.err_and_bump_replacing(
            "remove this `;`: a match arm's body is an expression, not a statement",
            "Remove `;`",
            "",
        );
    } else {
        p.err_and_bump_replacing(
            "match arms are separated by `,`, not `;`",
            "Replace `;` with `,`",
            ",",
        );
    }
    p.eat(COMMA);
}

/// Skip what is left of an arm whose pattern read nothing, up to the next
/// arm or the end of the list. NESTING-AWARE: an arm body is an ordinary
/// expression, so its own `,` and `}` (`{ a, b }`, `g(x, y)`) are not the
/// arm list's separators. Counting bracket depth is what keeps a bodied
/// arm at the one pattern error — stopping at the body's own `}` would
/// close the arm list on it and cascade through everything after.
fn skip_arm_body(p: &mut Parser<'_>) {
    let mut depth = 0u32;
    loop {
        match p.current() {
            EOF => return,
            L_BRACE | L_PAREN | L_BRACKET => depth += 1,
            R_BRACE | R_PAREN | R_BRACKET if depth == 0 => return,
            R_BRACE | R_PAREN | R_BRACKET => depth -= 1,
            // At depth 0 these end the arm; nested, they are the body's
            // own.
            COMMA | SEMICOLON if depth == 0 => return,
            // An item keyword at depth 0 means the arm list's `}` is
            // missing and an enclosing item resumed. Asking
            // [`at_item_recovery`] rather than repeating its tokens is
            // what keeps the skip from stopping at a smaller set than the
            // arm loop itself recovers on.
            _ if depth == 0 && at_item_recovery(p) => return,
            _ => {}
        }
        p.bump_any();
    }
}

/// A match arm's pattern: a [`pattern`], with a stray `..` eaten so the
/// arm's `=>` and body parse.
fn match_pattern(p: &mut Parser<'_>) {
    if p.at(DOT2) {
        p.err_and_bump(DOT2_OUTSIDE_RECORD_PATTERN);
    } else {
        pattern(p, "expected a pattern");
    }
}

/// Whether a `-` followed by `next` begins a literal pattern: only an
/// integer takes a sign. The one rule for the pattern grammar and for any
/// caller asking whether a `-` line could start a pattern.
pub fn sign_begins_literal_pat(next: SyntaxKind) -> bool {
    next == INT_NUMBER
}

/// The error on a `..` where a pattern or binding belongs.
const DOT2_OUTSIDE_RECORD_PATTERN: &str =
    "`..` is only allowed in a record pattern (`struct { x, .. }`)";

/// `_` as a whole pattern: matches anything, binds nothing.
fn wildcard_pat(p: &mut Parser<'_>) {
    let m = p.start();
    p.bump(HOLE);
    m.complete(p, WILDCARD_PAT);
}

/// A literal pattern. EVERY literal kind parses here, not just the two
/// scalars that have semantics: `match s { "a" => ... }` is a thing people
/// write, and the superset parse lets `validation` name the kind instead
/// of the parser's blank "expected a pattern".
///
/// An integer may carry a leading `-` (`-1 =>`), which sits in the
/// `LITERAL_PAT` beside the `LITERAL` (see [`sign_begins_literal_pat`]).
fn literal_pat(p: &mut Parser<'_>) {
    let m = p.start();
    p.eat(MINUS);
    let lit = p.start();
    p.bump_any();
    lit.complete(p, LITERAL);
    m.complete(p, LITERAL_PAT);
}

/// A variant pattern in one of its two spellings: the elided sigil
/// `::Variant(...)` (one `NameRef`, `COLON2` before it) and qualified
/// `Enum::Variant(...)`.
fn variant_pat(p: &mut Parser<'_>) {
    let m = p.start();
    if !p.at(COLON2) {
        name_ref(p);
    }
    if p.eat(COLON2) {
        if p.at(IDENT) {
            name_ref(p);
        } else {
            p.error("expected a variant name after `::`");
        }
    }
    if p.at(L_PAREN) {
        variant_payload(p);
    }
    m.complete(p, VARIANT_PAT);
}

/// `mut? name` as a `BIND_PAT` (G27), with `msg` as the error when no name
/// follows.
fn bind_pat(p: &mut Parser<'_>, msg: &str) {
    let m = p.start();
    p.eat(MUT_KW);
    name_or_hole(p, msg);
    m.complete(p, BIND_PAT);
}

/// The positional payload of a variant pattern: one [`pattern`] per
/// payload.
fn variant_payload(p: &mut Parser<'_>) {
    p.bump(L_PAREN);
    comma_list(p, R_PAREN, |p| match p.current() {
        DOT2 => p.err_and_bump(DOT2_OUTSIDE_RECORD_PATTERN),
        // Left for `comma_list`: at the arm's own arrow (the `)` is
        // missing) it reports the `,` and the `)` and ends the list; an
        // empty slot before a `,` is skipped.
        _ if p.at(FAT_ARROW) || at_expr_recovery(p) => p.error("expected a pattern"),
        _ => {
            if !try_pattern(p, "expected a pattern") {
                p.err_and_bump("expected a pattern");
            }
        }
    });
}

/// `loop { ... }` — an infinite loop; `break`/`continue` steer it. The body
/// parses with `block_expr` directly (bare braces stay blocks, no
/// lookahead); like `if` branches, any other expression superset-parses and
/// validation rejects it with a wrap-in-braces fix.
fn loop_expr(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(LOOP_KW);
    branch(p, "`loop` bodies");
    m.complete(p, LOOP_EXPR)
}

/// `break` with an optional value. A primary expression (typed `!` by
/// inference), so it composes in statement position through ordinary
/// expression statements — and pathologies like `break loop { ... }` just
/// fall out of the grammar.
fn break_expr(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(BREAK_KW);
    // A value only when the next token can start one: `break;` must not
    // swallow its `;` (or the caller's recovery tokens) hunting for a value.
    if at_expr_start(p) {
        expr(p);
    }
    m.complete(p, BREAK_EXPR)
}

fn continue_expr(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(CONTINUE_KW);
    m.complete(p, CONTINUE_EXPR)
}

/// `return` with an optional value — `break`'s sibling, one tier up: it
/// exits the enclosing *body* (a `fn` literal or a `const` block) instead
/// of the enclosing `loop`. A primary expression (typed `!` by inference),
/// so `let x = if c { 1 } else { return 0 };` and a `return` block tail
/// need no statement-level special case. The optional value is gated on
/// [`at_expr_start`] for exactly `break`'s reason: `return;` must not go
/// hunting for a value past its own `;`.
fn return_expr(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(RETURN_KW);
    if at_expr_start(p) {
        expr(p);
    }
    m.complete(p, RETURN_EXPR)
}

/// `[e1, e2, e3]` — an array literal — or `[e; N]` — the repeat form. One
/// node kind for both: the `;` decides (see `ast::ArrayExpr`). Elements are
/// ordinary expressions; the repeat count parses as an expression too and
/// is restricted semantically (a const argument: a literal or a const
/// parameter — inference rejects the rest).
fn array_expr(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(L_BRACKET);
    if p.eat(R_BRACKET) {
        // `[]` — the empty array literal.
        return m.complete(p, ARRAY_EXPR);
    }
    expr(p);
    if p.eat(SEMICOLON) {
        // The repeat form: `[e; N]`.
        expr(p);
        p.expect_after_prev(R_BRACKET);
    } else {
        // The first element is read: the rest is an ordinary list.
        list_separator(p, R_BRACKET);
        comma_list(p, R_BRACKET, |p| {
            expr(p);
        });
    }
    m.complete(p, ARRAY_EXPR)
}

/// The RETIRED prefix address-of `&raw x`. The caller has already confirmed
/// `p.at(AMP) && p.nth(1) == RAW_KW`. Raw borrows are spelled postfix
/// (`x.&raw`); the prefix form superset-parses into the same `ADDR_OF_EXPR`
/// node (never a silent reinterpretation) so downstream keeps working, with
/// a targeted migration diagnostic anchored on the leading `&`. The operand
/// parses with a binding power above every binary operator, so it takes
/// exactly a primary expression plus its postfix chain — a superset of the
/// place expressions the language accepts.
fn addr_of_expr(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.error("raw borrows are spelled postfix: `x.&raw`");
    p.bump(AMP);
    p.bump(RAW_KW);
    expr_bp(p, 7);
    m.complete(p, ADDR_OF_EXPR)
}

/// The RETIRED prefix safe borrow `&x` / `&mut x`. The caller has already
/// confirmed `p.at(AMP)` (and that `&raw ...` was ruled out). Safe borrows
/// are now spelled postfix (`x.&` / `x.&mut`); the prefix form
/// superset-parses into the same `BORROW_EXPR` node the postfix form
/// produces — never a silent reinterpretation — so downstream (hir, the
/// checker) sees exactly the node it already knows how to handle. Unlike
/// its postfix dual, the prefix spelling never carried a region turbofish,
/// so none is attempted here. The migration diagnostic itself is
/// validation's job (see `validation.rs`), keyed off the missing leading
/// `DOT` this node never gets. The operand parses at the same binding power
/// as `&raw`'s: a primary expression plus its postfix chain.
fn prefix_borrow_expr(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(AMP);
    p.eat(MUT_KW);
    expr_bp(p, 7);
    m.complete(p, BORROW_EXPR)
}

/// `unsafe { ... }` — an expression-position block that marks a checker
/// region (deref of a raw pointer is legal inside). Same shape as
/// `const { ... }`. An `unsafe fn` LITERAL superset-parses (the literal
/// becomes the node's child) so validation can reject that spelling with
/// an honest "not supported yet" — the `unsafe fn(...)` TYPE is live and
/// parses in `type_ref`; any other non-block body gets the wrap-in-braces
/// treatment, like `if` branches.
fn unsafe_block_expr(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(UNSAFE_KW);
    if p.at(L_BRACE) {
        block_expr(p);
    } else if at_fn_literal(p) {
        // Reserved: an `unsafe fn` LITERAL parses whole, validation
        // rejects it.
        fn_literal(p);
    } else if at_expr_recovery(p) {
        p.error("expected `{`: `unsafe` blocks are blocks");
    } else {
        expr(p);
    }
    m.complete(p, UNSAFE_BLOCK_EXPR)
}

/// Whether the current token can start an expression — the dispatch set of
/// `primary_expr`, including its lookahead `const`/`struct`/`enum`
/// cases. Used where an expression is *optional* (a `break` value).
fn at_expr_start(p: &Parser<'_>) -> bool {
    match p.current() {
        INT_NUMBER | STRING | CHAR | TRUE_KW | FALSE_KW | IDENT | L_PAREN | L_BRACE | L_BRACKET
        | FN_KW | IF_KW | MATCH_KW | LOOP_KW | BREAK_KW | CONTINUE_KW | RETURN_KW | UNSAFE_KW
        // `::Variant` — the elided sigil starts an expression too, so
        // `return ::None;` and `break ::None;` carry their value instead of
        // stopping at the keyword and leaving the sigil stranded.
        | COLON2
        | MINUS => true,
        CONST_KW => at_fn_literal(p) || p.nth(1) == L_BRACE,
        STRUCT_KW | ENUM_KW => at_type_literal_head(p),
        // `&raw ...` and the retired prefix borrows `&x` / `&mut x` both
        // start an expression now — see `primary_expr`'s AMP arms.
        AMP => true,
        _ => false,
    }
}

/// Superset parsing, same deal as `fn` bodies: take any expression so the
/// tree keeps the user's intent; validation rejects non-blocks with a
/// wrap-in-braces fix.
fn branch(p: &mut Parser<'_>, what: &str) {
    if p.at(L_BRACE) {
        block_expr(p);
    } else if at_expr_recovery(p) {
        p.error(format!("expected `{{`: {what} are blocks"));
    } else {
        expr(p);
    }
}

fn param_list(p: &mut Parser<'_>) {
    let m = p.start();
    p.bump(L_PAREN);
    comma_list(p, R_PAREN, param);
    m.complete(p, PARAM_LIST);
}

fn param(p: &mut Parser<'_>) {
    let m = p.start();
    if matches!(p.current(), IDENT | HOLE | MUT_KW | L_BRACKET | COLON2)
        || (p.at(STRUCT_KW) && p.nth(1) == L_BRACE)
    {
        p.eat(MUT_KW);
        pattern(p, "expected a parameter name");
        if p.eat(COLON) {
            type_(p);
        }
    } else if !p.at(COMMA) {
        p.err_and_bump("expected a parameter name");
    } else {
        p.error("expected a parameter name");
    }
    m.complete(p, PARAM);
}

/// `::<T, const V: usize>` — a generic fn literal's binder list. The caller
/// has already confirmed `p.at(COLON2) && p.nth(1) == L_ANGLE`.
fn generic_param_list(p: &mut Parser<'_>) {
    let m = p.start();
    p.bump(COLON2);
    p.bump(L_ANGLE);
    comma_list(p, R_ANGLE, generic_param);
    m.complete(p, GENERIC_PARAM_LIST);
}

/// One generic parameter: a region (`REGION_PARAM`), a bare name
/// (`TYPE_PARAM`) or `const name: Type` (`CONST_PARAM`) — one binder list,
/// three kinds. Regions ride the same slot as types and consts, told apart
/// by their sigil, and are a distinguished kind downstream: erased, never
/// reaching instance keys.
fn generic_param(p: &mut Parser<'_>) {
    if p.at(REGION_IDENT) {
        let m = p.start();
        p.bump(REGION_IDENT);
        // `@b: @a + @c` — outlives bounds live where the param is born,
        // exactly like a type param's trait bounds (TR05).
        if p.eat(COLON) {
            region_bound(p);
            while p.eat(PLUS) {
                region_bound(p);
            }
        }
        if at_param_capability_clause(p) {
            param_capability_clause(p, REGION_PARAM);
        }
        m.complete(p, REGION_PARAM);
        return;
    }
    if p.at(CONST_KW) {
        let m = p.start();
        p.bump(CONST_KW);
        name_or_hole(p, "expected a name for the const parameter");
        if p.eat(COLON) {
            type_(p);
        } else {
            p.error("expected `:` followed by the const parameter's type");
        }
        if at_param_capability_clause(p) {
            param_capability_clause(p, CONST_PARAM);
        }
        m.complete(p, CONST_PARAM);
    } else if matches!(p.current(), IDENT | HOLE) {
        let m = p.start();
        name_or_hole(p, "expected a type parameter name");
        // `T: Display + Debug` — bounds live where params are born (TR05:
        // binder-position bounds, `+` composition). A CAPABILITY the body
        // needs rides this same slot (`T: forget`, T22): it is a positive
        // requirement on the argument like any other, so it is written
        // where requirements are written, and the grammar needs no clause
        // of its own for it.
        if p.eat(COLON) {
            bound(p);
            while p.eat(PLUS) {
                bound(p);
            }
        }
        // A capability clause in the parameter home, in EITHER spelling,
        // refused in the words of the ruling that left it no home (T22)
        // rather than as two "expected `,`" errors at tokens that are each
        // individually fine. Consumes the whole clause, so the binder list
        // after it still parses.
        //
        // Superset, as the retired grammar itself was: the REVERSE order
        // (`T without forget: Bound`) parsed into the same node, so the
        // bounds slot is offered again after the clause. Without that the
        // trailing `: Bound` strands and the one refusal grows two
        // "expected `,`" errors behind it — the cascade this arm exists
        // to prevent.
        if at_param_capability_clause(p) {
            param_capability_clause(p, TYPE_PARAM);
            if p.eat(COLON) {
                bound(p);
                while p.eat(PLUS) {
                    bound(p);
                }
            }
        }
        m.complete(p, TYPE_PARAM);
    } else if !p.at(COMMA) && !p.at(R_ANGLE) {
        p.err_and_bump("expected a generic parameter");
    } else {
        p.error("expected a generic parameter");
    }
}

/// Whether a capability clause is starting here, in either spelling: the
/// retired `without` (an ordinary identifier now — see [`Parser::at_word`])
/// or the live `only`, which is a keyword but is a DECLARATION's word.
fn at_param_capability_clause(p: &Parser<'_>) -> bool {
    p.at(ONLY_KW) || p.at_word("without")
}

/// `T without forget` / `T only move` — a capability clause where no
/// capability clause belongs, recognized only to say where the two
/// spellings' meanings went. All three parameter KINDS reach it: the
/// retired clause was superset-parsed on region and const params too, and
/// consuming it there keeps their refusal one sentence instead of two
/// "expected `,`" errors at tokens that are each individually fine.
///
/// Both spellings are recognized because a reader who learns the new one
/// first will write it in the old one's home, and a ceiling written on a
/// parameter is exactly as wrong as the opt-out it replaced — for a
/// different reason, which is why the two leads differ. G21 promises the
/// recognition and one diagnostic, not a rewriting fix: in this corpus a
/// retired spelling's fix is attached in VALIDATION over a castable node,
/// so offering one here would mean superset-parsing the clause into a real
/// node and deciding what it MEANS in hir — more than the row asks for.
///
/// What the three parameter kinds are TOLD differs, because "why not"
/// does. Only a TYPE parameter ever stood for something that could hold a
/// capability, so it is the only one offered a migration; a region names a
/// duration and a const's values are plain data, and each is told that
/// instead of advice it cannot take.
///
/// The type parameter's sentence is position-neutral in the other
/// direction: that arm is every binder's — a fn literal's, a fn type's, a
/// `type` declaration's — so it leads with the instruction that is right in
/// all of them. It leads with the DELETION, not with `T: forget`: the
/// opt-out said "this may be a linear", which is what a bare `T` now says,
/// while the bound says the opposite ("this may be discarded"). Naming the
/// bound first would steer a migration into reversing its own meaning.
fn param_capability_clause(p: &mut Parser<'_>, kind: SyntaxKind) {
    let m = p.start();
    let message = match kind {
        // Neither of these says "retired": both spellings reach them now,
        // and neither kind ever had a capability for either one to talk
        // about.
        REGION_PARAM => "a capability clause has no place on a region parameter: a region names \
             a duration, not a value, so it has no capability to speak of"
            .to_owned(),
        CONST_PARAM => "a capability clause has no place on a const parameter: a const \
             parameter's values are always plain data"
            .to_owned(),
        _ => {
            let lead = if p.at(ONLY_KW) {
                "a capability ceiling is a `type` declaration's, not a parameter's"
            } else {
                "a capability clause on a parameter is retired: `T without forget` is now \
                 spelled `T`"
            };
            format!(
                "{lead} — an unbounded parameter is already checked as one that may have to be \
                 consumed; write `T: forget` only where the body DISCARDS a `T`, and a `type` \
                 declaration's parameters carry no capability bounds at all"
            )
        }
    };
    p.error(message);
    p.bump_any();
    if p.at(IDENT) {
        p.bump(IDENT);
        while p.eat(PLUS) && p.at(IDENT) {
            p.bump(IDENT);
        }
    }
    m.complete(p, ERROR);
}

/// `} without forget;` — the retired capability clause at a declaration,
/// recognized ONLY here (the trailing slot it used to live in) and only to
/// say what replaced it. `without` is not a keyword any more: it lexes as
/// an ordinary identifier, and this is one of the two places the parser
/// looks at a WORD rather than a kind.
///
/// It consumes the whole clause it recognizes — the head and the `+`-joined
/// capability names — so the refusal is ONE sentence instead of the
/// three-error desync a stranded identifier produced (the item ends at the
/// word, then the file-level loop reports `expected an item` and bumps,
/// twice). It costs the language nothing,
/// because it reserves no word and deletes cleanly the day nobody has the
/// old form left.
///
/// No rewriting FIX rides it, and G21 is the authority for that: it
/// promises the site is recognized and consumed, one diagnostic, and the
/// item after it still parses. Every rewriting fix in this corpus is
/// attached in `validation` over a castable node, never by the parser —
/// offering one here would mean superset-parsing `without forget` into a
/// real node and then deciding whether it still MEANS `only move` in hir,
/// which is more than the ruling asks for.
fn retired_without_clause(p: &mut Parser<'_>) {
    let m = p.start();
    p.error(
        "the `without` clause is retired: write the ceiling instead \
         (`only move` where you wrote `without forget`)",
    );
    p.bump(IDENT);
    if p.at(IDENT) {
        p.bump(IDENT);
        while p.eat(PLUS) && p.at(IDENT) {
            p.bump(IDENT);
        }
    }
    m.complete(p, ERROR);
}

/// `only move` (or `only move + send`) — the capability CEILING of a `type`
/// declaration: the MOST that can be done with a value of it. ONE
/// production, ONE home — a ceiling is a fact about a declared type, and
/// nothing else in the language declares one; a generic parameter takes no
/// clause at all (T22). The capability names are ordinary [`NAME_REF`]s — a
/// capability is a thing the language knows about by name, not a keyword
/// each — and they compose with `+`, exactly as bounds do (TR05), because
/// the list reads as a conjunction too: "the most you can do is move it,
/// and send it".
fn only_clause(p: &mut Parser<'_>) {
    let m = p.start();
    p.bump(ONLY_KW);
    if p.at(IDENT) {
        name_ref(p);
        while p.eat(PLUS) {
            if p.at(IDENT) {
                name_ref(p);
            } else {
                p.error("expected a capability name after `+`");
                break;
            }
        }
    } else {
        p.error("expected a capability name after `only` (`only move`)");
    }
    m.complete(p, ONLY_CLAUSE);
}

/// One region on the right of an outlives `:` — always a region name, never
/// a type. Kept a bare token (no wrapper node): the bound list of a
/// [`REGION_PARAM`] is exactly its `REGION_IDENT` children after the first.
fn region_bound(p: &mut Parser<'_>) {
    if !p.eat(REGION_IDENT) {
        p.error("expected a region name (`@a`) after `:`");
    }
}

fn arg_list(p: &mut Parser<'_>) {
    let m = p.start();
    p.bump(L_PAREN);
    comma_list(p, R_PAREN, |p| {
        expr(p);
    });
    m.complete(p, ARG_LIST);
}

/// `::<usize, 42, const LEN>` — a turbofish argument list. The caller has
/// confirmed `p.at(L_ANGLE)`; the `::` in front is the caller's business,
/// and its ABSENCE is exactly what marks the result as the bare-angle typo
/// for `validation` to correct.
fn generic_arg_list(p: &mut Parser<'_>) {
    let m = p.start();
    p.bump(L_ANGLE);
    comma_list(p, R_ANGLE, generic_arg);
    m.complete(p, GENERIC_ARG_LIST);
}

/// `::<usize>` written on a path's SECOND segment (`Pair::first::<usize>`,
/// `Shape::Circle::<usize>`) — that segment's OWN generic arguments.
///
/// The list gets a node of its own so the TREE says whose arguments these
/// are: the owner's turbofish is a direct `GENERIC_ARG_LIST` child of the
/// `PATH_EXPR` (`Pair::<usize>::first`), the second segment's hangs one
/// level down, inside `MEMBER_GENERIC_ARGS`. That is the whole structural
/// difference, and it is what keeps `PathExpr::generic_arg_list()` meaning
/// the OWNER's list — no consumer can read one as the other by accident.
///
/// Nothing is diagnosed here. A member's own TYPE parameters are legal:
/// `size = fn::<T>(m: Self, t: T) -> usize` declares one, and the qualified
/// spelling `Measured::size::<usize>` applies it through this very list.
/// Member-own CONST parameters stay reserved, and are refused at the
/// DECLARATION (`syntax::validation`) rather than here, so this list needs
/// no judgement of its own. `Shape::Circle::<usize>` parses the same shape
/// and gets hir's variant-flavored correction: the two readings differ by
/// what the segment NAMES, which is not a question the parser can answer.
///
/// A no-op unless the two-token `COLON2 L_ANGLE` lookahead is there — the
/// same unambiguous gate every other turbofish uses.
fn member_generic_args(p: &mut Parser<'_>) {
    if !(p.at(COLON2) && p.nth(1) == L_ANGLE) {
        return;
    }
    let m = p.start();
    p.bump(COLON2);
    generic_arg_list(p);
    m.complete(p, MEMBER_GENERIC_ARGS);
}

/// The segment that may follow a path's OWNER turbofish
/// (`Option::<usize>::Some` — a variant of a generic enum; `Pair::<T>::first`
/// — a member of a generic owner), with its own possible turbofish. A no-op
/// when no `::` follows.
fn trailing_qualified_segment(p: &mut Parser<'_>) {
    if !p.at(COLON2) {
        return;
    }
    p.bump(COLON2);
    if p.at(IDENT) {
        name_ref(p);
        member_generic_args(p);
    } else {
        p.error("expected a variant name after `::`");
    }
}

/// Whether the `<` the caller is sitting on (right after a bare name in
/// expression position) is the bare-angle typo for `::<` rather than a
/// comparison — a pure lookahead, consuming nothing, so the caller parses
/// the group with [`generic_arg_list`] exactly as the correctly-spelled
/// path does (X03: the never-legal-but-recognizable form gets its real tree
/// shape and a later correction, not a bespoke recovery node).
///
/// Type position needs no gate at all; expression position does, because
/// `<` is a real operator here and `a < b` closes just as cleanly as
/// `f<T>`. So this fires only on an angle-balanced group followed by `::`
/// (a further qualified segment — nothing valid puts `::` after a
/// comparison) or by `(` (a generic call), and the call shape additionally
/// requires the group to hold no top-level comma.
///
/// That comma is the whole difference between a misread and a broken
/// program: `g(a < b, c > (d))` — two comparisons as call arguments,
/// legal and well-typed — is otherwise token-for-token a one-argument call
/// on `a::<b, c>`. Refusing it costs only the correction on a
/// MULTI-argument bare-angle call (`f<A, B>(x)`, left to read as
/// comparisons, as at any earlier commit). What remains ambiguous is
/// `a < b > (d)`, deliberately read as the call: `a < b` is a `bool` and
/// `>` wants numbers, so no well-typed program is spelled that way, while
/// the call is a typo people really make.
fn bare_angle_generic_args_expr(p: &Parser<'_>) -> bool {
    let Some(group) = scan_bare_angle_group(p) else {
        return false;
    };
    match p.nth(group.len) {
        COLON2 => true,
        L_PAREN => !group.top_level_comma,
        _ => false,
    }
}

/// A balanced `<...>` group found by [`scan_bare_angle_group`].
struct BareAngleGroup {
    /// Token count from the opening `<` through its match: `p.nth(len)` is
    /// the first token past the group.
    len: usize,
    /// Whether a `,` separates arguments at the group's own level.
    top_level_comma: bool,
}

/// Bounded, token-only lookahead from an opening `<`: the group running
/// from that `<` through its match, or `None` if no match is in reach.
///
/// Everything except the scan bound and `EOF` is judged at nest 0 — outside
/// any paren, bracket or brace pair opened after the `<`. Angles included:
/// a `>` deeper in closes nothing here (`a < f(b > (c))` is a comparison
/// around a call whose argument is another one, not a group), while a real
/// argument's own angles balance within it, so ignoring them costs nothing.
///
/// Parens and brackets nest legitimately inside an argument (`Vec<[T; 4]>`,
/// `Vec<fn(T) -> U>`); braces do not on their own — an ordinary block would
/// swallow the rest of a function body hunting for a `>` — so only the two
/// legal shapes, `const { ... }` and `struct { ... }`, are let through, by
/// peeking back at the keyword that must introduce them.
///
/// Bails on: the scan bound (a `<` this far from any `>` was never a
/// turbofish); `EOF`; a brace that is not one of those two shapes; or, at
/// nest 0, a comparison operator, a `=>`, a `;`, or a statement/item
/// keyword — none of which can appear at an argument list's own level,
/// though all are ordinary content deeper in.
fn scan_bare_angle_group(p: &Parser<'_>) -> Option<BareAngleGroup> {
    const SCAN_BOUND: usize = 128;
    if !p.at(L_ANGLE) {
        return None;
    }
    let mut angle = 0i32;
    let mut nest = 0i32;
    let mut top_level_comma = false;
    for k in 0..SCAN_BOUND {
        match p.nth(k) {
            EOF => return None,
            L_ANGLE if nest == 0 => angle += 1,
            R_ANGLE if nest == 0 => {
                angle -= 1;
                if angle == 0 {
                    return Some(BareAngleGroup {
                        len: k + 1,
                        top_level_comma,
                    });
                }
            }
            L_PAREN | L_BRACKET => nest += 1,
            R_PAREN | R_BRACKET => {
                nest -= 1;
                if nest < 0 {
                    return None;
                }
            }
            L_BRACE if k > 0 && matches!(p.nth(k - 1), CONST_KW | STRUCT_KW) => nest += 1,
            L_BRACE => return None,
            R_BRACE => {
                nest -= 1;
                if nest < 0 {
                    return None;
                }
            }
            COMMA if angle == 1 && nest == 0 => top_level_comma = true,
            // `T.&::<@a>`, `@a + @b`, `Self = T`, `fn(T) -> U` are all legal at
            // an argument list's own level; the equality/ordering operators and
            // a match arm's `=>` are not, so finding one there means this was
            // a chain of comparisons. Inside a `const { a == b }` argument
            // they are ordinary content, which is why this arm — like the
            // angle counters and every bail but the brace — reads `nest`.
            EQ2 | NEQ | LTEQ | GTEQ | FAT_ARROW if nest == 0 => return None,
            SEMICOLON if nest == 0 => return None,
            LET_KW | WITH_KW | ONLY_KW | IMPL_KW | FOR_KW if nest == 0 => return None,
            kind if nest == 0 && only_starts_item(kind) => return None,
            _ => {}
        }
    }
    None
}

/// One turbofish argument. Disambiguated by form, not by the declaration
/// (trees stay stable under declaration edits). The const-arg forms are:
///
/// - a literal-shaped token (`42`, `"x"`, `true`, `false`) — const by form;
/// - `const` + a bare name (`const N`) — a forced value reading of a name
///   that would otherwise parse as a type;
/// - `const` + a literal (`const 42`) — also legal;
/// - `const { ... }` — a const block, delegated to the shared const-block
///   parser so its const-context checking, staging, evaluation and blame all
///   come from the existing `const { ... }` machinery unchanged.
///
/// A NAMED argument (`Self = Type`) is recognized by form too — a bare name
/// followed by `=`. TR01 gives v1 exactly one nameable argument (`Self`,
/// position irrelevant); the grammar accepts any name and leaves "only
/// `Self` is nameable" to semantics, so the tree stays stable and the
/// diagnostic can be precise.
///
/// Everything else — any type, including the `_` hole — parses as `TYPE_ARG`.
/// Whether a given position actually accepts a const or a type is a semantic
/// question, deferred.
///
/// There is no additive-precedence or paren escape any more, and a bare
/// braced block is not accepted either: a compound expression must be
/// written `const { ... }` (the `const` keyword is required in v1). A bare
/// `>`/`<` still closes the list, so comparisons live inside a const block.
///
/// A `TYPE_ARG`'s type is parsed with the ordinary `type_` grammar, which
/// means a nested turbofish (`Pair::<Pair::<usize>>`) parses today as a
/// side effect — there is no lexer-level `>>` merge in this language (every
/// `>` is its own token), so no ambiguity forces restricting this. Nothing
/// downstream acts on nested generic args yet.
fn generic_arg(p: &mut Parser<'_>) {
    // `Self = Type` — a named argument, recognized by the two-token
    // `IDENT EQ` lookahead (nothing else follows a bare name with `=` in
    // an argument list).
    if p.at(IDENT) && p.nth(1) == EQ {
        let m = p.start();
        name_ref(p);
        p.bump(EQ);
        type_(p);
        m.complete(p, NAMED_ARG);
        return;
    }
    match p.current() {
        // Region by form: the `@` sigil. `@a`, the wildcard `@_`, or the
        // join `@a + @b` — one argument, several regions, "outlived by all
        // of them" (`+` reads as conjunction here, exactly as bound
        // composition does).
        REGION_IDENT => {
            let m = p.start();
            p.bump(REGION_IDENT);
            while p.eat(PLUS) {
                region_bound(p);
            }
            m.complete(p, REGION_ARG);
        }
        // Const by form: a bare literal.
        INT_NUMBER | STRING | CHAR | TRUE_KW | FALSE_KW => {
            let m = p.start();
            let lit = p.start();
            p.bump_any();
            lit.complete(p, LITERAL);
            m.complete(p, CONST_ARG);
        }
        // A bare braced block is not a const arg in v1 — the `const` keyword
        // is required (`const { ... }`). Consume the block under an ERROR
        // node so recovery is clean, and point at the required spelling.
        L_BRACE => {
            let m = p.start();
            p.error("a braced const argument must be written `const { ... }`");
            block_expr(p);
            m.complete(p, ERROR);
        }
        // `const { ... }` — a const block; delegate to the shared parser so
        // the tree and its compile-time semantics (const-context checking,
        // staging, evaluation, blame) come from the existing `const { ... }`
        // machinery unchanged.
        CONST_KW if p.nth(1) == L_BRACE => {
            let m = p.start();
            const_block_expr(p);
            m.complete(p, CONST_ARG);
        }
        CONST_KW => {
            let m = p.start();
            p.bump(CONST_KW);
            // After `const`, only a bare name (forced value reading) or a
            // literal is legal. A compound expression must be a const block —
            // `const N + 1` and `const (a > b)` are gone; point at braces.
            match p.current() {
                INT_NUMBER | STRING | CHAR | TRUE_KW | FALSE_KW => {
                    let lit = p.start();
                    p.bump_any();
                    lit.complete(p, LITERAL);
                }
                IDENT => {
                    let path = p.start();
                    name_ref(p);
                    path.complete(p, PATH_EXPR);
                }
                _ => {
                    p.error(
                        "expected a name, literal, or `{ ... }` block after `const`; \
                         wrap a compound expression in `const { ... }`",
                    );
                }
            }
            m.complete(p, CONST_ARG);
        }
        _ => {
            let m = p.start();
            type_(p);
            m.complete(p, TYPE_ARG);
        }
    }
}

/// Whether the token after a `struct`/`enum` keyword opens a type-literal
/// body: `{` directly, or a `::<...>` generic binder (which the body's `{`
/// then follows) — `struct::<T> { a: T }`.
fn at_type_literal_body(p: &Parser<'_>) -> bool {
    p.nth(1) == L_BRACE || (p.nth(1) == COLON2 && p.nth(2) == L_ANGLE)
}

/// [`at_type_literal_body`], or a [`layout_clause`]'s `(` after the keyword:
/// `struct(ordered) { .. }`.
fn at_type_literal_head(p: &Parser<'_>) -> bool {
    at_type_literal_body(p) || p.nth(1) == L_PAREN
}

/// What a [`record_expr`]'s fields are: a `type` declaration's shape
/// declares types, a construction literal defines values.
#[derive(Clone, Copy)]
enum FieldShape {
    Type,
    Value,
}

/// `(ordered)` or `(ordered, u16)` after `struct` or `enum`: the literal's
/// fixed layout, the layout rule's name and, for an enum, its tag type.
/// Validation accepts it only on a `type` declaration's literal.
fn layout_clause(p: &mut Parser<'_>) {
    let m = p.start();
    p.bump(L_PAREN);
    if !p.eat(IDENT) {
        p.error("expected a layout rule: `ordered`");
    }
    if p.eat(COMMA) {
        type_(p);
    }
    p.expect_after_prev(R_PAREN);
    m.complete(p, LAYOUT_CLAUSE);
}

/// `struct { field, field: expr, ... }` — a record literal, with an
/// optional [`layout_clause`] and an optional `::<T, const N: usize>`
/// binder between the keyword and the braces
/// (`type Pair = struct(ordered)::<T> { ... }`). The caller has already
/// confirmed `p.at(STRUCT_KW)` and [`at_type_literal_head`].
fn record_expr(p: &mut Parser<'_>, shape: FieldShape) -> CompletedMarker {
    let m = p.start();
    p.bump(STRUCT_KW);
    if p.at(L_PAREN) {
        layout_clause(p);
    }
    if p.at(COLON2) && p.nth(1) == L_ANGLE {
        generic_param_list(p);
    }
    if !p.expect(L_BRACE, "`{`") {
        return m.complete(p, RECORD_EXPR);
    }
    comma_list(p, R_BRACE, |p| {
        if p.at(DOT3) {
            // Open-record marker: a bare token, validation rejects it later.
            p.bump(DOT3);
        } else {
            record_expr_field(p, shape);
        }
    });
    m.complete(p, RECORD_EXPR)
}

/// `enum { Variant(Type, ...), Variant, ... }` — an enum literal (only
/// meaningful as a `type` declaration's RHS), with an optional layout
/// clause and generic binder like [`record_expr`]'s. The caller has already
/// confirmed `p.at(ENUM_KW)` and [`at_type_literal_head`].
fn enum_expr(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(ENUM_KW);
    if p.at(L_PAREN) {
        layout_clause(p);
    }
    if p.at(COLON2) && p.nth(1) == L_ANGLE {
        generic_param_list(p);
    }
    if !p.expect(L_BRACE, "`{`") {
        return m.complete(p, ENUM_EXPR);
    }
    comma_list(p, R_BRACE, enum_variant);
    m.complete(p, ENUM_EXPR)
}

/// One variant of an enum literal: a name (a declaration, so `NAME` like
/// record-type fields) with an optional parenthesized list of positional
/// payload *types* — payloads are type syntax, not expressions.
fn enum_variant(p: &mut Parser<'_>) {
    let m = p.start();
    if p.at(IDENT) {
        name(p);
    } else {
        p.error("expected a variant name");
    }
    if p.at(L_PAREN) {
        p.bump(L_PAREN);
        comma_list(p, R_PAREN, type_);
    }
    m.complete(p, ENUM_VARIANT);
}

/// A record-literal field, `name[: Type][= value]` (G12): `=` defines, `:`
/// annotates a type, and bare `name` is shorthand for `name = name`. In a
/// construction, a `:` operand only a value can be (`x: 1`, `x: p.x`) is the
/// retired `name: value` spelling, reported on the `:`; in a `type`
/// declaration, only a literal-shaped one is. `pub` superset-parses here, and
/// validation rejects it.
fn record_expr_field(p: &mut Parser<'_>, shape: FieldShape) -> RecordField {
    let m = p.start();
    p.eat(PUB_KW);
    shared_mut(p);
    let name = if p.at(IDENT) {
        let nm = p.start();
        p.bump(IDENT);
        Some(nm.complete(p, NAME_REF))
    } else {
        p.error("expected a field name");
        None
    };
    // The shorthand `name` defines a value.
    let mut reading = Reading::Value;
    if p.at(COLON) {
        match shape {
            FieldShape::Value => {
                let colon = p.reserve_error();
                p.bump(COLON);
                reading = type_or_value(p).reading;
                if reading == Reading::Value {
                    colon.fill_replacing(
                        p,
                        crate::RETIRED_FIELD_COLON,
                        crate::RETIRED_FIELD_COLON_FIX,
                        " =",
                    );
                }
            }
            FieldShape::Type => {
                if matches!(
                    p.nth(1),
                    INT_NUMBER | STRING | CHAR | TRUE_KW | FALSE_KW | MINUS
                ) {
                    p.error_replacing_current(
                        crate::RETIRED_FIELD_COLON,
                        crate::RETIRED_FIELD_COLON_FIX,
                        " =",
                    );
                    p.bump(COLON);
                    expr(p);
                } else {
                    p.bump(COLON);
                    type_(p);
                }
            }
        }
    }
    if p.eat(EQ) {
        expr(p);
        reading = Reading::Value;
    }
    RecordField {
        node: m.complete(p, RECORD_EXPR_FIELD),
        name,
        reading,
    }
}

/// A field's `shared mut` modifier (#186). `shared` is an ordinary word
/// everywhere else, so it counts only right before `mut` at a field's
/// start, where no field name can be followed by `mut`. Parsed on every
/// field shape; validation keeps it to a `type` declaration's struct.
fn shared_mut(p: &mut Parser<'_>) {
    if p.at_word("shared") && p.nth(1) == MUT_KW {
        let m = p.start();
        p.bump(IDENT);
        p.bump(MUT_KW);
        m.complete(p, SHARED_MUT);
    }
}

/// A parsed [`record_expr_field`].
struct RecordField {
    node: CompletedMarker,
    name: Option<CompletedMarker>,
    /// A defining field (`= value`, the shorthand) makes the enclosing
    /// `struct` operand ([`record_type_or_value`]) a value; an annotation
    /// reads as its own operand.
    reading: Reading,
}

// ---- a construction field's `:` operand: a type or a value ----

/// What a [`type_or_value`] operand is by its form.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// Only a type is written this way (`!`, `fn(usize)`, `_`).
    Type,
    /// Only a value is (`1`, `f(x)`, `p.x - 1`).
    Value,
    /// Both are (`other`, `Vec::<usize>`, `[a; 3]`). It stays type syntax,
    /// and hir decides by what its name resolves to.
    Either,
}

/// A parsed [`type_or_value`] operand.
struct Operand {
    reading: Reading,
    /// The innermost node [`Operand::read_as_value`] re-kinds, with the
    /// borrows wrapped around it.
    head: Option<CompletedMarker>,
}

impl Operand {
    fn new(reading: Reading) -> Operand {
        Operand {
            reading,
            head: None,
        }
    }

    /// Re-kind the operand as the value it reads the same as. False, and
    /// nothing changed, when it isn't one.
    fn read_as_value(&self, p: &mut Parser<'_>) -> bool {
        let Some(head) = self.head else {
            return false;
        };
        if self.reading != Reading::Either
            || !std::iter::successors(Some(head), |node| node.parent(p))
                .all(|node| as_value_kind(node.kind(p)).is_some())
        {
            return false;
        }
        let mut node = head;
        loop {
            if let Some(kind) = as_value_kind(node.kind(p)) {
                node.change_kind(p, kind);
            }
            match node.parent(p) {
                Some(parent) => node = parent,
                None => return true,
            }
        }
    }
}

/// The value node a type node reads the same as, child for child.
fn as_value_kind(kind: SyntaxKind) -> Option<SyntaxKind> {
    Some(match kind {
        PATH_TYPE => PATH_EXPR,
        BORROW_TYPE => BORROW_EXPR,
        RAW_PTR_TYPE => ADDR_OF_EXPR,
        _ => return None,
    })
}

/// The operand of a construction field's `:`, parsed once as a type or a
/// value: a cover grammar, the superset of both. It is decided by form as
/// soon as the syntax can tell (a literal, a call, an operator; a `fn` with
/// no body). A form both spell the same is kept as type syntax and read
/// [`Reading::Either`], for name resolution to settle.
fn type_or_value(p: &mut Parser<'_>) -> Operand {
    let reading = match p.current() {
        IDENT => return path_type_or_value(p),
        L_BRACKET => return array_type_or_value(p),
        STRUCT_KW if at_type_literal_body(p) => return record_type_or_value(p),
        FN_KW => return fn_type_or_value(p),
        UNSAFE_KW if p.nth(1) == FN_KW => return fn_type_or_value(p),
        // `()` has no name to decide by: it is the unit type.
        L_PAREN if p.nth(1) == R_PAREN => Reading::Type,
        // The retired prefix borrow, `&T` and `&x` alike.
        AMP => Reading::Either,
        _ if at_expr_start(p) => {
            expr(p);
            return Operand::new(Reading::Value);
        }
        _ => Reading::Type,
    };
    type_(p);
    Operand::new(reading)
}

/// A [`type_or_value`] operand starting with a name. A variant path
/// (`Shape::Circle`) and a segment after an owner's turbofish
/// (`Option::<usize>::Some`) are values by form.
fn path_type_or_value(p: &mut Parser<'_>) -> Operand {
    let m = p.start();
    name_ref(p);
    if p.at(COLON2) {
        p.bump(COLON2);
        if p.at(L_ANGLE) {
            generic_arg_list(p);
            if p.at(COLON2) {
                trailing_qualified_segment(p);
                let node = m.complete(p, PATH_EXPR);
                return value_from(p, node);
            }
        } else if p.at(IDENT) {
            name_ref(p);
            member_generic_args(p);
            let node = m.complete(p, PATH_EXPR);
            return value_from(p, node);
        } else {
            p.error("expected a variant name after `::`");
        }
    } else if let Some(group) = scan_bare_angle_group(p) {
        // The bare-angle typo for `::<` (`Pair<usize, bool>`), which a type
        // and a generic call share; anything else after the group makes the
        // `<` a comparison.
        let ends_operand = match p.nth(group.len) {
            EQ | COMMA | R_BRACE | EOF => true,
            DOT => p.nth(group.len + 1) == AMP,
            _ => false,
        };
        if ends_operand {
            generic_arg_list(p);
        } else if bare_angle_generic_args_expr(p) {
            generic_arg_list(p);
            trailing_qualified_segment(p);
            let node = m.complete(p, PATH_EXPR);
            return value_from(p, node);
        }
    }
    let head = m.complete(p, PATH_TYPE);
    type_or_value_postfix(p, head, Reading::Either)
}

/// A `[` operand: the array type `[T; N]` and the repeat value `[x; 3]`
/// share a form. A list (`[a, b]`), a value element, or a length a type
/// can't have (`[x; n + 1]`) makes it a value.
fn array_type_or_value(p: &mut Parser<'_>) -> Operand {
    let m = p.start();
    p.bump(L_BRACKET);
    if p.eat(R_BRACKET) {
        let node = m.complete(p, ARRAY_EXPR);
        return value_from(p, node);
    }
    let element = type_or_value(p);
    let type_length = p.at(SEMICOLON)
        && match p.nth(1) {
            INT_NUMBER | STRING | CHAR | TRUE_KW | FALSE_KW | IDENT => p.nth(2) == R_BRACKET,
            CONST_KW => true,
            _ => false,
        };
    if type_length && element.reading != Reading::Value {
        let reading = element.reading;
        p.bump(SEMICOLON);
        array_len_arg(p);
        p.expect_after_prev(R_BRACKET);
        let head = m.complete(p, ARRAY_TYPE);
        return type_or_value_postfix(p, head, reading);
    }
    element.read_as_value(p);
    if p.eat(SEMICOLON) {
        expr(p);
        p.expect_after_prev(R_BRACKET);
    } else {
        list_separator(p, R_BRACKET);
        comma_list(p, R_BRACKET, |p| {
            expr(p);
        });
    }
    let node = m.complete(p, ARRAY_EXPR);
    value_from(p, node)
}

/// A `struct { ... }` operand: a record type and a record value share the
/// form until a field defines a value (`a = 1`, or the shorthand `a`). Until
/// then each field's operand is its type, and it becomes the record type.
fn record_type_or_value(p: &mut Parser<'_>) -> Operand {
    let m = p.start();
    p.bump(STRUCT_KW);
    if p.at(COLON2) && p.nth(1) == L_ANGLE {
        generic_param_list(p);
    }
    let mut reading = Reading::Either;
    let mut fields = Vec::new();
    if p.expect(L_BRACE, "`{`") {
        comma_list(p, R_BRACE, |p| {
            if p.at(DOT3) {
                // Open-record marker: a bare token, validation rejects it later.
                p.bump(DOT3);
                return;
            }
            let field = record_expr_field(p, FieldShape::Value);
            reading = match (reading, field.reading) {
                (Reading::Value, _) | (_, Reading::Value) => Reading::Value,
                (Reading::Type, _) | (_, Reading::Type) => Reading::Type,
                _ => Reading::Either,
            };
            fields.push(field);
        });
    }
    if reading == Reading::Value {
        let node = m.complete(p, RECORD_EXPR);
        return value_from(p, node);
    }
    for field in fields {
        field.node.change_kind(p, RECORD_TYPE_FIELD);
        if let Some(name) = field.name {
            name.change_kind(p, NAME);
        }
    }
    let head = m.complete(p, RECORD_TYPE);
    type_or_value_postfix(p, head, reading)
}

/// A `fn` operand: a fn type, unless a `{ }` body follows its signature.
/// Then it was a fn literal, which only a value can be; its parameters were
/// read as a type's, so the literal is kept as an error node, and the `:`
/// error says what to write.
fn fn_type_or_value(p: &mut Parser<'_>) -> Operand {
    let ty = anon_fn_type(p);
    if p.at(L_BRACE) {
        let m = ty.precede(p);
        block_expr(p);
        m.complete(p, ERROR);
        return Operand::new(Reading::Value);
    }
    type_or_value_postfix(p, ty, Reading::Type)
}

/// The postfix borrows a type and a value share (`.&`, `.&mut::<@a>`,
/// `.&raw`) after `head`. If the operand then goes on as only a value can
/// (`.x`, a call, an operator), it is re-kinded as that value and parsed on
/// as an expression.
fn type_or_value_postfix(p: &mut Parser<'_>, head: CompletedMarker, reading: Reading) -> Operand {
    let mut lhs = head;
    while p.at(DOT) && p.nth(1) == AMP {
        let m = lhs.precede(p);
        p.bump(DOT);
        p.bump(AMP);
        lhs = if p.eat(RAW_KW) {
            m.complete(p, RAW_PTR_TYPE)
        } else {
            p.eat(MUT_KW);
            borrow_op_generic_args(p);
            m.complete(p, BORROW_TYPE)
        };
    }
    let operand = Operand {
        reading,
        head: Some(head),
    };
    if at_value_continuation(p) && operand.read_as_value(p) {
        return value_from(p, lhs);
    }
    operand
}

/// Whether the token after an operand can only go on as an expression: a
/// call, an index, a field or deref, or a binary operator.
fn at_value_continuation(p: &Parser<'_>) -> bool {
    matches!(
        p.current(),
        L_PAREN
            | L_BRACKET
            | DOT
            | EQ2
            | NEQ
            | L_ANGLE
            | R_ANGLE
            | LTEQ
            | GTEQ
            | PLUS
            | MINUS
            | STAR
            | SLASH
            | PERCENT
    )
}

/// The rest of an operand that is a value from `lhs` on.
fn value_from(p: &mut Parser<'_>, lhs: CompletedMarker) -> Operand {
    expr_continue(p, lhs, 0);
    Operand::new(Reading::Value)
}

fn block_expr(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(L_BRACE);
    while !p.at(R_BRACE) && !p.at(EOF) {
        match p.current() {
            LET_KW => let_stmt(p),
            // Recover at the enclosing item: don't consume, and leave the
            // "expected `}`" report to the expect below. `const fn` and
            // `const {` are expressions, not a misplaced item, so only bail
            // here when the lookahead rules those out. `type`,
            // `trait` and `use` never start an expression, so they always
            // mean an item.
            kind if only_starts_item(kind) || kind == USE_KW => break,
            CONST_KW if !at_fn_literal(p) && p.nth(1) != L_BRACE => break,
            // `unsafe extern` and `unsafe export` start an item; any other
            // `unsafe` is an expression.
            UNSAFE_KW if at_vouched_item(p) => break,
            SEMICOLON => p.bump_any(),
            _ => {
                let before = p.pos();
                expr_stmt_or_tail(p);
                if p.pos() == before {
                    p.err_and_bump("expected a statement");
                }
            }
        }
    }
    p.expect_after_prev(R_BRACE);
    m.complete(p, BLOCK_EXPR)
}

/// `const { ... }`: caller has already checked `L_BRACE` follows `CONST_KW`.
fn const_block_expr(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(CONST_KW);
    block_expr(p);
    m.complete(p, CONST_BLOCK_EXPR)
}

fn expr_stmt_or_tail(p: &mut Parser<'_>) {
    let m = p.start();
    let parsed = expr(p);
    // No `,` continues a statement, so `2,147` here is one number with
    // digit groups — a tail expression's as much as a statement's.
    p.eat_digit_group_commas();
    // Superset-parse any expression as the assignment target; validation
    // rejects anything but a plain variable. The RHS is parsed with `expr`,
    // which stops before a following `=` (it isn't a binary operator), so
    // `x = y = z` naturally falls through to the `;` expectation below
    // instead of chaining.
    if p.at(EQ) {
        p.bump(EQ);
        expr(p);
        p.expect_after_prev(SEMICOLON);
        m.complete(p, ASSIGN_STMT);
        return;
    }
    if p.eat(SEMICOLON) {
        m.complete(p, EXPR_STMT);
        return;
    }
    if parsed.is_some() && !p.at(R_BRACE) && !p.at(EOF) {
        // The brace rule, one level further in than `item`'s and `member`'s:
        // a statement whose expression ends in `}` closes itself. The `;`
        // stays LEGAL (it is eaten above) — this is a carve-out for the
        // shapes that already end in a brace, not a general
        // optional-semicolon rule, and every other expression still owes
        // its own.
        //
        // What keeps the carve-out this simple is that the expression
        // grammar above is GREEDY and stays greedy — the inverse of Rust's
        // fiat, which declares a statement-position block-tail finished and
        // re-reads a following `-` as the next statement's unary minus. Here
        // `if c { } - 1` is a SUBTRACTION: `-` continues an expression, so
        // `expr_bp` has already taken it before this line runs, `p.prev()`
        // is `1` rather than `}`, and the `;` is owed as usual. The price is
        // the mirror image, and was accepted: a statement that genuinely
        // STARTS with a continuation-shaped token (`-x`, `(f)(x)`, `[a][0]`)
        // right after a block-tail statement needs an explicit `;` between
        // the two to force the split. Continuing across a LINE BREAK is
        // warned about — not refused — one layer out, where trivia is
        // visible (`hir::file_diagnostics`).
        if !value_closed_itself(p) {
            p.error_after_prev(SEMICOLON);
        }
        m.complete(p, EXPR_STMT);
        return;
    }
    // Tail expression (or nothing parsed): no EXPR_STMT wrapper.
    m.abandon(p);
}

fn let_stmt(p: &mut Parser<'_>) {
    let m = p.start();
    p.bump(LET_KW);
    p.eat(MUT_KW);
    pattern(p, "expected a binding name");
    if p.eat(COLON) {
        type_(p);
    }
    // The initializer is optional (deferred initialization, M21); which
    // `let`s may leave it out is validation's call.
    if p.eat(EQ) {
        expr(p);
    }
    p.expect_after_prev(SEMICOLON);
    m.complete(p, LET_STMT);
}

// ---- types ----

fn type_(p: &mut Parser<'_>) {
    let Some(mut lhs) = type_core(p) else { return };
    loop {
        // Postfix raw pointer `T.&raw`, mirroring the expression-side
        // postfix address-of, and the SAFE borrow types
        // `T.&::<@a>` / `T.&mut::<@a>` (DOT AMP without `raw`), whose
        // region rides the borrow operator's own turbofish. Chains the same
        // way its expression dual does (`T.&raw.&raw`,
        // `T.&::<@a>.&::<@b>`). Lexed DOT AMP raw, or DOT AMP [mut].
        if p.at(DOT) && p.nth(1) == AMP {
            let m = lhs.precede(p);
            p.bump(DOT);
            p.bump(AMP);
            if p.at(RAW_KW) {
                p.bump(RAW_KW);
                lhs = m.complete(p, RAW_PTR_TYPE);
            } else {
                p.eat(MUT_KW);
                borrow_op_generic_args(p);
                lhs = m.complete(p, BORROW_TYPE);
            }
            continue;
        }
        break;
    }
}

/// The borrow operator's OWN turbofish. In a TYPE position (`T.&::<@a>`)
/// this is where regions are written, and a signature still requires it;
/// after an EXPRESSION (`x.&mut::<@a>`) the same shape parses here and is
/// then refused by validation. A no-op unless the two-token
/// `COLON2 L_ANGLE` lookahead is there (the same unambiguous gate every
/// other turbofish uses); the list is an ordinary
/// [`generic_arg_list`], so a wrong-kind argument (`T.&::<usize>`) parses
/// into the tree it really is and hir says what was expected.
///
/// The list hangs directly off the `BORROW_TYPE`/`BORROW_EXPR` node, which
/// has no other generic-argument child, so no ownership wrapper is needed
/// (unlike a path's second segment — see [`member_generic_args`]).
fn borrow_op_generic_args(p: &mut Parser<'_>) {
    if !(p.at(COLON2) && p.nth(1) == L_ANGLE) {
        return;
    }
    p.bump(COLON2);
    generic_arg_list(p);
}

/// One bound of a type parameter: a trait name, or the fn bound
/// `Fn(A) -> R` (#223), a name taking a parameter list as a fn type does.
/// Any name before `(` parses as one so validation can refuse the others.
fn bound(p: &mut Parser<'_>) {
    let unsafe_marked = p.at(UNSAFE_KW) && p.nth(1) == IDENT && p.nth(2) == L_PAREN;
    if !unsafe_marked && !(p.at(IDENT) && p.nth(1) == L_PAREN) {
        type_(p);
        return;
    }
    let m = p.start();
    p.eat(UNSAFE_KW);
    name_ref(p);
    fn_type_param_list(p);
    if p.at(THIN_ARROW) {
        ret_type(p);
    }
    m.complete(p, FN_BOUND);
}

/// A fn type: optional `unsafe`, `fn`, an optional binder (`::<...>`), a
/// parameter list of bare types, and an optional return type —
/// `unsafe fn(u8.&raw, usize) -> isize`.
fn anon_fn_type(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.eat(UNSAFE_KW);
    p.bump(FN_KW);
    // A generic binder is parsed here so validation can refuse it with a
    // reason where it is not allowed, rather than a bare "expected `(`".
    if p.at(COLON2) && p.nth(1) == L_ANGLE {
        generic_param_list(p);
    }
    if p.at(L_PAREN) {
        fn_type_param_list(p);
    }
    if p.at(THIN_ARROW) {
        ret_type(p);
    }
    m.complete(p, FN_TYPE)
}

/// A fn TYPE's parameter list. Decided PER PARAMETER, not per list: a named
/// parameter and a bare one may sit side by side, and neither position
/// changes what the other means (`fn(usize, y: usize)` and
/// `fn(x: usize, usize)` are the same type, written two ways).
///
/// Distinct from [`param_list`], which parses a fn LITERAL's parameters:
/// those are PATTERNS and they BIND. A fn type's name binds nothing, so the
/// pattern grammar is not admitted here at all — the same cut Rust makes on
/// fn-pointer types (E0561) — and the shapes that only a pattern could mean
/// are refused where they are written instead of being reinterpreted as
/// something else.
fn fn_type_param_list(p: &mut Parser<'_>) {
    let m = p.start();
    p.bump(L_PAREN);
    comma_list(p, R_PAREN, fn_type_param);
    m.complete(p, PARAM_LIST);
}

/// One parameter of a fn TYPE: a bare `Type`. A leading `mut` or `name:`, or
/// a pattern that parsed as a type and then met its colon (`struct { x }:
/// T`), is consumed into the `PARAM`, so one written mistake costs the
/// reader one message (validation's, which carries the fix), not the rest
/// of the list.
fn fn_type_param(p: &mut Parser<'_>) {
    let m = p.start();
    let at_name = |p: &Parser<'_>| matches!(p.current(), IDENT | HOLE) && p.nth(1) == COLON;
    p.eat(MUT_KW);
    if at_name(p) {
        p.bump_any();
        p.bump(COLON);
    }
    type_(p);
    if p.at(COLON) {
        p.bump(COLON);
        type_(p);
    }
    m.complete(p, PARAM);
}

/// The core (non-postfix) type. Returns `None` only when nothing was parsed
/// (the `_ => error` arm), so the postfix loop in [`type_`] has no operand.
fn type_core(p: &mut Parser<'_>) -> Option<CompletedMarker> {
    let cm = match p.current() {
        L_PAREN => {
            let m = p.start();
            p.bump(L_PAREN);
            p.expect(R_PAREN, "`)` (only the unit type `()` is supported here)");
            m.complete(p, UNIT_TYPE)
        }
        BANG => {
            let m = p.start();
            p.bump(BANG);
            m.complete(p, NEVER_TYPE)
        }
        // The RETIRED prefix raw pointer type `&raw T`. Raw pointers are
        // spelled postfix (`T.&raw`); the prefix form superset-parses into
        // the same `RAW_PTR_TYPE` node (never a silent reinterpretation)
        // with a migration diagnostic.
        AMP if p.nth(1) == RAW_KW => {
            let m = p.start();
            p.error("raw pointer types are spelled postfix: `T.&raw`");
            p.bump(AMP);
            p.bump(RAW_KW);
            type_(p);
            m.complete(p, RAW_PTR_TYPE)
        }
        // The RETIRED prefix safe borrow type `&T` / `&mut T`. Safe borrow
        // types are now spelled postfix (`T.&` / `T.&mut`, region turbofish
        // `T.&::<@a>`); the prefix form superset-parses into the same
        // `BORROW_TYPE` node the postfix form produces — never a silent
        // reinterpretation — so hir sees exactly the node it already knows
        // how to handle. The migration diagnostic is validation's job, keyed
        // off the missing leading `DOT`. Legacy `&'a T` is NOT recognized
        // here: the `&` fires its own migration and the freed `'` lexes as
        // an unterminated character literal.
        AMP => {
            let m = p.start();
            p.bump(AMP);
            p.eat(MUT_KW);
            type_(p);
            m.complete(p, BORROW_TYPE)
        }
        // `fn(...) -> ...` and its unsafe-to-call twin, `unsafe fn(...) ->
        // ...`. One arm because they are ONE type constructor differing in
        // one bit: unsafety lives in the function type.
        FN_KW => anon_fn_type(p),
        UNSAFE_KW if p.nth(1) == FN_KW => anon_fn_type(p),
        // `unsafe` in type position with no `fn` after it. The marker
        // belongs to a FUNCTION type and to nothing else, so say that once
        // and parse the real type that follows — a wrong marker must not
        // cost the reader the rest of the item.
        UNSAFE_KW => {
            p.error("`unsafe` marks a FUNCTION type: `unsafe fn(...) -> ...`");
            p.bump(UNSAFE_KW);
            return type_core(p);
        }
        IDENT => {
            let m = p.start();
            name_ref(p);
            // `Shape::Circle` in type position: parsed so lowering can say
            // "is a variant, not a type" (T04). `Pair::<T>`:
            // a generic type mention, spelled the same as on the expression
            // side.
            if p.at(COLON2) {
                p.bump(COLON2);
                if p.at(L_ANGLE) {
                    generic_arg_list(p);
                } else if p.at(IDENT) {
                    name_ref(p);
                } else {
                    p.error("expected a variant name after `::`");
                }
            } else if p.at(L_ANGLE) {
                // `Pair<T>` — the bare-angle typo for `Pair::<T>` (Rust
                // muscle memory), permanently illegal under G06 but
                // perfectly recognizable, so X03 applies: parse it into the
                // real shape it means — the very `GENERIC_ARG_LIST` the
                // turbofish spelling builds — and let `validation` CORRECT
                // the missing `::`. Unambiguous in type position (there is
                // no comparison operator here), and no lookahead is needed
                // to bound an unclosed `Pair<`: `generic_arg_list`'s own
                // no-progress break and `expect_after_prev(R_ANGLE)` end it
                // exactly where `Pair::<` mid-typing ends.
                generic_arg_list(p);
            }
            m.complete(p, PATH_TYPE)
        }
        HOLE => {
            let m = p.start();
            p.bump(HOLE);
            m.complete(p, HOLE_TYPE)
        }
        // Record types are introduced by `struct`; a bare `{` is not a type.
        STRUCT_KW => record_type(p),
        L_BRACKET => array_type(p),
        _ => {
            p.error("expected a type");
            return None;
        }
    };
    Some(cm)
}

/// `[T; N]` — a fixed-size array type. The length is a const argument in
/// annotation position, so it follows the ruled const-arg forms: a bare
/// literal, a bare (const-param) name, or the `const`-prefixed spellings —
/// including `const { ... }`, which parses here (resilience) but is always
/// rejected semantically (type identity lives on the eval-free path; see
/// `hir`'s annotation mirror).
fn array_type(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(L_BRACKET);
    type_(p);
    if p.expect(SEMICOLON, "`;` (array types are written `[T; N]`)") {
        array_len_arg(p);
    }
    p.expect_after_prev(R_BRACKET);
    m.complete(p, ARRAY_TYPE)
}

/// The length of an [`array_type`]: a `CONST_ARG` node, same shapes as a
/// turbofish's const argument ([`generic_arg`]'s const arms) plus the bare
/// name — the position is unambiguously a value, so no `const` sigil is
/// needed to force the reading.
fn array_len_arg(p: &mut Parser<'_>) {
    match p.current() {
        INT_NUMBER | STRING | CHAR | TRUE_KW | FALSE_KW => {
            let m = p.start();
            let lit = p.start();
            p.bump_any();
            lit.complete(p, LITERAL);
            m.complete(p, CONST_ARG);
        }
        // A bare name: a const parameter (`[T; N]`).
        IDENT => {
            let m = p.start();
            let path = p.start();
            name_ref(p);
            path.complete(p, PATH_EXPR);
            m.complete(p, CONST_ARG);
        }
        // `const { ... }` / `const N` / `const 42` — accepted by the
        // grammar so the tree keeps the user's intent; the block spelling
        // is rejected semantically (see `array_type`'s doc).
        CONST_KW if p.nth(1) == L_BRACE => {
            let m = p.start();
            const_block_expr(p);
            m.complete(p, CONST_ARG);
        }
        CONST_KW => {
            let m = p.start();
            p.bump(CONST_KW);
            match p.current() {
                INT_NUMBER | STRING | CHAR | TRUE_KW | FALSE_KW => {
                    let lit = p.start();
                    p.bump_any();
                    lit.complete(p, LITERAL);
                }
                IDENT => {
                    let path = p.start();
                    name_ref(p);
                    path.complete(p, PATH_EXPR);
                }
                _ => {
                    p.error("expected a name, literal, or `{ ... }` block after `const`");
                }
            }
            m.complete(p, CONST_ARG);
        }
        _ => p.error("expected an array length (a literal or a const parameter name)"),
    }
}

/// `struct { name: Type, name: Type, ... }` — a record type. Dispatched on the
/// leading `struct` keyword; the `{` is expected (not guaranteed) afterwards.
fn record_type(p: &mut Parser<'_>) -> CompletedMarker {
    let m = p.start();
    p.bump(STRUCT_KW);
    if p.at(L_PAREN) {
        // Superset: validation refuses a layout on a structural type.
        layout_clause(p);
    }
    if p.expect(L_BRACE, "`{`") {
        comma_list(p, R_BRACE, |p| {
            if p.at(DOT3) {
                // Open-record marker: a bare token, validation rejects it later.
                p.bump(DOT3);
            } else {
                record_type_field(p);
            }
        });
    }
    m.complete(p, RECORD_TYPE)
}

/// A record-type field: `name: Type`. The name is a declaration, so it is
/// wrapped in `NAME` (like `param`/`pattern`), not `NAME_REF`. `pub`
/// superset-parses (reserved: field visibility isn't supported yet).
fn record_type_field(p: &mut Parser<'_>) {
    let m = p.start();
    p.eat(PUB_KW);
    shared_mut(p);
    if p.at(IDENT) {
        name(p);
    } else {
        p.error("expected a field name");
    }
    if p.eat(COLON) {
        type_(p);
    } else {
        p.error("expected `:` followed by the field's type");
    }
    m.complete(p, RECORD_TYPE_FIELD);
}

fn ret_type(p: &mut Parser<'_>) {
    let m = p.start();
    p.bump(THIN_ARROW);
    type_(p);
    m.complete(p, RET_TYPE);
}
