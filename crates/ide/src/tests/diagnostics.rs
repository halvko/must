//! Diagnostics as the editor shows them, with their fixes.

use super::*;

const BROKEN: &str = "static = true;";

/// The text after the only diagnostic's one-edit fix, and the fix's label.
fn apply_only_fix(text: &str) -> (String, String) {
    let (analysis, file, _pos) = fixture(&format!("{text}$0"));
    let diagnostics = analysis.diagnostics(file);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
    let fix = diagnostics[0].fix.as_ref().expect("diagnostic has a fix");
    assert_eq!(fix.edits.len(), 1);
    let edit = &fix.edits[0].edit;
    let mut fixed = text.to_owned();
    fixed.replace_range(std::ops::Range::<usize>::from(edit.range), &edit.insert);
    (fix.label.clone(), fixed)
}

/// `text` fixed by the quick fix labelled `label` on its only error.
fn apply_error_fix(text: &str, label: &str) -> String {
    let (analysis, file, _) = fixture(&format!("{text}$0"));
    let errors: Vec<_> = (analysis.diagnostics(file).into_iter())
        .filter(|d| d.severity == crate::Severity::Error)
        .collect();
    assert_eq!(errors.len(), 1, "{errors:#?}");
    let fix = errors[0].fix.as_ref().expect("the error has a fix");
    assert_eq!(fix.label, label);
    apply_fix(text, fix)
}

#[test]
fn a_nullary_unsafe_fn_gets_no_run_lens() {
    // ▶ on a nullary `extern` item has exactly one possible outcome — the
    // unsafe-block refusal — so the button is not offered. Its safe
    // neighbour still is, which is what keeps this a filter rather than a
    // retreat.
    let mut host = AnalysisHost::new();
    let file = host.create_file(
        "test.must".to_owned(),
        "unsafe extern static tick: unsafe fn() -> ();\n\
         static main = fn() -> () { };"
            .to_owned(),
    );
    let names: Vec<String> = host
        .snapshot()
        .run_lenses(file)
        .into_iter()
        .map(|lens| lens.name)
        .collect();
    assert_eq!(names, vec!["main".to_owned()]);
}

#[test]
fn non_block_fn_body_diagnostic_carries_wrap_fix() {
    let (analysis, file, _pos) = fixture("static f = fn true$0;");
    let diagnostics = analysis.diagnostics(file);
    assert_eq!(diagnostics.len(), 1);
    let fix = diagnostics[0].fix.as_ref().expect("diagnostic has a fix");
    assert_eq!(fix.label, "Wrap in `{ }`");
    // Insert "{ " before `true` (offset 14) and " }" after it (offset 18).
    assert_eq!(fix.edits.len(), 2);
    assert_eq!(u32::from(fix.edits[0].edit.range.start()), 14);
    assert_eq!(fix.edits[0].edit.insert, "{ ");
    assert_eq!(u32::from(fix.edits[1].edit.range.start()), 18);
    assert_eq!(fix.edits[1].edit.insert, " }");
}

#[test]
fn an_unused_binding_is_renamed_with_a_leading_underscore() {
    let (label, fixed) = apply_only_fix("static f = fn (a: usize, mut b: usize) -> usize { a };");
    assert_eq!(label, "Rename to `_b`");
    assert_eq!(
        fixed,
        "static f = fn (a: usize, mut _b: usize) -> usize { a };"
    );
}

/// In `{ mut b }` one name both selects the field and binds it, so the
/// renamed binding gets a pattern of its own and keeps its `mut`:
/// `{ b = mut _b }`.
#[test]
fn an_unused_shorthand_field_binding_gets_a_pattern_of_its_own() {
    let (label, fixed) = apply_only_fix(
        "static f = fn (r: struct { a: usize, b: usize }) -> usize { let struct { a, mut b } = r; a };",
    );
    assert_eq!(label, "Rename to `_b`");
    assert_eq!(
        fixed,
        "static f = fn (r: struct { a: usize, b: usize }) -> usize { let struct { a, b = mut _b } = r; a };"
    );
}

#[test]
fn missing_semicolon_diagnostic_carries_insert_fix() {
    let (analysis, file, _pos) = fixture(
        r#"
static name = fn {
    let f = fn { "" }$0
    f()
}
"#,
    );
    let diagnostics = analysis.diagnostics(file);
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].message, "expected `;`");
    // Anchored on the closing `}` of `fn { 42 }` (a visible, one-token
    // range a cursor can sit on); the fix inserts right after it.
    assert_eq!(diagnostics[0].range.len(), syntax::TextSize::new(1));
    let fix = diagnostics[0].fix.as_ref().expect("diagnostic has a fix");
    assert_eq!(fix.label, "Insert `;`");
    assert_eq!(fix.edits.len(), 1);
    assert_eq!(fix.edits[0].edit.insert, ";");
    assert!(fix.edits[0].edit.range.is_empty());
    assert_eq!(fix.edits[0].edit.range.start(), diagnostics[0].range.end());
}

#[test]
fn diagnostics_include_mir_findings() {
    // Captures are invisible to name resolution and inference — only MIR
    // lowering notices the binding lives in an enclosing function.
    let (analysis, file, _pos) =
        fixture("static f = fn () -> usize { let a = 1; let g = fn () -> usize { a$0 }; g() };");
    let diagnostics = analysis.diagnostics(file);
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(
        diagnostics[0].message,
        "`a` is a local of an enclosing function; captures are not supported yet"
    );
    // On the `a` inside the nested fn literal.
    assert_eq!(u32::from(diagnostics[0].range.start()), 64);
}

