//! Pointer exposure (#294): `expose`, `from_addr` and `with_addr`.

use super::*;

#[test]
fn from_addr_of_an_exposed_address_is_the_exposed_pointer() {
    check_run(
        r#"
static main = fn() -> usize {
    let mut x: usize = 1;
    let a = x.&raw.expose();
    let p: usize.&raw = unsafe { from_addr(a) };
    unsafe { p.* = 42; }
    x
};
"#,
        "main()",
        expect![[r#"
            => 42
        "#]],
    );
}

#[test]
fn one_pointer_has_one_address_and_two_pointers_have_two() {
    check_run(
        r#"
static main = fn() -> bool {
    let mut a: [usize; 2] = [1, 2];
    let first = a[0].&raw.expose();
    let second = a[1].&raw.expose();
    if first == a[0].&raw.expose() { first != second } else { false }
};
"#,
        "main()",
        expect![[r#"
            => true
        "#]],
    );
}

#[test]
fn from_addr_of_an_address_in_no_exposed_allocation_is_ub() {
    check_run(
        r#"
static main = fn() -> usize {
    let p: usize.&raw = unsafe { from_addr(4096) };
    0
};
"#,
        "main()",
        expect![[r#"
            error[UndefinedBehavior]: `from_addr` of address 0x1000, which is in no exposed allocation
        "#]],
    );
}

#[test]
fn the_interpreter_does_not_follow_address_arithmetic() {
    // TODO: halvko/must#317: follow address arithmetic with a byte layout.
    check_run(
        r#"
static main = fn() -> usize {
    let mut a: [usize; 2] = [1, 2];
    let p: usize.&raw = unsafe { from_addr(a[0].&raw.expose() + 8) };
    0
};
"#,
        "main()",
        expect![[r#"
            error[Runtime]: the interpreter cannot follow this address: `expose` never returned it, and the interpreter's addresses do not support arithmetic
        "#]],
    );
}

#[test]
fn from_addr_of_a_freed_allocation_is_a_use_after_free() {
    check_run(
        r#"
static main = fn() -> usize {
    let p = match alloc_array::<usize>(1) { ::Ok(p) => p, ::Err => panic("oom") };
    let a = p.expose();
    unsafe { dealloc_array(p, 1); }
    let q: usize.&raw = unsafe { from_addr(a) };
    unsafe { q.* }
};
"#,
        "main()",
        expect![[r#"
            error[UndefinedBehavior]: use after free — this allocation was already freed
              note: allocated here
        "#]],
    );
}

#[test]
fn from_addr_never_has_more_permission_than_the_exposed_pointer() {
    // The pointer was taken through a shared borrow, so it may only read;
    // the pointer `from_addr` hands back may only read too.
    check_run(
        r#"
static main = fn() -> usize {
    let mut x: usize = 1;
    let r = x.&;
    let a = r.*.&raw.expose();
    let p: usize.&raw = unsafe { from_addr(a) };
    unsafe { p.* = 2; }
    r.*
};
"#,
        "main()",
        expect![[r#"
            error[UndefinedBehavior]: write through a shared borrow — only `.&mut` may write through a borrow
              note: this borrow was created here
        "#]],
    );
}

#[test]
fn with_addr_keeps_a_pointer_inside_the_receivers_allocation() {
    check_run(
        r#"
static main = fn() -> usize {
    let mut a: [usize; 3] = [1, 2, 3];
    let q = a[0].&raw;
    let p = unsafe { q.with_addr(add(q, 2)) };
    unsafe { p.* }
};
"#,
        "main()",
        expect![[r#"
            => 3
        "#]],
    );
}

#[test]
fn with_addr_of_a_pointer_into_another_allocation_is_ub() {
    check_run(
        r#"
static main = fn() -> usize {
    let mut x: usize = 1;
    let mut y: usize = 2;
    let p = unsafe { x.&raw.with_addr(y.&raw) };
    0
};
"#,
        "main()",
        expect![[r#"
            error[UndefinedBehavior]: `with_addr` of a pointer outside the receiver's allocation
        "#]],
    );
}

#[test]
fn an_address_is_not_known_during_compile_time_evaluation() {
    check_const(
        r#"
static a = {
    let mut x: usize = 1;
    x.&raw.expose()
};
"#,
        expect![[r#"
            a = error[Trap]: cannot call `expose` during compile-time evaluation: addresses exist only when the program runs
        "#]],
    );
}

#[test]
fn a_later_read_only_exposure_does_not_take_write_permission_away() {
    check_run(
        r#"
static main = fn() -> usize {
    let mut x: usize = 1;
    let a = x.&raw.expose();
    let r = x.&;
    let b = r.*.&raw.expose();
    let p: usize.&raw = unsafe { from_addr(a) };
    unsafe { p.* = 2; }
    if a == b { x } else { 0 }
};
"#,
        "main()",
        expect![[r#"
            => 2
        "#]],
    );
}

#[test]
fn from_addr_goes_through_the_deepest_exposed_borrow_that_permits_the_access() {
    // Through `x`'s root the write would invalidate `m`; through `m`, the
    // borrow exposed below it, it does not, so the program is defined.
    check_run(
        r#"
static main = fn() -> usize {
    let mut x: usize = 1;
    let _ = x.&raw.expose();
    let m = x.&mut;
    let a = m.*.&raw.expose();
    let p: usize.&raw = unsafe { from_addr(a) };
    unsafe { p.* = 2; }
    m.* = m.* + 1;
    x
};
"#,
        "main()",
        expect![[r#"
            => 3
        "#]],
    );
}

#[test]
fn from_addr_may_go_through_any_provenance_exposed_in_the_allocation() {
    // Element 0's address was only exposed through a `.&`, but the whole
    // array was exposed writable, and exposure is per allocation.
    check_run(
        r#"
static main = fn() -> usize {
    let mut a: [usize; 2] = [1, 2];
    let _ = a.&raw.expose();
    let r = a.&;
    let first = r.*[0].&raw.expose();
    let p: usize.&raw = unsafe { from_addr(first) };
    unsafe { p.* = 5; }
    a[0]
};
"#,
        "main()",
        expect![[r#"
            => 5
        "#]],
    );
}

#[test]
fn from_addr_goes_through_the_exposed_borrow_that_covers_the_place() {
    // Both borrows are exposed in the allocation; the write goes through
    // `mx`, which covers `x`, so `my` stays valid.
    check_run(
        r#"
static main = fn() -> usize {
    let mut a: struct { x: usize, y: usize } = struct { x = 1, y = 2 };
    let mx = a.x.&mut;
    let my = a.y.&mut;
    let x = mx.*.&raw.expose();
    let _ = my.*.&raw.expose();
    let p: usize.&raw = unsafe { from_addr(x) };
    unsafe { p.* = 5; }
    my.* = my.* + mx.*;
    a.y
};
"#,
        "main()",
        expect![[r#"
            => 7
        "#]],
    );
}

#[test]
fn from_addr_may_go_through_a_borrow_exposed_at_an_enclosing_place() {
    // `m` was exposed for the whole array; it covers `a[0]`, so the write
    // goes through it and `m` stays valid.
    check_run(
        r#"
static main = fn() -> usize {
    let mut a: [usize; 2] = [1, 2];
    let a0 = a[0].&raw.expose();
    let m = a.&mut;
    let _ = m.*.&raw.expose();
    let p: usize.&raw = unsafe { from_addr(a0) };
    unsafe { p.* = 5; }
    m.*[1] = 3;
    a[0] + a[1]
};
"#,
        "main()",
        expect![[r#"
            => 8
        "#]],
    );
}

#[test]
fn from_addr_goes_through_the_borrow_whose_access_invalidates_no_other() {
    // `r2` is deeper, but a write through it would invalidate `u`. A write
    // through `u` into the `shared mut` field leaves `r2` valid (M18).
    check_run(
        r#"
type Counter = struct { shared mut hits: usize, step: usize };
static main = fn() -> usize {
    let mut c = Counter(struct { hits = 0, step = 3 });
    let r = c.&;
    let r2 = r.*.&;
    let a = r2.*.hits.&raw.expose();
    let u = c.hits.&mut;
    let _ = u.*.&raw.expose();
    unsafe { from_addr::<usize>(a).* = 2; }
    u.* = u.* + 1;
    c.hits
};
"#,
        "main()",
        expect![[r#"
            => 3
        "#]],
    );
}

#[test]
fn from_addr_can_do_what_the_exposed_pointer_can() {
    // `m` covers `a[1]`, and the pointer stepped out of it reaches `a[0]`
    // the same way used directly and after a round trip.
    // TODO: halvko/must#318: a borrow's provenance reaching only its own place.
    for write in ["q.* = 5;", "from_addr::<usize>(q.expose()).* = 5;"] {
        let program = format!(
            r#"
static main = fn() -> usize {{
    let mut a: [usize; 2] = [1, 2];
    let m = a[1].&mut;
    let q = unsafe {{ offset(m.*.&raw, -1) }};
    unsafe {{ {write} }}
    m.*
}};
"#
        );
        check_run(
            &program,
            "main()",
            expect![[r#"
                => 2
            "#]],
        );
    }
}

#[test]
fn a_read_through_from_addr_goes_through_the_borrow_it_does_not_suspend() {
    // `r` and `m` both cover `hits` and both permit a read; a read
    // through `r` would suspend `m`, a read through `m` changes nothing.
    check_run(
        r#"
type Counter = struct { shared mut hits: usize, step: usize };
static main = fn() -> usize {
    let mut x = Counter(struct { hits = 1, step = 3 });
    let r = x.&;
    let _ = r.*.hits.&raw.expose();
    let m = x.hits.&mut;
    let a = m.*.&raw.expose();
    let p: usize.&raw = unsafe { from_addr(a) };
    let v = unsafe { p.* };
    m.* = 3;
    v + x.hits
};
"#,
        "main()",
        expect![[r#"
            => 4
        "#]],
    );
}

#[test]
fn from_addr_goes_through_the_borrow_that_changes_the_fewest_others() {
    // `r3` and `s` both permit the read and leave each other alone, and
    // `r3` is deeper, but a read through it would suspend `m`, the
    // unexposed parent of `s`.
    check_run(
        r#"
type Counter = struct { shared mut hits: usize, step: usize };
static main = fn() -> usize {
    let mut x = Counter(struct { hits = 1, step = 3 });
    let r = x.&;
    let r2 = r.*.&;
    let r3 = r2.*.&;
    let _ = r3.*.hits.&raw.expose();
    let m = x.hits.&mut;
    let s = m.*.&;
    let a = s.*.&raw.expose();
    let v = unsafe { from_addr::<usize>(a).* };
    m.* = 3;
    v + x.hits
};
"#,
        "main()",
        expect![[r#"
            => 4
        "#]],
    );
}

#[test]
fn from_addr_guesses_the_covering_borrow_when_no_choice_is_best() {
    // The root, `mx` and `my` all permit the read, and each would freeze a
    // borrow another leaves alone. `whole` comes from the root, the only
    // borrow covering the record, so the interpreter guesses the root.
    check_run(
        r#"
type P = struct { x: usize, y: usize };
static main = fn() -> usize {
    let mut a = P(struct { x = 1, y = 2 });
    let whole = a.&raw.expose();
    let mx = a.x.&mut;
    let my = a.y.&mut;
    let _ = mx.*.&raw.expose();
    let _ = my.*.&raw.expose();
    let p: P.&raw = unsafe { from_addr(whole) };
    let v = unsafe { p.* };
    v.x + v.y
};
"#,
        "main()",
        expect![[r#"
            => 3
        "#]],
    );
}

#[test]
fn from_addr_asks_every_exposed_borrow_before_those_that_cover_the_place() {
    // `ax` comes from the root, the only borrow covering `a.x`, but a
    // write through it would invalidate `m`, which is used later. `my` also
    // permits the write and invalidates nothing `m` needs.
    check_run(
        r#"
type P = struct { x: usize, y: usize };
static main = fn() -> usize {
    let mut a = P(struct { x = 1, y = 2 });
    let ax = a.x.&raw.expose();
    let m = a.&mut;
    let my = m.*.y.&mut;
    let _ = my.*.&raw.expose();
    let p: usize.&raw = unsafe { from_addr(ax) };
    unsafe { p.* = 5; }
    m.*.y = 3;
    a.x + a.y
};
"#,
        "main()",
        expect![[r#"
            => 8
        "#]],
    );
}

#[test]
fn from_addr_goes_through_a_borrow_of_another_element_when_it_changes_nothing() {
    // `a[0]` is covered only by the root, but a write through it would
    // invalidate `m`, which is used later. `m1` permits the write and
    // changes nothing, as `q` used directly does.
    // TODO: halvko/must#318: a borrow's provenance reaching only its own
    // place.
    check_run(
        r#"
static main = fn() -> usize {
    let mut a: [usize; 2] = [1, 2];
    let _ = a.&raw.expose();
    let m = a.&mut;
    let m1 = m.*[1].&mut;
    let q = unsafe { offset(m1.*.&raw, -1) };
    unsafe { q.* = 5; }
    unsafe { from_addr::<usize>(q.expose()).* = 5; }
    m.*[1]
};
"#,
        "main()",
        expect![[r#"
            => 2
        "#]],
    );
}

#[test]
fn a_wrong_guess_stops_the_run_instead_of_reporting_ub() {
    // Going through `mx` would have kept it writable; the interpreter
    // guessed the root, which froze it.
    // TODO: halvko/must#320: the interpreter guesses the borrow; this
    // should give 7 + 2.
    check_run(
        r#"
type P = struct { x: usize, y: usize };
static main = fn() -> usize {
    let mut a = P(struct { x = 1, y = 2 });
    let whole = a.&raw.expose();
    let mx = a.x.&mut;
    let my = a.y.&mut;
    let _ = mx.*.&raw.expose();
    let _ = my.*.&raw.expose();
    let p: P.&raw = unsafe { from_addr(whole) };
    let v = unsafe { p.* };
    mx.* = 7;
    mx.* + v.y
};
"#,
        "main()",
        expect![[r#"
            error[Runtime]: the interpreter cannot tell whether this access is defined: an earlier access through a pointer `from_addr` returned into this allocation could go through several exposed borrows, and the interpreter had to guess which
              note: this borrow was created here
              note: suspended here — the place was read while this exclusive borrow was live
        "#]],
    );
}

#[test]
fn an_access_after_a_guess_in_the_allocation_stops_the_run() {
    // The read guesses `my`, which suspends `mx`; the write through `ax`
    // can then only go through `my`, and disables `n`. Going through `mx`
    // both times keeps `n` valid.
    // TODO: halvko/must#320: the interpreter guesses the borrow; this
    // should give 7 + 2.
    check_run(
        r#"
type P = struct { x: usize, y: usize };
static main = fn() -> usize {
    let mut a = P(struct { x = 1, y = 2 });
    let t = a.&mut;
    let whole = t.*.&raw.expose();
    let u = a.&mut;
    let n = u.*.x.&mut;
    let mx = n.*.&mut;
    let k = u.*.y.&mut;
    let k2 = k.*.&mut;
    let my = k2.*.&mut;
    let ax = mx.*.&raw.expose();
    let _ = my.*.&raw.expose();
    let v = unsafe { from_addr::<P>(whole).* };
    unsafe { from_addr::<usize>(ax).* = 5; }
    n.* = 7;
    a.x + v.y
};
"#,
        "main()",
        expect![[r#"
            error[Runtime]: the interpreter cannot tell whether this access is defined: an earlier access through a pointer `from_addr` returned into this allocation could go through several exposed borrows, and the interpreter had to guess which
              note: this borrow was created here
              note: invalidated here — the value was borrowed again, written through another borrow, or moved away
        "#]],
    );
}

#[test]
fn with_addr_carries_the_receivers_permission() {
    // `q` was taken through a shared borrow, so the pointer `with_addr`
    // makes may only read, whatever `p` could do.
    check_run(
        r#"
static main = fn() -> usize {
    let mut a: [usize; 2] = [1, 2];
    let p = unsafe { add(a[0].&raw, 1) };
    let r = a.&;
    let q = r.*[0].&raw;
    let s = unsafe { q.with_addr(p) };
    unsafe { s.* = 3; }
    r.*[1]
};
"#,
        "main()",
        expect![[r#"
            error[UndefinedBehavior]: write through a shared borrow — only `.&mut` may write through a borrow
              note: this borrow was created here
        "#]],
    );
}

#[test]
fn from_addr_is_refused_during_compile_time_evaluation() {
    check_const(
        r#"
static p = {
    let q: usize.&raw = unsafe { from_addr(8) };
    0
};
"#,
        expect![[r#"
            p = error[Trap]: cannot call `from_addr` during compile-time evaluation: addresses exist only when the program runs
        "#]],
    );
}
