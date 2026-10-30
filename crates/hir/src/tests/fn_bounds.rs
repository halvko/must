//! Fn bounds (`F: Fn(A) -> R`): calling a bounded parameter, and what a call
//! site must pass for it.

use super::*;

#[test]
fn fn_bound_makes_a_param_callable() {
    // The literal learns `n: usize` from the bound, and `four` passes its
    // own `G` through. Copying and discarding are checked in mir's moves
    // tests.
    check_diagnostics(
        r#"
static twice = fn::<F: Fn(usize) -> usize>(f: F, x: usize) -> usize { f(f(x)) };
static four = fn::<G: Fn(usize) -> usize>(g: G, x: usize) -> usize { twice(g, twice(g, x)) };
static unused = fn::<G: Fn() -> ()>(g: G) -> () { () };
static map = fn::<T, U, F: Fn(T) -> U>(x: T, f: F) -> U { f(x) };
static double = fn (n: usize) -> usize { n * 2 };
static main = fn () -> bool {
    let a = twice(double, 1) + four(fn (n) { n + 1 }, 0);
    map(a, fn (n: usize) -> bool { n == 8 })
};
"#,
        expect![[r#""#]],
    );
}

#[test]
fn fn_bound_settles_before_the_result_is_used() {
    // A named fn fixes `U` at the call, also through a `let`-bound callee,
    // so `.a` reads a field of `Pair`; a join of the caller's own `G` passes
    // through like `G` itself.
    check_diagnostics(
        r#"
type Pair = struct { a: usize, b: usize };
static map = fn::<T, U, F: Fn(T) -> U>(x: T, f: F) -> U { f(x) };
static make = fn (n: usize) -> Pair { Pair(struct { a = n, b = n }) };
static named = fn () -> usize { map(1, make).a };
static through_a_let = fn () -> usize { let m = map; m(1, make).a };
static twice = fn::<F: Fn(usize) -> usize>(f: F, x: usize) -> usize { f(f(x)) };
static joined = fn::<G: Fn(usize) -> usize>(g: G, c: bool) -> usize {
    let h = if c { g } else { g };
    twice(h, 1)
};
static chained = fn::<G: Fn(usize) -> usize>(g: G, c: bool, d: bool) -> usize {
    let h = if c { g } else { g };
    let k = if d { h } else { h };
    twice(k, 1) + twice(if c { k } else { h }, 1)
};
"#,
        expect![[r#""#]],
    );
}

#[test]
fn fn_bound_is_what_a_call_site_must_pass() {
    // A call site's argument, and a caller's own fn bound passed through,
    // are both held to the callee's bound.
    check_diagnostics(
        r#"
static call = fn::<F: Fn(usize) -> usize>(f: F) -> usize { f(1) };
static narrow = fn (n: u8) -> u8 { n };
static a = fn () -> usize { call(narrow) };
static b = fn::<G: Fn(u8) -> u8>(g: G) -> usize { call(g) };
static c = fn::<G>(g: G) -> usize { call(g) };
"#,
        expect![[r#"
            141..147: type mismatch: expected `fn(usize) -> usize`, found `fn(u8) -> u8` (required by the bound `F: Fn(usize) -> usize` on `call` at 136..140)
            207..208: type mismatch: expected `fn(usize) -> usize`, found `fn(u8) -> u8` (required by the bound `F: Fn(usize) -> usize` on `call` at 202..206)
            254..255: type mismatch: expected `fn(usize) -> usize`, found `G` (required by the bound `F: Fn(usize) -> usize` on `call` at 249..253)
        "#]],
    );
}

#[test]
fn fn_bound_on_a_member() {
    // An inherent member's fn bound holds its dot-call and its path call to
    // the bound; the hint names the bound at the member.
    check_diagnostics(
        r#"
type Counter = struct { n: usize } with {
    impl Self {
        apply = fn::<F: Fn(usize) -> usize>(c: Self, f: F) -> usize { f(c.n) };
    }
};
static ok = fn (c: Counter) -> usize { c.apply(fn (x) { x * 10 }) };
static bad = fn (c: Counter) -> usize { c.apply(fn (x: u8) -> u8 { x }) };
static narrow = fn (n: u8) -> u8 { n };
static by_path = fn (c: Counter) -> usize { Counter::apply(c, narrow) };
"#,
        expect![[r#"
            265..287: type mismatch: expected `fn(usize) -> usize`, found `fn(u8) -> u8` (required by the bound `F: Fn(usize) -> usize` on `apply` at 259..264)
            394..400: type mismatch: expected `fn(usize) -> usize`, found `fn(u8) -> u8` (required by the bound `F: Fn(usize) -> usize` on `apply` at 376..390)
        "#]],
    );
}

#[test]
fn fn_bound_on_a_requirement_is_refused() {
    // TODO(#223): a requirement's fn bound is refused.
    check_diagnostics(
        r#"
trait Run = requires {
    run: fn::<F: Fn(usize) -> usize>(F, Self) -> usize;
} with {
    impl usize {
        run = fn::<F: Fn(usize) -> usize>(f: F, x: usize) -> usize { f(x) };
    }
};
"#,
        expect![[r#"
            41..59: a fn bound on a requirement's parameter is not supported yet
        "#]],
    );
}

#[test]
fn fn_bound_member_is_matched_in_presence_only() {
    // TODO(#223): `wide`'s different bound passes the binder
    // match. The requirement's own refusal is the one expected line.
    check_diagnostics(
        r#"
trait Wide = requires {
    wide: fn::<F: Fn(usize) -> usize>(F, Self) -> usize;
} with {
    impl bool {
        wide = fn::<F: Fn(u8) -> u8>(f: F, x: bool) -> usize { 1 };
    }
};
"#,
        expect![[r#"
            43..61: a fn bound on a requirement's parameter is not supported yet
        "#]],
    );
}

#[test]
fn fn_bound_on_a_member_without_one_in_its_requirement_mismatches() {
    check_diagnostics(
        r#"
trait Go = requires {
    go: fn::<F>(F, Self) -> usize;
} with {
    impl usize {
        go = fn::<F: Fn(usize) -> usize>(f: F, x: usize) -> usize { f(x) };
    }
};
"#,
        expect![[r#"
            92..94: member `go`'s generic binder does not match `Go`'s requirement (arity, kinds and bounds must agree, the bounds in the requirement's order) (`go` is required by `Go` here at 27..29)
        "#]],
    );
}

#[test]
fn a_refused_fn_bound_shape_does_not_make_a_param_callable() {
    // Only the `Fn(..)` node is a fn bound: a fn type, a bare `Fn` or
    // another name with a parameter list is refused by the parser alone
    // and leaves its param uncallable, with no trait lookup behind it.
    check_diagnostics(
        r#"
static a = fn::<F: fn(usize) -> usize>(f: F) -> usize { f(1) };
static b = fn::<F: Fn>(f: F) -> usize { f(1) };
static c = fn::<F: Wrap(usize) -> usize>(f: F) -> usize { f(1) };
"#,
        expect![[r#"
            20..38: a fn type is not a bound: the fn bound is written `Fn(..) -> ..`
            57..58: expression of type `F` is not callable
            84..86: a fn bound writes its parameters and return type: `Fn(A) -> R`
            105..106: expression of type `F` is not callable
            132..152: only `Fn` takes a parameter list in a bound
            171..172: expression of type `F` is not callable
        "#]],
    );
}

#[test]
fn fn_bound_refusals() {
    // TODO(#144): `b`'s hole is refused.
    // TODO(#223): `c`'s borrow is refused.
    check_diagnostics(
        r#"
static a = fn::<F: Fn(usize)>(f: F) -> () { f(1) };
static b = fn::<F: Fn(_) -> usize>(f: F) -> usize { f(1) };
static c = fn::<@r, F: Fn(usize.&::<@r>) -> usize>(x: usize.&::<@r>, f: F) -> usize { f(x) };
static d = fn::<F: Fn(usize) -> usize + Fn(u8) -> u8>(f: F) -> usize { f(1) };
"#,
        expect![[r#"
            20..29: a fn bound writes its return type: `-> ()` for none
            72..86: a fn bound writes every type: a hole in a bound is not supported yet
            136..162: a fn bound that mentions a borrow is not supported yet
            247..259: a parameter takes at most one fn bound: a value is called one way
        "#]],
    );
}

#[test]
fn unsafe_fn_bound_makes_calls_through_the_param_unsafe() {
    check_diagnostics(
        r#"
static bare = fn::<F: unsafe Fn(usize) -> usize>(f: F) -> usize { f(1) };
static wrapped = fn::<F: unsafe Fn(usize) -> usize>(f: F) -> usize { unsafe { f(2) } };
"#,
        expect![[r#"
            67..71: calling a value of `unsafe fn` type requires an `unsafe { ... }` block
        "#]],
    );
}

#[test]
fn fn_bound_holds_a_join_argument_to_the_bound() {
    // The bound decides a join passed for its parameter, like an
    // annotation would: the branch that disagrees is blamed, not the vote's
    // loser and not the whole `if`.
    check_diagnostics(
        r#"
static call = fn::<F: Fn(usize) -> usize>(f: F) -> usize { f(1) };
static narrow = fn (n: u8) -> u8 { n };
static double = fn (n: usize) -> usize { n * 2 };
static named = fn (c: bool) -> usize { let h = if c { narrow } else { double }; call(h) };
static inline = fn (c: bool) -> usize { call(if c { double } else { narrow }) };
"#,
        expect![[r#"
            212..218: type mismatch: expected `fn(usize) -> usize`, found `fn(u8) -> u8` (required by the bound `F: Fn(usize) -> usize` on `call` at 238..242)
            317..323: type mismatch: expected `fn(usize) -> usize`, found `fn(u8) -> u8` (required by the bound `F: Fn(usize) -> usize` on `call` at 289..293)
        "#]],
    );
}

#[test]
fn fn_bound_missing_return_offers_a_fix() {
    let text = "static a = fn::<F: Fn(usize)>(f: F) -> () { f(1) };";
    let db = RootDatabase::default();
    let file = SourceFile::new(&db, "test.must".to_owned(), text.to_owned());
    let diagnostics = crate::file_diagnostics(&db, file);
    assert_eq!(diagnostics.len(), 1, "diagnostics: {diagnostics:?}");
    let fix = diagnostics[0].fix.as_ref().expect("diagnostic has a fix");
    assert_eq!(fix.label, "Write `-> ()`");
    assert_eq!(fix.edits.len(), 1);
    assert_eq!(fix.edits[0].insert, " -> ()");
    assert!(fix.edits[0].range.is_empty());
    // Right after `Fn(usize)`, so the bound reads `Fn(usize) -> ()`.
    assert_eq!(u32::from(fix.edits[0].range.start()), 28);
    let mut fixed = text.to_owned();
    fixed.insert_str(28, " -> ()");
    let file = SourceFile::new(&db, "test.must".to_owned(), fixed);
    assert_eq!(crate::file_diagnostics(&db, file), Vec::new());
}

#[test]
fn fn_bound_hint_spells_the_bound_as_declared() {
    // The callee's own params, not the call's types; also from a turbofish
    // and through a `let`-bound callee.
    check_diagnostics(
        r#"
static map = fn::<T, U, F: Fn(T) -> U>(x: T, f: F) -> U { f(x) };
static run = fn::<F: unsafe Fn() -> ()>(f: F) -> () { () };
static double = fn (n: usize) -> usize { n * 2 };
static a = fn () -> usize { map::<u8, usize, _>(1, double) };
static b = fn () -> usize { let m = map; m(true, double) };
static c = fn () -> () { run(double) };
static d = fn (c: bool) -> () { let h = if c { double } else { double }; run(h) };
"#,
        expect![[r#"
            228..234: type mismatch: expected `fn(u8) -> usize`, found `fn(usize) -> usize` (required by the bound `F: Fn(T) -> U` on `map` at 205..224)
            288..294: type mismatch: expected `fn(bool) -> usize`, found `fn(usize) -> usize` (required by the bound `F: Fn(T) -> U` on `map` at 275..278)
            328..334: type mismatch: expected `unsafe fn()`, found `fn(usize) -> usize` (required by the bound `F: unsafe Fn() -> ()` on `run` at 324..327)
            386..392: type mismatch: expected `unsafe fn()`, found `fn(usize) -> usize` (required by the bound `F: unsafe Fn() -> ()` on `run` at 412..415)
            402..408: type mismatch: expected `unsafe fn()`, found `fn(usize) -> usize` (required by the bound `F: unsafe Fn() -> ()` on `run` at 412..415)
        "#]],
    );
}