/// A field access on a `let mut q;` read before it is assigned waits for
/// the assignment to type `q`; what is left is the read before the
/// assignment, which MIR's initialization check reports.
#[test]
fn a_deferred_field_access_before_assignment_reports_the_read() {
    let src = r#"
type Point = struct { x: usize, y: usize };
static f = fn (c: bool) -> usize {
    let mut q;
    if c { return q.x; };
    q = Point(struct { x = 1, y = 2 });
    q.y
};
"#;
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let diagnostics = analysis.diagnostics(file);
    let errors: Vec<(u32, &str)> = diagnostics
        .iter()
        .filter(|d| d.severity == crate::Severity::Error)
        .map(|d| (u32::from(d.range.start()), d.message.as_str()))
        .collect();
    // On the `q` of `return q.x`.
    assert_eq!(
        errors,
        [(113, "`q` is used before it is assigned a value")],
        "{diagnostics:?}"
    );
}

/// A member's MIR lowering findings are reported with the file's
/// diagnostics (halvko/must#94).
#[test]
fn diagnostics_include_members_mir_findings() {
    let (analysis, file, _pos) = fixture(
        "type S = struct {} with { impl Self { m = fn () -> usize { let a = 1; let g = fn () -> usize { a$0 }; g() } } };",
    );
    let diagnostics = analysis.diagnostics(file);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].message,
        "`a` is a local of an enclosing function; captures are not supported yet"
    );
}

/// A member's loan findings are reported with the file's diagnostics.
#[test]
fn diagnostics_include_members_loan_findings() {
    let src = r#"
type Cell = struct { n: usize } with {
    impl Self {
        leak = fn::<@a>() -> usize.&::<@a> { let n: usize = 5; n.& };
    }
};
"#;
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let diagnostics = analysis.diagnostics(file);
    let errors: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.severity == crate::Severity::Error)
        .map(|d| (&src[d.range], d.message.as_str()))
        .collect();
    assert_eq!(
        errors,
        [(
            "n.&",
            "borrowed value does not live long enough: this borrows a local, but the borrow \
             has to last for `@a`, which outlives the body"
        )]
    );
}

#[test]
fn a_bare_impl_element_is_one_diagnostic() {
    // Its members are not live (no `with` group), so their `Self` is not
    // judged as an unknown type next to the missing-`with` error.
    let src = "type Point = struct { x: usize } impl { origin = fn() -> Self { Point(struct { x = 0 }) }; };";
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let messages: Vec<_> = analysis
        .diagnostics(file)
        .into_iter()
        .map(|d| d.message)
        .collect();
    assert_eq!(
        messages,
        ["an `impl` goes inside a `with` group: `with { impl Self { ... } }`"]
    );
}

#[test]
fn diagnostics_include_const_check_findings() {
    // Item initializers are const contexts; `double` is a plain `fn`, so
    // calling it there is rejected — squiggle on the callee.
    let src = "static double = fn (n: usize) -> usize { n * 2 };\nstatic x: usize = double(2);";
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let diagnostics = analysis.diagnostics(file);
    let errors: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.severity == crate::Severity::Error)
        .collect();
    assert_eq!(errors.len(), 1, "diagnostics: {diagnostics:?}");
    assert_eq!(
        errors[0].message,
        "cannot call `double` in a const context; marking it `const fn` would allow this"
    );
    // On the callee `double` of the call, not the whole call expression.
    assert_eq!(&src[errors[0].range], "double");
    assert!(
        u32::from(errors[0].range.start()) > 50,
        "the use, not the definition"
    );
    assert_eq!(
        errors[0].related.len(),
        2,
        "related: {:?}",
        errors[0].related
    );
    assert_eq!(errors[0].related[0].message, "`double` is defined here");
    assert_eq!(&src[errors[0].related[0].range], "double");
    // The second hint explains why the call site is a const context at
    // all: it's directly in `x`'s own initializer, so it cites `x`'s
    // leading `static` keyword.
    assert_eq!(
        errors[0].related[1].message,
        "this item's initializer is a const context"
    );
    assert_eq!(&src[errors[0].related[1].range], "static");
    // The trap the const-check violation plants is `Trap`, an
    // already-reported diagnostic, so const-eval adds no "constant
    // evaluation failed" companion.
    assert!(
        diagnostics
            .iter()
            .all(|d| !d.message.starts_with("constant evaluation")),
        "diagnostics: {diagnostics:?}"
    );
}

#[test]
fn assign_to_immutable_squiggles_the_lhs_name_with_related_info() {
    // The squiggle sits on the assignment's LHS use of `x`; the related
    // hint points back at the `let`'s binding name, where `mut` is missing.
    let src = "static f = fn { let x: usize = 1; x = 2; };";
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let diagnostics = analysis.diagnostics(file);
    let errors: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.severity == crate::Severity::Error)
        .collect();
    assert_eq!(errors.len(), 1, "diagnostics: {diagnostics:?}");
    assert_eq!(
        errors[0].message,
        "cannot assign to `x`: it is not declared `mut`"
    );
    // The LHS use (offset 34), not the declaration (offset 20).
    assert_eq!(&src[errors[0].range], "x");
    assert_eq!(u32::from(errors[0].range.start()), 34);
    assert_eq!(errors[0].related.len(), 1);
    assert_eq!(
        errors[0].related[0].message,
        "`x` is declared without `mut` here"
    );
    assert_eq!(&src[errors[0].related[0].range], "x");
    assert_eq!(u32::from(errors[0].related[0].range.start()), 20);
}

