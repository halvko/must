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
fn the_interpreter_does_not_follow_an_address_expose_never_returned() {
    // TODO(#317): with a byte layout, this address is in no
    // exposed allocation, which is UB.
    check_run(
        r#"
static main = fn() -> usize {
    let p: usize.&raw = unsafe { from_addr(4096) };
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
fn the_interpreter_does_not_follow_address_arithmetic() {
    // TODO(#317): follow address arithmetic with a byte layout.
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
    let q = a.&raw.cast::<usize>();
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
fn a_pointer_stepped_out_of_its_borrow_is_ub_directly_and_through_from_addr() {
    // `m` covers `a[1]` only (#318), so the pointer stepped out of it
    // reaches nothing, used directly or after a round trip.
    let program = |write: &str| {
        format!(
            r#"
static main = fn() -> usize {{
    let mut a: [usize; 2] = [1, 2];
    let m = a[1].&mut;
    let q = unsafe {{ offset(m.*.&raw, -1) }};
    unsafe {{ {write} }}
    m.*
}};
"#
        )
    };
    check_run(
        &program("q.* = 5;"),
        "main()",
        expect![[r#"
            error[UndefinedBehavior]: write outside the place this borrow covers: a pointer derived from a borrow reaches only the place that borrow was made of
              note: this borrow was created here
        "#]],
    );
    check_run(
        &program("from_addr::<usize>(q.expose()).* = 5;"),
        "main()",
        expect![[r#"
            error[UndefinedBehavior]: write through a pointer `from_addr` returned, but no pointer exposed in this allocation reaches this place
        "#]],
    );
}

#[test]
fn from_addr_cannot_write_a_field_only_a_sibling_borrow_may_write() {
    // `a.y` is exposed through `.&mut`, `a.x` only through `.&`. The
    // `.&mut` of `a.y` permits no write to `a.x` (#318), so the write
    // goes through the shared borrow and is UB.
    check_run(
        r#"
type P = struct { x: usize, y: usize };
static main = fn() -> usize {
    let mut a = P(struct { x = 1, y = 2 });
    let r = a.x.&;
    let ax = r.*.&raw.expose();
    let m = a.y.&mut;
    let _ = m.*.&raw.expose();
    unsafe { from_addr::<usize>(ax).* = 5; }
    a.x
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
fn from_addr_reads_a_record_through_the_only_borrow_covering_it() {
    // `mx` and `my` cover one field each (#318), so the read of the whole
    // record goes through the root, which `whole` came from.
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
fn from_addr_to_a_place_no_exposed_borrow_covers_is_ub() {
    // The only pointer exposed is a borrow of `a.y` carrying `a.x`'s
    // address: `a.x` is in the allocation, but no exposed pointer reaches it.
    check_run(
        r#"
type P = struct { x: usize, y: usize };
static main = fn() -> usize {
    let mut a = P(struct { x = 1, y = 2 });
    let px = a.x.&raw;
    let m = a.y.&mut;
    let ax = unsafe { m.*.&raw.with_addr(px) }.expose();
    unsafe { from_addr::<usize>(ax).* }
};
"#,
        "main()",
        expect![[r#"
            error[UndefinedBehavior]: read through a pointer `from_addr` returned, but no pointer exposed in this allocation reaches this place
        "#]],
    );
}

#[test]
fn a_from_addr_write_through_the_root_invalidates_a_wider_borrow() {
    // `a.x` is covered only by the root among the exposed borrows, so the
    // write goes through it and disables all of `m`.
    // TODO(#332): per-location state inside a node; this
    // should give 8.
    check_run(
        r#"
type P = struct { x: usize, y: usize };
static main = fn() -> usize {
    let mut a = P(struct { x = 1, y = 2 });
    let ax = a.x.&raw.expose();
    let m = a.&mut;
    let my = m.*.y.&mut;
    let _ = my.*.&raw.expose();
    unsafe { from_addr::<usize>(ax).* = 5; }
    m.*.y = 3;
    a.x + a.y
};
"#,
        "main()",
        expect![[r#"
            error[UndefinedBehavior]: write through a borrow that is no longer valid: the value was borrowed again, written through another borrow, or moved away, while this borrow was still live
              note: this borrow was created here
              note: invalidated here — the value was borrowed again, written through another borrow, or moved away
        "#]],
    );
}

#[test]
fn with_addr_reaches_only_what_the_receiver_reaches() {
    // `q` was taken through a borrow of `a[1]`, so `q.with_addr(p)` reaches
    // `a[1]` and not `a[0]`.
    let program = |target: &str| {
        format!(
            r#"
static main = fn() -> usize {{
    let a: [usize; 2] = [1, 2];
    let p = {target}.&raw;
    let r = a[1].&;
    let q = r.*.&raw;
    let s = unsafe {{ q.with_addr(p) }};
    unsafe {{ s.* }}
}};
"#
        )
    };
    check_run(
        &program("a[1]"),
        "main()",
        expect![[r#"
            => 2
        "#]],
    );
    check_run(
        &program("a[0]"),
        "main()",
        expect![[r#"
            error[UndefinedBehavior]: read outside the place this borrow covers: a pointer derived from a borrow reaches only the place that borrow was made of
              note: this borrow was created here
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
    let p = unsafe { add(a.&raw.cast::<usize>(), 1) };
    let r = a.&;
    let q = r.*.&raw.cast::<usize>();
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

#[test]
fn exposed_addresses_are_distinct_aligned_usizes() {
    // Every address `expose` answers is a non-null, 8-aligned 32-bit
    // `usize`, one per place, until they run out.
    use crate::machine::{EXPOSED_ALIGN_BITS, exposed_address};
    let slots = 1usize << (hir::POINTER_BITS - EXPOSED_ALIGN_BITS);
    let mut seen = std::collections::HashSet::new();
    for index in (0..100_000).chain(slots - 100_000..slots - 1) {
        let address = exposed_address(index).expect("a slot is left");
        assert_ne!(address, 0, "the null slot is never handed out");
        assert_eq!(address % (1 << EXPOSED_ALIGN_BITS), 0);
        assert!(seen.insert(address), "index {index} reuses {address:#x}");
    }
    assert_eq!(exposed_address(slots - 1), None);
}
