//! `shared mut` fields (#186): writable through a raw pointer in `unsafe`
//! code while the value holding them is shared, and nowhere else.

use super::*;

#[test]
fn a_static_s_shared_mut_field_takes_writes_and_every_read_sees_them() {
    // By name, by field and through a borrow: a static holding a
    // `shared mut` field is read from its one place, not from the value
    // its initializer computed.
    check_run(
        r#"
type Counter = struct { shared mut hits: usize, step: usize };
static C = Counter(struct { hits = 0, step = 3 });
static bump = fn() -> () {
    let p = C.hits.&raw;
    unsafe { p.* = p.* + C.step; }
};
static main = fn() -> usize {
    bump();
    bump();
    let whole = C;
    let r = C.&;
    whole.hits * 100 + C.hits * 10 + r.*.hits
};
"#,
        "main()",
        expect![[r#"
            => 666
        "#]],
    );
}

#[test]
fn a_static_s_other_fields_stay_read_only() {
    check_run(
        r#"
type Counter = struct { shared mut hits: usize, step: usize };
static C = Counter(struct { hits = 0, step = 3 });
static main = fn() -> () {
    let p = C.&raw;
    unsafe { p.*.step = 4; }
};
"#,
        "main()",
        expect![[r#"
            error[UndefinedBehavior]: write through a pointer into read-only memory (a `static`)
        "#]],
    );
}

#[test]
fn a_whole_value_write_into_a_static_is_still_undefined() {
    // The write covers `step` too, so the `shared mut` field does not make
    // it legal.
    check_run(
        r#"
type Counter = struct { shared mut hits: usize, step: usize };
static C = Counter(struct { hits = 0, step = 3 });
static main = fn() -> () {
    let p = C.&raw;
    unsafe { p.* = Counter(struct { hits = 1, step = 3 }); }
};
"#,
        "main()",
        expect![[r#"
            error[UndefinedBehavior]: write through a pointer into read-only memory (a `static`)
        "#]],
    );
}

#[test]
fn a_shared_borrow_of_the_holder_survives_a_write_into_the_field() {
    // Both routes: a pointer minted off the local, and one minted through
    // the borrow itself. The borrow reads the new value afterwards.
    check_run(
        r#"
type Counter = struct { shared mut hits: usize, step: usize };
static main = fn() -> usize {
    let mut x = Counter(struct { hits = 0, step = 3 });
    let r = x.&;
    let p = x.hits.&raw;
    unsafe { p.* = 1; }
    let q = r.*.hits.&raw;
    unsafe { q.* = q.* + 10; }
    r.*.hits * 10 + r.*.step
};
"#,
        "main()",
        expect![[r#"
            => 113
        "#]],
    );
}

#[test]
fn a_shared_borrow_of_the_field_itself_freezes_it() {
    // `x.hits.&` promises its referent does not change while it lives, like
    // any `.&`: the write invalidates it.
    check_run(
        r#"
type Counter = struct { shared mut hits: usize, step: usize };
static main = fn() -> usize {
    let mut x = Counter(struct { hits = 0, step = 3 });
    let r = x.hits.&;
    let p = x.hits.&raw;
    unsafe { p.* = 1; }
    r.*
};
"#,
        "main()",
        expect![[r#"
            error[UndefinedBehavior]: read through a borrow that is no longer valid: the value was borrowed again, written through another borrow, or moved away, while this borrow was still live
              note: this borrow was created here
              note: invalidated here — the value was borrowed again, written through another borrow, or moved away
        "#]],
    );
}

#[test]
fn an_exclusive_borrow_of_the_holder_is_still_exclusive() {
    // `shared mut` lifts a `.&`'s freeze, nothing else: a write that does
    // not go through `m` still invalidates it.
    check_run(
        r#"
type Counter = struct { shared mut hits: usize, step: usize };
static main = fn() -> usize {
    let mut x = Counter(struct { hits = 0, step = 3 });
    let p = x.hits.&raw;
    let m = x.&mut;
    unsafe { p.* = 1; }
    m.*.step
};
"#,
        "main()",
        expect![[r#"
            error[UndefinedBehavior]: read through a borrow that is no longer valid: the value was borrowed again, written through another borrow, or moved away, while this borrow was still live
              note: this borrow was created here
              note: invalidated here — the value was borrowed again, written through another borrow, or moved away
        "#]],
    );
}

#[test]
fn a_shared_mut_write_invalidates_a_suspended_mut_borrow() {
    // A foreign read freezes `m`, but `m` is a `.&mut`, not a `.&`: the
    // write through `p` invalidates it.
    check_run(
        r#"
type Counter = struct { shared mut hits: usize, step: usize };
static main = fn() -> usize {
    let mut x = Counter(struct { hits = 0, step = 1 });
    let p = x.hits.&raw;
    let m = x.&mut;
    let seen = unsafe { p.* };
    unsafe { p.* = 5; }
    m.*.hits = 7;
    m.*.hits + seen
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
fn a_non_mut_binding_s_shared_mut_field_takes_writes() {
    // Like a `Cell` in a non-`mut` Rust binding: only the field is
    // writable, and the binding reads the new value.
    check_run(
        r#"
type Counter = struct { shared mut hits: usize, step: usize };
static main = fn() -> usize {
    let x = Counter(struct { hits = 1, step = 3 });
    let p = x.hits.&raw;
    unsafe { p.* = 5; }
    x.hits
};
"#,
        "main()",
        expect![[r#"
            => 5
        "#]],
    );
}

#[test]
fn a_shared_borrow_survives_a_write_into_a_field_nested_below_it() {
    // The field is an array element's field: the step that enters the
    // field is what counts, wherever it sits on the path. (`a[i].&raw`
    // borrows nothing; a write through `p.*[i]` would `.&mut` the array.)
    check_run(
        r#"
type Cell = struct { shared mut value: usize };
type Table = struct { cells: [Cell; 2], name: usize };
static main = fn() -> usize {
    let mut t = Table(struct { cells = [Cell(struct { value = 1 }); 2], name = 7 });
    let r = t.&;
    let p = t.cells[1].value.&raw;
    unsafe { p.* = 20; }
    r.*.cells[0].value + r.*.cells[1].value + r.*.name * 100
};
"#,
        "main()",
        expect![[r#"
            => 721
        "#]],
    );
}

#[test]
fn a_shared_borrow_of_a_shared_mut_field_spares_its_own_shared_mut_field() {
    // `r` is a `.&` of an `Inner`, which freezes everything in it but
    // `hits`, whatever holds the `Inner`.
    check_run(
        r#"
type Inner = struct { shared mut hits: usize, step: usize };
type Outer = struct { shared mut inner: Inner, tag: usize };
static main = fn() -> usize {
    let mut o = Outer(struct { inner = Inner(struct { hits = 0, step = 3 }), tag = 1 });
    let r = o.inner.&;
    let p = o.inner.hits.&raw;
    unsafe { p.* = 5; }
    let q = unsafe { r.*.hits.&raw };
    unsafe { q.* = q.* + 1; }
    r.*.hits
};
"#,
        "main()",
        expect![[r#"
            => 6
        "#]],
    );
}

#[test]
fn a_write_into_a_plain_field_still_invalidates_a_shared_borrow_of_the_holder() {
    check_run(
        r#"
type Counter = struct { shared mut hits: usize, step: usize };
static main = fn() -> usize {
    let mut x = Counter(struct { hits = 0, step = 3 });
    let r = x.&;
    let p = x.step.&raw;
    unsafe { p.* = 1; }
    r.*.step
};
"#,
        "main()",
        expect![[r#"
            error[UndefinedBehavior]: read through a borrow that is no longer valid: the value was borrowed again, written through another borrow, or moved away, while this borrow was still live
              note: this borrow was created here
              note: invalidated here — the value was borrowed again, written through another borrow, or moved away
        "#]],
    );
}

#[test]
fn a_const_context_sees_a_static_s_initial_value() {
    // `D` is first mentioned after the write, and still holds what `C`'s
    // initializer computed.
    check_run(
        r#"
type Counter = struct { shared mut hits: usize };
static C = Counter(struct { hits = 1 });
static D = C.hits * 10;
static main = fn() -> usize {
    let p = C.hits.&raw;
    unsafe { p.* = 5; }
    let ptr = C.&raw;
    let through = unsafe { ptr.*.hits };
    D + C.hits * 100 + through * 1000
};
"#,
        "main()",
        expect![[r#"
            => 5510
        "#]],
    );
}

#[test]
fn a_const_context_cannot_write_a_static_s_shared_mut_field() {
    check_run(
        r#"
type Counter = struct { shared mut hits: usize };
static C = Counter(struct { hits = 1 });
static next = const fn() -> usize {
    let p = C.hits.&raw;
    unsafe { p.* = p.* + 1; p.* }
};
static A = next();
static main = fn() -> usize { A };
"#,
        "main()",
        expect![[r#"
            error[NotConst]: a `static`'s `shared mut` field cannot be written during compile-time evaluation
        "#]],
    );
}

#[test]
fn a_static_holds_a_shared_mut_field_through_a_payload_a_nested_type_and_a_generic() {
    check_run(
        r#"
type Cell = struct::<T> { shared mut value: T };
type Pair = struct { left: Cell::<usize>, right: usize };
type Slot = enum { Empty, Full(Pair) };
static P = Pair(struct { left = Cell::<usize>(struct { value = 1 }), right = 2 });
static S = Slot::Full(Pair(struct { left = Cell::<usize>(struct { value = 3 }), right = 4 }));
static main = fn() -> usize {
    let p = P.left.value.&raw;
    unsafe { p.* = 10; }
    let q: usize.&raw = match S.& {
        Slot::Full(pair) => pair.*.left.value.&raw,
        Slot::Empty => dangling::<usize>(),
    };
    unsafe { q.* = 7; }
    match S {
        Slot::Full(pair) => pair.right + pair.left.value * 100 + P.left.value * 1000,
        Slot::Empty => 0,
    }
};
"#,
        "main()",
        expect![[r#"
            => 10704
        "#]],
    );
}