#[test]
fn field_assign_to_immutable_root_offers_the_make_mut_fix() {
    // Same machinery as the plain-assignment case: the squiggle sits on
    // the ROOT name inside the place, the message carries the field path,
    // and the fix inserts `mut ` at the binding's declaration.
    let src = "static f = fn { let p: struct { x: usize } = struct { x = 1 }; p.x = 2; };";
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let diagnostics = analysis.diagnostics(file);
    let errors: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.severity == crate::Severity::Error)
        .collect();
    assert_eq!(errors.len(), 1, "diagnostics: {diagnostics:?}");
    assert_eq!(
        errors[0].message,
        "cannot assign to `p.x`: `p` is not declared `mut`"
    );
    // The root `p` inside the place (offset 63), not the whole `p.x`.
    assert_eq!(&src[errors[0].range], "p");
    assert_eq!(u32::from(errors[0].range.start()), 63);
    let fix = errors[0].fix.as_ref().expect("diagnostic has a fix");
    assert_eq!(fix.label, "Make `p` mutable");
    assert_eq!(fix.edits.len(), 1);
    assert_eq!(fix.edits[0].edit.insert, "mut ");
    // Right before the declaration's `p` (offset 20).
    assert_eq!(u32::from(fix.edits[0].edit.range.start()), 20);
}

#[test]
fn diagnostics_include_failing_const_blocks_in_uncalled_fns() {
    // Nothing ever calls `f`, but its `const { … }` is compile-time code:
    // the panic is a check-time diagnostic, at the failure inside the block.
    let src = r#"static f = fn { const { panic("boom") }; };"#;
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let diagnostics = analysis.diagnostics(file);
    assert_eq!(diagnostics.len(), 1, "diagnostics: {diagnostics:?}");
    assert_eq!(diagnostics[0].message, "constant evaluation panicked: boom");
    assert_eq!(&src[diagnostics[0].range], r#"panic("boom")"#);
}

#[test]
fn const_block_trap_failure_is_not_double_reported() {
    // `print` in a `const` block already has a const-check squiggle;
    // forcing the block runs into the trap MIR planted for that same
    // violation — a `Trap` failure must add nothing.
    let src = r#"static f = fn { const { print("hi") }; };"#;
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let diagnostics = analysis.diagnostics(file);
    let errors: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.severity == crate::Severity::Error)
        .collect();
    assert_eq!(errors.len(), 1, "diagnostics: {diagnostics:?}");
    assert_eq!(
        errors[0].message,
        "cannot call `print` in a const context; const evaluation cannot have side effects"
    );
    assert!(
        diagnostics
            .iter()
            .all(|d| !d.message.starts_with("constant evaluation")),
        "diagnostics: {diagnostics:?}"
    );
}

#[test]
fn diagnostics_include_const_eval_failures() {
    let (analysis, file, _pos) = fixture("static bad: usize = 1 / 0;$0\nstatic also: usize = bad;");
    let diagnostics = analysis.diagnostics(file);
    // Reported once at the origin, not re-reported by the propagating user.
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(
        diagnostics[0].message,
        "constant evaluation failed: attempt to divide by zero"
    );
    // On `1 / 0`.
    assert_eq!(u32::from(diagnostics[0].range.start()), 20);
    assert_eq!(u32::from(diagnostics[0].range.end()), 25);
}

#[test]
fn unused_static_with_panicking_initializer_is_reported_at_check_time() {
    // Statics are eager, not lazy — every item is evaluated at check
    // time regardless of whether anything (transitively) calls or uses it.
    // `x` is never referenced by anything here; its panic must still show up
    // as a check-time diagnostic. This pins behavior that already falls out
    // of `Analysis::diagnostics` forcing `eval::const_value` for every item
    // in the file (not just reachable ones).
    let (analysis, file, _pos) = fixture(r#"static x = panic("boom");$0"#);
    let diagnostics = analysis.diagnostics(file);
    assert_eq!(diagnostics.len(), 1, "diagnostics: {diagnostics:?}");
    assert_eq!(diagnostics[0].message, "constant evaluation panicked: boom");
    assert_eq!(diagnostics[0].severity, crate::Severity::Error);
}

#[test]
fn hole_named_item_reports_the_dead_code_warning_and_any_panic() {
    // A hole-named item's value can never be used (dead-code warning), but
    // since statics are eager it is still evaluated — a panic is the
    // one side effect const contexts allow, so it still surfaces as its own
    // error alongside the warning.
    let (analysis, file, _pos) = fixture(r#"static _ = panic("x");$0"#);
    let diagnostics = analysis.diagnostics(file);
    assert_eq!(diagnostics.len(), 2, "diagnostics: {diagnostics:?}");
    let warning = diagnostics
        .iter()
        .find(|d| d.severity == crate::Severity::Warning)
        .expect("expected the dead-code warning");
    assert_eq!(
        warning.message,
        "this item binds nothing and its value cannot be used"
    );
    let error = diagnostics
        .iter()
        .find(|d| d.severity == crate::Severity::Error)
        .expect("expected the panic error");
    assert_eq!(error.message, "constant evaluation panicked: x");
    // With a clean initializer the warning is all there is.
    let (analysis, file, _pos) = fixture("static _: usize = 5;$0");
    let diagnostics = analysis.diagnostics(file);
    assert_eq!(diagnostics.len(), 1, "diagnostics: {diagnostics:?}");
    assert_eq!(
        diagnostics[0].message,
        "this item binds nothing and its value cannot be used"
    );
    assert_eq!(diagnostics[0].severity, crate::Severity::Warning);
}

#[test]
fn diagnostics_include_name_errors() {
    let (analysis, file, _pos) = fixture("static f = fn { missing$0() };");
    let diagnostics = analysis.diagnostics(file);
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].message, "unresolved name `missing`");
}

