//! The "move the arguments into `let`s" assist on any call.

use super::*;

/// The text after applying the hoist assist offered at `$0`; `None` when
/// none is offered.
fn hoist(text: &str) -> Option<String> {
    let (analysis, file, pos) = fixture(text);
    let assist = analysis
        .assists(file, TextRange::empty(pos.offset))
        .into_iter()
        .find(|fix| fix.label == mir::hoist::LABEL)?;
    let mut fixed = text.replace("$0", "");
    for edit in assist.edits.iter().rev() {
        fixed.replace_range(
            std::ops::Range::<usize>::from(edit.edit.range),
            &edit.edit.insert,
        );
    }
    let (analysis, file, _pos) = fixture(&format!("{fixed}$0"));
    assert_eq!(analysis.diagnostics(file), Vec::new());
    Some(fixed)
}

/// Every operand except a `.&mut` borrow moves into a `let`, in order, on
/// the innermost call the cursor is in, so the `let`s can be reordered.
#[test]
fn the_arguments_of_a_call_move_into_lets_in_order() {
    let fixed = hoist(
        r#"
static bump = fn::<@a>(k: usize, m: usize.&mut::<@a>, j: usize) -> usize { m.* = m.* + k + j; m.* };
static f = fn() -> usize {
    let mut n: usize = 1;
    let mut m: usize = 1;
    bump(n + 1, n.&mut, bump(0, m.&mut, $02))
};
"#,
    );
    expect_test::expect![[r#"

        static bump = fn::<@a>(k: usize, m: usize.&mut::<@a>, j: usize) -> usize { m.* = m.* + k + j; m.* };
        static f = fn() -> usize {
            let mut n: usize = 1;
            let mut m: usize = 1;
            bump(n + 1, n.&mut, { let arg = 0; let arg2 = 2; bump(arg, m.&mut, arg2) })
        };
    "#]].assert_eq(&fixed.unwrap());
}

/// A call whose operands are all `.&mut` borrows has nothing to move, and
/// a borrowed place with a call in it could move: no assist.
#[test]
fn no_assist_where_nothing_moves_or_the_place_could_move() {
    for call in ["bump(n.&mut$0, n.&mut)", "bump2(a[pick()].&mut, $01)"] {
        let text = format!(
            r#"
static bump = fn::<@a, @b>(m: usize.&mut::<@a>, k: usize.&mut::<@b>) -> () {{ }};
static bump2 = fn::<@a>(m: usize.&mut::<@a>, k: usize) -> () {{ }};
static pick = fn() -> usize {{ 0 }};
static f = fn() -> () {{
    let mut n: usize = 1;
    let mut a = [1, 2];
    {call};
}};
"#
        );
        assert_eq!(hoist(&text), None, "{call}");
    }
}

const POINTERS: &str = r#"
static bump = fn::<@a>(m: usize.&mut::<@a>, k: usize) -> usize { m.* = m.* + k; m.* };
static set = fn::<@a, @b>(p: usize.&mut::<@a>.&mut::<@b>, v: usize.&mut::<@a>) -> () { p.* = v; };
static lend = fn(_r: usize.&raw) -> usize { 0 };
"#;

/// `body` inside a function with pointers to pointers in scope.
fn pointers(body: &str) -> String {
    format!(
        r#"{POINTERS}
static f = fn() -> usize {{
    let mut a: usize = 1;
    let mut b: usize = 2;
    let mut q = a.&mut;
    let p = q.&mut;
    {body}
}};
"#
    )
}

/// No assist where a moved operand writes, mutably lends or copies a
/// pointer the borrowed place reaches through a deref, or touches a raw
/// pointer.
#[test]
fn no_assist_where_an_operand_may_change_a_pointer_behind_a_deref() {
    for operand in [
        "{ p.* = b.&mut; 10 }",
        "{ set(p, b.&mut); 10 }",
        "{ let r = p; r.* = b.&mut; 10 }",
        "lend(b.&raw)",
    ] {
        let text = pointers(&format!("bump(p.*.*.&mut, $0{operand})"));
        assert_eq!(hoist(&text), None, "{operand}");
    }
}

/// A copy of a pointer made before the call is not tracked (M07), so a
/// moved operand may not write a pointer behind any deref.
#[test]
fn no_assist_where_an_operand_writes_through_an_earlier_copy() {
    let text = pointers(
        r#"let r = p;
    bump(p.*.*.&mut, $0{ r.* = b.&mut; 10 })"#,
    );
    assert_eq!(hoist(&text), None);
}

/// No assist where a moved operand assigns the pointer a kept place goes
/// through, by its own name or as a field.
#[test]
fn no_assist_where_an_operand_reassigns_the_pointer() {
    for (pointer, kept, operand) in [
        ("let mut q = a.&mut;", "q.*", "{ q = b.&mut; 10 }"),
        (
            "let mut s = struct { f = a.&mut };",
            "s.f.*",
            "{ s.f = b.&mut; 10 }",
        ),
    ] {
        let text = format!(
            r#"
static bump = fn::<@a>(m: usize.&mut::<@a>, k: usize) -> usize {{ m.* = m.* + k; m.* }};
static f = fn() -> usize {{
    let mut a: usize = 1;
    let mut b: usize = 2;
    {pointer}
    bump({kept}.&mut, $0{operand})
}};
"#
        );
        assert_eq!(hoist(&text), None, "{operand}");
    }
}

/// A local callee can be rewritten through a raw pointer.
#[test]
fn no_assist_where_an_operand_may_change_a_local_callee() {
    let text = r#"
static one = fn(_k: usize) -> usize { 1 };
static two = fn(_k: usize) -> usize { 2 };
static f = fn() -> usize {
    let mut g = one;
    g($0{ let r = g.&raw; unsafe { r.* = two; }; 0 })
};
"#;
    assert_eq!(hoist(text), None);
}

/// Lending a pointer to a callee that can only write what it points at
/// leaves the pointer alone, written `q` or `q.*.&`.
#[test]
fn the_assist_moves_an_operand_that_lends_the_pointer() {
    for lent in ["peek(q)", "peek(q.*.&)", "bump(q, 1)"] {
        let text = format!(
            r#"
static bump = fn::<@a>(m: usize.&mut::<@a>, k: usize) -> usize {{ m.* = m.* + k; m.* }};
static peek = fn::<@a>(r: usize.&::<@a>) -> usize {{ r.* }};
static f = fn() -> usize {{
    let mut n: usize = 1;
    let q = n.&mut;
    bump(q.*.&mut, $0{lent})
}};
"#
        );
        let fixed = hoist(&text).unwrap_or_else(|| panic!("no assist for {lent}"));
        assert!(
            fixed.contains(&format!("{{ let arg = {lent}; bump(q.*.&mut, arg) }}")),
            "{fixed}"
        );
    }
}

/// A moved operand that only reads the pointers, or lends an unrelated
/// place mutably, moves.
#[test]
fn the_assist_moves_operands_that_leave_the_pointers_alone() {
    let fixed = hoist(&pointers("bump(p.*.*.&mut, $0p.*.* + bump(b.&mut, 1))"));
    expect_test::expect![[r#"

        static f = fn() -> usize {
            let mut a: usize = 1;
            let mut b: usize = 2;
            let mut q = a.&mut;
            let p = q.&mut;
            { let arg = p.*.* + bump(b.&mut, 1); bump(p.*.*.&mut, arg) }
        };
    "#]]
    .assert_eq(&fixed.unwrap()[POINTERS.len()..]);
}

/// A raw pointer in a moved operand is harmless when the borrowed place
/// goes through no pointer and no index name.
#[test]
fn the_assist_moves_a_raw_pointer_past_a_place_with_a_fixed_address() {
    let fixed = hoist(&pointers(
        "bump(p.*.*.&mut, 0) + bump(a.&mut, $0lend(b.&raw))",
    ));
    expect_test::expect![[r#"

        static f = fn() -> usize {
            let mut a: usize = 1;
            let mut b: usize = 2;
            let mut q = a.&mut;
            let p = q.&mut;
            bump(p.*.*.&mut, 0) + { let arg = lend(b.&raw); bump(a.&mut, arg) }
        };
    "#]]
    .assert_eq(&fixed.unwrap()[POINTERS.len()..]);
}
