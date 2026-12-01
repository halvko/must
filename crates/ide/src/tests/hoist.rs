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