// ---------------------------------------------------------------------------
// File lifecycle at this level: a closed document reads as empty, and the
// same handle analyzes again once it has text.
// ---------------------------------------------------------------------------

#[test]
fn a_closed_file_analyzes_again_on_the_same_handle() {
    let mut host = AnalysisHost::new();
    let file = host.create_file("test.must".to_owned(), BROKEN.to_owned());
    assert_eq!(host.snapshot().diagnostics(file).len(), 1);

    host.close_file(file);
    assert_eq!(host.snapshot().diagnostics(file), vec![]);

    host.set_file_text(file, BROKEN.to_owned());
    assert_eq!(host.snapshot().diagnostics(file).len(), 1);

    host.set_file_text(file, "static a: usize = 1;".to_owned());
    assert_eq!(host.snapshot().diagnostics(file), vec![]);
}

#[test]
fn a_capability_answer_follows_an_edit_to_a_reachable_declaration() {
    // `Box::<Res>` is judged from `Box`'s summary, memoized per
    // declaration. The memo reads other declarations to build itself, so
    // an edit to any of them has to reach it — in both directions, since
    // a stale answer is wrong either way round. Both hops are pinned: the
    // declaration the answer is memoized on (`Box`), and one it only
    // READS (`Res`, two edges from `f`).
    let pointer = "type Res = struct { fd: usize } only move;\n\
                   type Box = struct::<T> { p: T.&raw };\n\
                   static f = fn(_x: Box::<Res>) -> usize { 1 };\n";
    let held = pointer.replace("p: T.&raw", "p: T");
    let mut host = AnalysisHost::new();
    let file = host.create_file("test.must".to_owned(), pointer.to_owned());
    assert_eq!(host.snapshot().diagnostics(file), vec![]);

    host.set_file_text(file, held);
    let errors: Vec<_> = host
        .snapshot()
        .diagnostics(file)
        .into_iter()
        .filter(|d| d.severity == crate::Severity::Error)
        .map(|d| d.message)
        .collect();
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert!(
        errors[0].starts_with("`_x` is not consumed on this path"),
        "{errors:#?}"
    );

    // Two hops: `Res` is not mentioned by `Box`'s own text as a linear —
    // it is the argument. Making it forgettable must reach `f` through
    // `Box`'s summary, and putting it back must reach it again.
    let held_forgettable = pointer
        .replace("p: T.&raw", "p: T")
        .replace(" only move", "");
    host.set_file_text(file, held_forgettable);
    assert_eq!(host.snapshot().diagnostics(file), vec![]);

    host.set_file_text(file, pointer.replace("p: T.&raw", "p: T"));
    let errors: Vec<_> = host
        .snapshot()
        .diagnostics(file)
        .into_iter()
        .filter(|d| d.severity == crate::Severity::Error)
        .map(|d| d.message)
        .collect();
    assert_eq!(errors.len(), 1, "{errors:#?}");

    host.set_file_text(file, pointer.to_owned());
    assert_eq!(host.snapshot().diagnostics(file), vec![]);
}

#[test]
fn if_branch_mismatch_hint_points_to_other_branch() {
    let src = r#"
static f = fn (n: usize) -> () {
    let x = if n == 0 { n } else { "one" };
    print("done");
}
"#;
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let diagnostics = analysis.diagnostics(file);
    let mismatch = diagnostics
        .iter()
        .find(|d| d.severity == crate::Severity::Error && d.message.contains("incompatible types"))
        .expect("expected an incompatible-types diagnostic");
    assert_eq!(mismatch.related.len(), 1);
    assert_eq!(mismatch.related[0].message, "this branch has type `usize`");
    // The hint points at the value-producing tail expression `1`, not the
    // whole `{ 1 }` block.
    let hint_text = &src[mismatch.related[0].range];
    assert_eq!(hint_text, "n");
}

#[test]
fn related_locations_get_companion_hint_diagnostics() {
    // Every related location also becomes its own hint-severity diagnostic
    // that spells out the connection and links back to the error — editors
    // that render related information as bare underlines (Zed) then explain
    // the underline on hover.
    let src = r#"
static f = fn (n: usize) -> () {
    let x = if n == 0 { n } else { "" };
    print(x);
}
"#;
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let diagnostics = analysis.diagnostics(file);
    let error = diagnostics
        .iter()
        .find(|d| d.severity == crate::Severity::Error)
        .expect("expected the type mismatch");
    assert_eq!(&src[error.range], "n");
    let hints: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.severity == crate::Severity::Info)
        .collect();
    assert_eq!(hints.len(), 2);
    assert_eq!(&src[hints[0].range], "print");
    assert_eq!(
        hints[0].message,
        "this call requires `str` — causes the error on line 3: \
         type mismatch: expected `str`, found `usize`"
    );
    assert_eq!(&src[hints[1].range], "x");
    assert_eq!(
        hints[1].message,
        "this argument needs to be `str` — causes the error on line 3: \
         type mismatch: expected `str`, found `usize`"
    );
    for hint in hints {
        assert_eq!(hint.related.len(), 1);
        assert_eq!(hint.related[0].message, "the error reported here");
        assert_eq!(hint.related[0].range, error.range);
    }
}

#[test]
fn let_annotation_mismatch_hints_at_annotation() {
    let src = r#"
static f = fn (n: usize) -> () {
    let x: str = 42;
    print("done");
}
"#;
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let diagnostics = analysis.diagnostics(file);
    let mismatch = diagnostics
        .iter()
        .find(|d| d.severity == crate::Severity::Error && d.message.contains("type mismatch"))
        .expect("expected a type mismatch diagnostic");
    assert_eq!(mismatch.related.len(), 1);
    assert_eq!(
        mismatch.related[0].message,
        "expected `str` because of this annotation"
    );
    let hint_text = &src[mismatch.related[0].range];
    assert_eq!(hint_text, "str");
}

#[test]
fn let_annotation_mismatch_on_agreeing_if_branches_blames_annotation_not_then_branch() {
    // Branches agree (both usize) but the annotation says str. Each branch
    // is checked against the known annotation and points at it; no
    // spurious IfBranchMismatch blames the then-branch.
    let src = r#"
static f = fn (n: usize) -> () {
    let x: str = if n == 0 { n } else { n + 1 };
    print("done");
}
"#;
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let diagnostics = analysis.diagnostics(file);
    let errors: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.severity == crate::Severity::Error)
        .collect();
    assert_eq!(errors.len(), 2, "diagnostics: {diagnostics:?}");
    for (error, branch) in errors.iter().zip(["n", "n + 1"]) {
        assert_eq!(
            error.message,
            "type mismatch: expected `str`, found `usize`"
        );
        assert_eq!(&src[error.range], branch);
        assert_eq!(error.related.len(), 1);
        assert_eq!(
            error.related[0].message,
            "expected `str` because of this annotation"
        );
        assert_eq!(&src[error.related[0].range], "str");
    }
}

#[test]
fn record_expression_evaluates_cleanly() {
    // Records are typed structurally and have a MIR/eval story
    // (aggregates and field projections) — the "not yet" diagnostic is
    // gone, and a record initializer is exactly as clean as any other.
    let (analysis, file, _pos) = fixture("static p = struct { x = { let n: usize = 1; n } };$0");
    let diagnostics = analysis.diagnostics(file);
    assert_eq!(diagnostics, Vec::new(), "diagnostics: {diagnostics:?}");
}

#[test]
fn type_item_file_evaluates_cleanly() {
    // Type items have no value; the eager check-eval loop must not invent
    // a diagnostic for them.
    let (analysis, file, _pos) =
        fixture("type Foo = struct { x: usize };\nstatic p = Foo(struct { x = 1 });$0");
    let diagnostics = analysis.diagnostics(file);
    assert_eq!(diagnostics, Vec::new(), "diagnostics: {diagnostics:?}");
}

#[test]
fn generic_call_in_an_initializer_evaluates_at_check_time() {
    // The staging refusal is gone: the same fixture now EVALUATES —
    // zero diagnostics, and hovering the item shows the computed value.
    let (analysis, file, _pos) = fixture(
        "static cid = const fn::<T>(x: T) -> T { x };\nstatic v: usize = cid::<usize>(4);$0",
    );
    let diagnostics = analysis.diagnostics(file);
    assert_eq!(diagnostics, vec![], "expected a clean file");
    check_hover(
        "static cid = const fn::<T>(x: T) -> T { x };\nstatic v$0: usize = cid::<usize>(4);",
        "```must\nv: usize = 4\n```",
    );
}

#[test]
fn generic_const_arg_panic_is_a_single_diagnostic_at_the_arg() {
    // A panicking const argument surfaces once, at the argument's range:
    // `const_arg_values` reports it there, and the initializer's own
    // forcing (which fails at the same origin) dedups against it — no
    // double diagnostics.
    let source = "static rep = const fn::<const N: usize>(x: usize) -> usize { x * N };\n\
                  static y: usize = rep::<const { panic(\"nope\") }>(14);";
    let (analysis, file, _pos) = fixture(&format!("{source}$0"));
    let diagnostics = analysis.diagnostics(file);
    assert_eq!(diagnostics.len(), 1, "diagnostics: {diagnostics:?}");
    assert_eq!(diagnostics[0].message, "constant evaluation panicked: nope");
    assert_eq!(
        &source[usize::from(diagnostics[0].range.start())..usize::from(diagnostics[0].range.end())],
        "panic(\"nope\")",
        "the squiggle sits inside the argument"
    );
}

#[test]
fn a_tail_read_through_a_borrow_squiggles_the_read_only() {
    // `r.*` in tail position is read into a temp and copied to the
    // return slot; the refusal sits on the read, once, never on the
    // block.
    let src = "static g = fn::<@a, @b>(out: usize.&mut::<@a>.&mut::<@b>, r: usize.&mut::<@a>) -> usize { out.* = r; r.* };";
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let diagnostics = analysis.diagnostics(file);
    let errors: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.severity == crate::Severity::Error)
        .collect();
    assert_eq!(errors.len(), 1, "diagnostics: {diagnostics:?}");
    assert_eq!(&src[errors[0].range], "r.*");
    assert!(
        errors[0]
            .message
            .starts_with("reading `r.*` here invalidates an exclusive borrow of it"),
        "{}",
        errors[0].message
    );
}

#[test]
fn a_stale_loan_refusal_carries_its_companions() {
    // The squiggle sits on the invalidating access; the two companions
    // name the borrow's mint and the use that keeps it live, in the
    // interpreter's own vocabulary.
    let src = "static bump = fn::<@a>(m: usize.&mut::<@a>) -> () { m.* = m.* + 1; };\n\
               static f = fn() -> usize { let mut n: usize = 1; let a = n.&mut; let b = n.&mut; bump(b); a.* };";
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let diagnostics = analysis.diagnostics(file);
    let errors: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.severity == crate::Severity::Error)
        .collect();
    assert_eq!(errors.len(), 1, "diagnostics: {diagnostics:?}");
    assert_eq!(&src[errors[0].range], "n.&mut");
    assert!(
        errors[0]
            .message
            .starts_with("using `n` mutably here invalidates a borrow of it that is still live"),
        "{}",
        errors[0].message
    );
    assert_eq!(
        errors[0].related.len(),
        2,
        "related: {:?}",
        errors[0].related
    );
    assert_eq!(errors[0].related[0].message, "this borrow was created here");
    assert_eq!(&src[errors[0].related[0].range], "n.&mut");
    assert!(errors[0].related[0].range.start() < errors[0].range.start());
    assert_eq!(errors[0].related[1].message, "and it is still used here");
    // The holder's use is its own read, in `a.*`.
    assert_eq!(&src[errors[0].related[1].range], "a");
}

/// The only error's fix label and the text after applying all its edits;
/// `None` if that error has no fix.
fn apply_whole_fix(text: &str) -> Option<(String, String)> {
    let (analysis, file, _pos) = fixture(&format!("{text}$0"));
    let diagnostics = analysis.diagnostics(file);
    let errors: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.severity == crate::Severity::Error)
        .collect();
    assert_eq!(errors.len(), 1, "{diagnostics:#?}");
    let fix = errors[0].fix.as_ref()?;
    let mut fixed = text.to_owned();
    for edit in fix.edits.iter().rev() {
        fixed.replace_range(
            std::ops::Range::<usize>::from(edit.edit.range),
            &edit.edit.insert,
        );
    }
    Some((fix.label.clone(), fixed))
}

/// The text after applying the fix of every error, each a call-operand
/// refusal; the result must check clean.
fn operand_fix(text: &str) -> String {
    let (analysis, file, _pos) = fixture(&format!("{text}$0"));
    let mut edits = Vec::new();
    for diagnostic in analysis.diagnostics(file) {
        if diagnostic.severity != crate::Severity::Error {
            continue;
        }
        let fix = diagnostic
            .fix
            .unwrap_or_else(|| panic!("no fix: {}", diagnostic.message));
        assert_eq!(
            fix.label, "Move the arguments into `let`s before the call",
            "{}",
            diagnostic.message
        );
        edits.extend(fix.edits);
    }
    edits.sort_by_key(|edit| edit.edit.range.start());
    let mut fixed = text.to_owned();
    for edit in edits.iter().rev() {
        fixed.replace_range(
            std::ops::Range::<usize>::from(edit.edit.range),
            &edit.edit.insert,
        );
    }
    let (analysis, file, _pos) = fixture(&format!("{fixed}$0"));
    assert_eq!(analysis.diagnostics(file), Vec::new());
    fixed
}

const BUMP: &str = r#"
static bump = fn::<@a>(m: usize.&mut::<@a>, k: usize, j: usize) -> () { m.* = m.* + k + j; };
static pair = fn::<@a>(k: usize, m: usize.&mut::<@a>, j: usize) -> () { m.* = m.* + k + j; };
static less = fn::<@a>(m: usize.&mut::<@a>, k: usize) -> bool { m.* < k };
type C = struct { v: usize } with {
    impl Self {
        add = fn::<@b>(c: Self.&mut::<@b>, d: usize) -> () { c.*.v = c.*.v + d; };
        get = fn::<@b>(c: Self.&::<@b>, d: usize) -> usize { c.*.v + d };
    }
};
"#;

/// G24: an operand that changes the place a `.&mut` operand borrows moves,
/// with every operand before it except the borrow, into `let`s of a block
/// replacing the call, so the operands keep their order.
#[test]
fn a_frozen_place_refusal_moves_the_arguments_into_lets() {
    let fixed = operand_fix(&format!(
        "{BUMP}{}",
        r#"
static f = fn() -> usize {
    let mut n: usize = 1;
    bump(n.&mut, n + 1, { n = 5; 2 });
    pair(n, n.&mut, { n = 5; 2 });
    let mut a = [1, 2];
    let i: usize = 0;
    bump(a[i].&mut, { a[1] = 5; 2 }, 0);
    n
};
"#
    ));
    expect_test::expect![[r#"

        static f = fn() -> usize {
            let mut n: usize = 1;
            { let arg = n + 1; let arg2 = { n = 5; 2 }; bump(n.&mut, arg, arg2) };
            { let arg = n; let arg2 = { n = 5; 2 }; pair(arg, n.&mut, arg2) };
            let mut a = [1, 2];
            let i: usize = 0;
            { let arg = { a[1] = 5; 2 }; bump(a[i].&mut, arg, 0) };
            n
        };
    "#]]
    .assert_eq(&fixed[BUMP.len()..]);
}

/// A dot call's receiver is its first operand; a name the file already
/// uses is skipped. A `.&` receiver is minted where it is written, so a
/// later write is an ordinary invalidation, with the same fix.
#[test]
fn a_frozen_place_refusal_on_a_dot_call_moves_only_the_arguments() {
    let fixed = operand_fix(&format!(
        "{BUMP}{}",
        r#"
static f = fn() -> usize {
    let mut c = C(struct { v = 1 });
    let arg: usize = 3;
    c.&mut.add({ c.v = arg; 2 });
    c.&.get({ c.v = arg; 2 })
};
"#
    ));
    expect_test::expect![[r#"

        static f = fn() -> usize {
            let mut c = C(struct { v = 1 });
            let arg: usize = 3;
            { let arg2 = { c.v = arg; 2 }; c.&mut.add(arg2) };
            { let arg2 = { c.v = arg; 2 }; c.&.get(arg2) }
        };
    "#]]
    .assert_eq(&fixed[BUMP.len()..]);
}

/// The block keeps the moved operands where the call runs: once per
/// match arm taken, once per loop iteration, only on its `if` branch.
#[test]
fn a_frozen_place_refusal_fix_stays_where_the_call_runs() {
    let fixed = operand_fix(&format!(
        "{BUMP}{}",
        r#"
static f = fn(c: usize) -> usize {
    let mut n: usize = 1;
    match c { 0 => bump(n.&mut, { n = 5; 2 }, 0), _ => () };
    loop { if less(n.&mut, { n = n + 1; 9 }) { break; } };
    if c > 0 { less(n.&mut, { n = 5; 2 }) } else { false };
    n
};
"#
    ));
    expect_test::expect![[r#"

        static f = fn(c: usize) -> usize {
            let mut n: usize = 1;
            match c { 0 => { let arg = { n = 5; 2 }; bump(n.&mut, arg, 0) }, _ => () };
            loop { if { let arg = { n = n + 1; 9 }; less(n.&mut, arg) } { break; } };
            if c > 0 { { let arg = { n = 5; 2 }; less(n.&mut, arg) } } else { false };
            n
        };
    "#]]
    .assert_eq(&fixed[BUMP.len()..]);
}

/// No fix where moving the operands could change what runs: a place
/// with a call in it, an index a moved operand writes, or a callee a
/// moved operand reassigns.
#[test]
fn a_frozen_place_refusal_has_no_fix_where_the_place_could_move() {
    for body in [
        "bump(a[pick()].&mut, { a[0] = 5; 2 }, 0)",
        "bump(a[i].&mut, { i = 1; a[0] = 5; 2 }, 0)",
        "g(n.&mut, { n = 5; g = bump; 2 }, 0)",
    ] {
        let text = format!(
            r#"{BUMP}
static pick = fn() -> usize {{ 0 }};
static f = fn() -> () {{
    let mut n: usize = 1;
    let mut a = [n, 2];
    let mut i: usize = 0;
    let mut g = bump;
    {body};
}};
"#
        );
        assert_eq!(apply_whole_fix(&text), None, "{body}");
    }
}

/// A moved operand may READ a name the place goes through: the DP shape
/// reads the index, and a member body writes through its `&mut` receiver.
#[test]
fn a_frozen_place_refusal_moves_operands_that_read_the_address() {
    let fixed = operand_fix(&format!(
        "{BUMP}{}",
        r#"
static f = fn::<@a>(c: C.&mut::<@a>) -> usize {
    let mut a = [1, 2];
    let i: usize = 1;
    bump(a[i].&mut, a[i - 1], { a[i] = 5; 2 });
    c.add({ c.*.v = 3; 2 });
    a[0]
};
"#
    ));
    expect_test::expect![[r#"

        static f = fn::<@a>(c: C.&mut::<@a>) -> usize {
            let mut a = [1, 2];
            let i: usize = 1;
            { let arg = a[i - 1]; let arg2 = { a[i] = 5; 2 }; bump(a[i].&mut, arg, arg2) };
            { let arg = { c.*.v = 3; 2 }; c.add(arg) };
            a[0]
        };
    "#]]
    .assert_eq(&fixed[BUMP.len()..]);
}

#[test]
fn a_standalone_file_cannot_import() {
    // No `must.toml` above it: an error at each `use`, offering to create
    // the manifest.
    let mut host = AnalysisHost::new();
    let text = r#"
use util::{a, b};
static main = fn {};
"#;
    let file = host.create_file("main.must".to_owned(), text.to_owned());
    host.set_membership(file, base_db::Membership::Standalone);
    let rendered: String = (host.snapshot().diagnostics(file).iter())
        .map(|d| {
            let fix = d.fix.as_ref().expect("the error offers the manifest");
            assert!(fix.edits.is_empty());
            let new_files: Vec<_> = (fix.new_files.iter())
                .map(|f| (f.beside, f.name.as_str()))
                .collect();
            assert_eq!(new_files, [(file, "must.toml")]);
            format!(
                "{:?} {:?} '{}': {} [{}]\n",
                d.severity, d.range, &text[d.range], d.message, fix.label
            )
        })
        .collect();
    expect_test::expect![[r#"
        Error 5..9 'util': this file isn't in a project (no `must.toml` above it), so it cannot import from `util` [Create `must.toml` here, making this directory a project]
    "#]].assert_eq(&rendered);

    // A file loaded by itself without looking for its library keeps saying
    // just that, with nothing to create.
    host.set_membership(file, base_db::Membership::Unknown);
    let messages: Vec<_> = (host.snapshot().diagnostics(file).into_iter())
        .map(|d| (d.message, d.fix))
        .collect();
    assert_eq!(
        messages,
        [(
            "this file is loaded on its own, so it cannot import from `util`".to_owned(),
            None
        )]
    );
}

#[test]
fn the_prelude_has_no_diagnostics() {
    let host = AnalysisHost::new();
    let analysis = host.snapshot();
    let prelude = base_db::prelude_file(&analysis.db);
    assert_eq!(analysis.diagnostics(prelude), Vec::new());
}

#[test]
fn check_index_does_not_resolve_in_user_code() {
    // `a[i].&raw` calls it by location; the name stays the user's.
    let src = "static f = fn () { check_index(2) };";
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let messages: Vec<_> = analysis
        .diagnostics(file)
        .into_iter()
        .map(|d| d.message)
        .collect();
    assert_eq!(messages, ["unresolved name `check_index`"]);
}

#[test]
fn index_out_of_bounds_does_not_resolve_in_user_code() {
    // The prelude's `index` panics through it; anywhere else the name is
    // the user's own, free like any other.
    let src = "static f = fn () { index_out_of_bounds(1, 2) };";
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let messages: Vec<_> = analysis
        .diagnostics(file)
        .into_iter()
        .map(|d| d.message)
        .collect();
    assert_eq!(messages.len(), 1, "diagnostics: {messages:?}");
    assert_eq!(messages[0], "unresolved name `index_out_of_bounds`");
}

#[test]
fn the_wasm_heap_does_not_resolve_in_user_code() {
    // The prelude's allocator and the builtins it is written with are
    // what `alloc_array` compiles to; a program never names them.
    for name in [
        "heap_state",
        "heap_alloc",
        "heap_alloc_array",
        "heap_start",
        "memory_reserve",
        "heap_ptr",
        "heap_size",
        "HEAP_PAGE",
    ] {
        let src = format!("static f = fn () {{ {name} }};");
        let (analysis, file, _pos) = fixture(&format!("{src}$0"));
        let messages: Vec<_> = analysis
            .diagnostics(file)
            .into_iter()
            .map(|d| d.message)
            .collect();
        assert_eq!(messages, [format!("unresolved name `{name}`")]);
    }
}

#[test]
fn diagnostics_report_an_index_out_of_bounds_in_a_const_context() {
    // `a[i]` calls the prelude's `index`, a const fn, so a const context
    // may index, and an index out of range there is a compile error.
    let src = r#"
static pick = const fn (a: [usize; 3], i: usize) -> usize { a[i] };
static bad: usize = pick([7, 8, 9], 3);"#;
    let (analysis, file, _pos) = fixture(&format!("{src}$0"));
    let diagnostics = analysis.diagnostics(file);
    assert_eq!(diagnostics.len(), 1, "diagnostics: {diagnostics:?}");
    assert_eq!(
        diagnostics[0].message,
        "constant evaluation panicked: index out of bounds: the length is 3 but the index is 3"
    );
    assert_eq!(&src[diagnostics[0].range], "a[i]");
}

#[test]
fn a_leak_blamed_on_a_parameter_offers_the_forget_bound() {
    // A binding left unconsumed...
    let fixed = apply_error_fix(
        "static f = fn::<T>(t: T) -> usize { 1 };",
        "Require `T: forget`",
    );
    assert!(fixed.contains("fn::<T: forget>(t: T)"), "{fixed}");
    assert_eq!(diagnostic_messages(&fixed), ["unused binding `t`"]);
    // ...a `..` skipping a field of that type, after a bound the parameter
    // already has...
    let fixed = apply_error_fix(
        r#"
trait D = requires { d: fn(Self) -> usize; };
type Box = struct::<T> { v: T, n: usize };
static f = fn::<T: D>(b: Box::<T>) -> usize { let Box(struct { n, .. }) = b; n };
"#,
        "Require `T: forget`",
    );
    assert!(
        fixed.contains("fn::<T: D + forget>(b: Box::<T>)"),
        "{fixed}"
    );
    assert_eq!(diagnostic_messages(&fixed), Vec::<String>::new());
    // ...a value discarded...
    let fixed = apply_error_fix(
        "static f = fn::<T>(t: T) -> usize { t; 1 };",
        "Require `T: forget`",
    );
    assert!(fixed.contains("fn::<T: forget>(t: T)"), "{fixed}");
    assert_eq!(diagnostic_messages(&fixed), Vec::<String>::new());
    // ...and a live value assigned over.
    let fixed = apply_error_fix(
        "static f = fn::<T>(t: T, u: T, k: fn(T) -> ()) -> () { let mut x = t; x = u; k(x) };",
        "Require `T: forget`",
    );
    assert!(fixed.contains("fn::<T: forget>(t: T, u: T"), "{fixed}");
    assert_eq!(
        diagnostic_messages(&fixed),
        ["value written to `x` is never read"]
    );
}

#[test]
fn a_leak_with_no_parameter_to_bound_has_no_forget_fix() {
    // A type declared `only move` is linear whatever the binder says.
    let errors = error_diagnostics(
        r#"
type Lin = struct { n: usize } only move;
static f = fn (l: Lin) -> usize { 1 };
"#,
    );
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].fix, None);
    // The owning `type` declares `T`, and its binder takes no bounds yet.
    // TODO: halvko/must#266: the message still offers `T: forget` here.
    let errors = error_diagnostics(
        r#"
type Box = struct::<T> { v: T } with {
    impl Self { f = fn (b: Self) -> usize { 1 }; }
};
"#,
    );
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].fix, None);
    // A trait-impl member's binder must match its requirement's.
    let errors = error_diagnostics(
        r#"
trait M = requires { m: fn::<W>(W, usize) -> usize; };
type P = struct { v: usize } with {
    impl M { m = fn::<W>(w: W, x: usize) -> usize { x }; }
};
"#,
    );
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].fix, None);
}

fn error_diagnostics(text: &str) -> Vec<crate::Diagnostic> {
    let (analysis, file, _) = fixture(&format!("{text}$0"));
    (analysis.diagnostics(file).into_iter())
        .filter(|d| d.severity == crate::Severity::Error)
        .collect()
}

#[test]
fn a_conversion_that_may_not_fit_is_fixed_with_try_into_and_unwrap() {
    let text = "static f = fn (x: u64) -> u8 { x.into::<u8>() + 1 };";
    let (label, fixed) = apply_whole_fix(text).expect("the error has a fix");
    assert_eq!(label, "Use `try_into` and `unwrap`");
    assert_eq!(
        fixed,
        "static f = fn (x: u64) -> u8 { x.try_into::<u8>().unwrap() + 1 };"
    );
    let (analysis, file, _pos) = fixture(&format!("{fixed}$0"));
    assert_eq!(analysis.diagnostics(file), Vec::new());
}
