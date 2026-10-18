//! Raw pointers, arrays and the heap builtins.

use super::*;

#[test]
fn addr_of_deref_and_deref_store_lower_to_place_ops() {
    check_mir(
        r#"
static s: usize = 7;
static main = fn() -> usize {
    let mut x = 1;
    let p = x.&raw;
    let q = s.&raw;
    unsafe {
        p.* = 2;
        p.* + q.*
    }
};
"#,
        expect![[r#"
            item s:
            fn b0() -> usize {
              _0: usize  // return
              bb0:
                _0 = 7
                return
            }
            item main:
            fn b0() -> usize {
              _0: usize  // return
              _1: usize  // x
              _2: usize.&raw
              _3: usize.&raw  // p
              _4: usize.&raw
              _5: usize.&raw  // q
              _6: usize.&raw
              _7: usize.&raw
              _8: usize
              _9: usize.&raw
              _10: usize
              _11: usize
              bb0:
                _1 = 1
                _2 = _1.&raw
                _3 = _2
                _4 = static s.&raw
                _5 = _4
                _6 = _3
                _6.* = 2
                _7 = _3
                _8 = _7.*
                _9 = _5
                _10 = _9.*
                _11 = Add(_8, _10)
                _0 = _11
                return
            }
            fn b1() -> fn() -> usize {
              _0: fn() -> usize  // return
              bb0:
                _0 = fn b0
                return
            }
        "#]],
    );
}

#[test]
fn deref_outside_unsafe_lowers_to_a_trap_not_a_load() {
    check_mir(
        r#"
static main = fn() -> usize {
    let mut x: usize = 1;
    let p = x.&raw;
    p.*
};
"#,
        expect![[r#"
            item main:
            fn b0() -> usize {
              _0: usize  // return
              _1: usize  // x
              _2: usize.&raw
              _3: usize.&raw  // p
              _4: usize.&raw
              _5: usize
              bb0:
                _1 = 1
                _2 = _1.&raw
                _3 = _2
                _4 = _3
                _5 = trap "dereferencing a raw pointer requires an `unsafe { ... }` block" -> bb1
              bb1:
                _0 = _5
                return
            }
            fn b1() -> fn() -> usize {
              _0: fn() -> usize  // return
              bb0:
                _0 = fn b0
                return
            }
        "#]],
    );
}

#[test]
fn through_pointer_writes_lower_to_deref_projected_places() {
    check_mir(
        r#"
static main = fn() {
    let mut r: struct { x: usize, buf: [usize; 2] } = struct { x = 1, buf = [1, 2] };
    let p = r.&raw;
    let i = 1;
    unsafe {
        p.*.x = 2;
        p.*.buf[i] = 3;
    }
};
"#,
        expect![[r#"
            item main:
            fn b0() -> () {
              _0: ()  // return
              _1: [usize; 2]
              _2: struct { buf: [usize; 2], x: usize }
              _3: struct { buf: [usize; 2], x: usize }  // r
              _4: struct { buf: [usize; 2], x: usize }.&raw
              _5: struct { buf: [usize; 2], x: usize }.&raw  // p
              _6: usize  // i
              _7: struct { buf: [usize; 2], x: usize }.&raw
              _8: struct { buf: [usize; 2], x: usize }.&raw
              _9: usize
              _10: [usize; 2].&mut
              _11: fn([usize; 2].&mut, usize) -> usize.&mut
              _12: usize.&mut
              bb0:
                _1 = [1, 2]
                _2 = { buf: _1, x: 1 }
                _3 = _2
                _4 = _3.&raw
                _5 = _4
                _6 = 1
                _7 = _5
                _7.*.1 = 2
                _8 = _5
                _9 = _6
                _10 = _8.*.0.&mut
                _11 = instantiate index_mut(2)
                _12 = call _11(_10, _9) -> bb1
              bb1:
                _12.* = 3
                _0 = ()
                return
            }
            fn b1() -> fn() {
              _0: fn()  // return
              bb0:
                _0 = fn b0
                return
            }
        "#]],
    );
}

#[test]
fn place_shaped_reads_lower_to_one_projection() {
    // The read twin of `through_pointer_writes_lower_to_deref_projected_places`:
    // a chain that names a PLACE is read through one projection, however
    // long it is and whether or not a deref roots it — never as a copy of
    // its root followed by a field/index extraction. `eval`'s aliasing
    // tree checks each read against the path it sees here, so a wide read
    // would be a foreign access to every borrow underneath it (see
    // `lower_place_read`).
    check_mir(
        r#"
static main = fn() {
    let mut r: struct { x: usize, buf: [usize; 2] } = struct { x = 1, buf = [1, 2] };
    let p = r.&raw;
    let i = 1;
    let a = r.buf[i];
    unsafe {
        let b = p.*.x;
        let c = p.*.buf[i];
    }
};
"#,
        expect![[r#"
            item main:
            fn b0() -> () {
              _0: ()  // return
              _1: [usize; 2]
              _2: struct { buf: [usize; 2], x: usize }
              _3: struct { buf: [usize; 2], x: usize }  // r
              _4: struct { buf: [usize; 2], x: usize }.&raw
              _5: struct { buf: [usize; 2], x: usize }.&raw  // p
              _6: usize  // i
              _7: usize
              _8: [usize; 2].&
              _9: fn([usize; 2].&, usize) -> usize.&
              _10: usize.&
              _11: usize
              _12: usize  // a
              _13: struct { buf: [usize; 2], x: usize }.&raw
              _14: usize
              _15: usize  // b
              _16: struct { buf: [usize; 2], x: usize }.&raw
              _17: usize
              _18: [usize; 2].&
              _19: fn([usize; 2].&, usize) -> usize.&
              _20: usize.&
              _21: usize
              _22: usize  // c
              bb0:
                _1 = [1, 2]
                _2 = { buf: _1, x: 1 }
                _3 = _2
                _4 = _3.&raw
                _5 = _4
                _6 = 1
                _7 = _6
                _8 = _3.0.&
                _9 = instantiate index(2)
                _10 = call _9(_8, _7) -> bb1
              bb1:
                _11 = _10.*
                _12 = _11
                _13 = _5
                _14 = _13.*.1
                _15 = _14
                _16 = _5
                _17 = _6
                _18 = _16.*.0.&
                _19 = instantiate index(2)
                _20 = call _19(_18, _17) -> bb2
              bb2:
                _21 = _20.*
                _22 = _21
                storage_dead _22
                storage_dead _15
                _0 = ()
                return
            }
            fn b1() -> fn() {
              _0: fn()  // return
              bb0:
                _0 = fn b0
                return
            }
        "#]],
    );
}

#[test]
fn mid_chain_deref_write_reads_the_inner_pointer_then_stores() {
    check_mir(
        r#"
static main = fn() {
    let mut x: usize = 1;
    let mut p = x.&raw;
    let pp = p.&raw;
    unsafe { pp.*.* = 7; }
};
"#,
        expect![[r#"
            item main:
            fn b0() -> () {
              _0: ()  // return
              _1: usize  // x
              _2: usize.&raw
              _3: usize.&raw  // p
              _4: usize.&raw.&raw
              _5: usize.&raw.&raw  // pp
              _6: usize.&raw.&raw
              _7: usize.&raw
              bb0:
                _1 = 1
                _2 = _1.&raw
                _3 = _2
                _4 = _3.&raw
                _5 = _4
                _6 = _5
                _7 = _6.*
                _7.* = 7
                _0 = ()
                return
            }
            fn b1() -> fn() {
              _0: fn()  // return
              bb0:
                _0 = fn b0
                return
            }
        "#]],
    );
}

#[test]
fn addr_of_array_element_and_through_deref_lower_without_promotion_of_the_pointer() {
    check_mir(
        r#"
static main = fn() -> usize {
    let mut a: [usize; 2] = [1, 2];
    let e = a[0].&raw;
    let mut r = struct { x = 1 };
    let p = r.&raw;
    unsafe {
        let q = p.*.x.&raw;
        q.*
    }
};
"#,
        expect![[r#"
            item main:
            fn b0() -> usize {
              _0: usize  // return
              _1: [usize; 2]
              _2: [usize; 2]  // a
              _3: fn(usize)
              _4: ()
              _5: usize.&raw
              _6: usize.&raw  // e
              _7: struct { x: usize }
              _8: struct { x: usize }  // r
              _9: struct { x: usize }.&raw
              _10: struct { x: usize }.&raw  // p
              _11: struct { x: usize }.&raw
              _12: usize.&raw
              _13: usize.&raw  // q
              _14: usize.&raw
              _15: usize
              bb0:
                _1 = [1, 2]
                _2 = _1
                _3 = instantiate check_index(2)
                _4 = call _3(0) -> bb1
              bb1:
                _5 = _2[0].&raw
                _6 = _5
                _7 = { x: 1 }
                _8 = _7
                _9 = _8.&raw
                _10 = _9
                _11 = _10
                _12 = _11.*.0.&raw
                _13 = _12
                _14 = _13
                _15 = _14.*
                storage_dead _13
                _0 = _15
                return
            }
            fn b1() -> fn() -> usize {
              _0: fn() -> usize  // return
              bb0:
                _0 = fn b0
                return
            }
        "#]],
    );
}

// ---- fixed-size arrays ----

#[test]
fn array_literal_index_and_element_assign_lower() {
    check_mir(
        r#"
static f = fn {
    let mut a: [usize; 3] = [1, 2, 3];
    let x = a[1];
    a[2] = x;
};
"#,
        expect![[r#"
            item f:
            fn b0() -> () {
              _0: ()  // return
              _1: [usize; 3]
              _2: [usize; 3]  // a
              _3: [usize; 3].&
              _4: fn([usize; 3].&, usize) -> usize.&
              _5: usize.&
              _6: usize
              _7: usize  // x
              _8: usize
              _9: [usize; 3].&mut
              _10: fn([usize; 3].&mut, usize) -> usize.&mut
              _11: usize.&mut
              bb0:
                _1 = [1, 2, 3]
                _2 = _1
                _3 = _2.&
                _4 = instantiate index(3)
                _5 = call _4(_3, 1) -> bb1
              bb1:
                _6 = _5.*
                _7 = _6
                _8 = _7
                _9 = _2.&mut
                _10 = instantiate index_mut(3)
                _11 = call _10(_9, 2) -> bb2
              bb2:
                _11.* = _8
                _0 = ()
                return
            }
            fn b1() -> fn() {
              _0: fn()  // return
              bb0:
                _0 = fn b0
                return
            }
        "#]],
    );
}

#[test]
fn array_repeat_and_nested_index_assign_lower() {
    check_mir(
        r#"
static f = fn {
    let mut m: [[usize; 2]; 2] = [[0; 2]; 2];
    m[0][1] = 5;
};
"#,
        expect![[r#"
            item f:
            fn b0() -> () {
              _0: ()  // return
              _1: [usize; 2]
              _2: [[usize; 2]; 2]
              _3: [[usize; 2]; 2]  // m
              _4: [[usize; 2]; 2].&mut
              _5: fn([[usize; 2]; 2].&mut, usize) -> [usize; 2].&mut
              _6: [usize; 2].&mut
              _7: [usize; 2].&mut
              _8: fn([usize; 2].&mut, usize) -> usize.&mut
              _9: usize.&mut
              bb0:
                _1 = [0; 2]
                _2 = [_1; 2]
                _3 = _2
                _4 = _3.&mut
                _5 = instantiate index_mut(2)
                _6 = call _5(_4, 0) -> bb1
              bb1:
                _7 = _6.*.&mut
                _8 = instantiate index_mut(2)
                _9 = call _8(_7, 1) -> bb2
              bb2:
                _9.* = 5
                _0 = ()
                return
            }
            fn b1() -> fn() {
              _0: fn()  // return
              bb0:
                _0 = fn b0
                return
            }
        "#]],
    );
}

#[test]
fn compile_time_out_of_bounds_lowers_to_a_trap() {
    check_mir(
        "static f = fn { let a: [usize; 2] = [1, 2]; let x = a[2]; };",
        expect![[r#"
            item f:
            fn b0() -> () {
              _0: ()  // return
              _1: [usize; 2]
              _2: [usize; 2]  // a
              _3: usize
              _4: usize  // x
              bb0:
                _1 = [1, 2]
                _2 = _1
                _3 = trap "index out of bounds: the length is 2 but the index is 2" -> bb1
              bb1:
                _4 = _3
                _0 = ()
                return
            }
            fn b1() -> fn() {
              _0: fn()  // return
              bb0:
                _0 = fn b0
                return
            }
        "#]],
    );
}

// ---- the heap builtins --------------------------------------------------

#[test]
fn heap_builtin_calls_lower_as_plain_builtin_calls() {
    // Erasure at work: `alloc_array::<usize>`'s MIR carries NO type
    // argument — the callee is the bare builtin constant, the machine
    // allocates `n` uninit elements whatever `T` was.
    check_mir(
        r#"
static f = fn (p: usize.&raw, n: usize) -> () {
    unsafe {
        let r = alloc_array::<usize>(n);
        dealloc_array(p, 1)
    };
};
"#,
        expect![[r#"
            item f:
            fn b0(_1: usize.&raw, _2: usize) -> () {
              _0: ()  // return
              _1: usize.&raw  // param p
              _2: usize  // param n
              _3: usize
              _4: AllocResult::<usize>
              _5: AllocResult::<usize>  // r
              _6: usize.&raw
              _7: ()
              bb0:
                _3 = _2
                _4 = call builtin alloc_array(_3) -> bb1
              bb1:
                _5 = _4
                _6 = _1
                _7 = call builtin dealloc_array(_6, 1) -> bb2
              bb2:
                storage_dead _5
                _0 = ()
                return
            }
            fn b1() -> fn(usize.&raw, usize) {
              _0: fn(usize.&raw, usize)  // return
              bb0:
                _0 = fn b0
                return
            }
        "#]],
    );
}

#[test]
fn unsafe_builtin_call_outside_unsafe_lowers_to_a_trap() {
    // The call must not execute at all: it traps with exactly the
    // squiggle's message (arguments still evaluated for their effects).
    check_mir(
        r#"
static f = fn (p: usize.&raw) -> () {
    dealloc_array(p, 1);
};
"#,
        expect![[r#"
            item f:
            fn b0(_1: usize.&raw) -> () {
              _0: ()  // return
              _1: usize.&raw  // param p
              _2: usize.&raw
              _3: ()
              bb0:
                _2 = _1
                _3 = trap "calling `dealloc_array` requires an `unsafe { ... }` block" -> bb1
              bb1:
                _0 = ()
                return
            }
            fn b1() -> fn(usize.&raw) {
              _0: fn(usize.&raw)  // return
              bb0:
                _0 = fn b0
                return
            }
        "#]],
    );
}

#[test]
fn heap_alloc_in_initializer_gets_a_conditional_const_trap() {
    // Initializer level is the one const context with a runtime escape,
    // so the fence is a ConstTrap: forcing the item traps, the runner's
    // synthetic entry may proceed.
    check_mir(
        "static x = alloc_array::<usize>(1);",
        expect![[r#"
            item x:
            fn b0() -> AllocResult::<usize> {
              _0: AllocResult::<usize>  // return
              _1: AllocResult::<usize>
              bb0:
                const trap "cannot allocate during compile-time evaluation: const-built heap values wait for an interning design" -> bb1
              bb1:
                _1 = call builtin alloc_array(1) -> bb2
              bb2:
                _0 = _1
                return
            }
        "#]],
    );
}

#[test]
fn unary_minus_on_a_literal_folds_and_on_a_value_lowers_to_a_neg() {
    // `-n` is a real runtime operation (`Neg`); `-128` folds into the
    // typed constant — the positive magnitude never materializes, which
    // is what lets `i8::MIN` exist at all.
    check_mir(
        "static f = fn (n: i8) -> i8 { if n == -128 { -n } else { n } };",
        expect![[r#"
            item f:
            fn b0(_1: i8) -> i8 {
              _0: i8  // return
              _1: i8  // param n
              _2: i8
              _3: bool
              _4: i8
              _5: i8
              _6: i8
              _7: i8
              bb0:
                _2 = _1
                _3 = Eq(_2, -128)
                if _3 -> [then: bb1, else: bb2]
              bb1:
                _5 = _1
                _6 = Neg(_5)
                _4 = _6
                goto -> bb3
              bb2:
                _7 = _1
                _4 = _7
                goto -> bb3
              bb3:
                _0 = _4
                return
            }
            fn b1() -> fn(i8) -> i8 {
              _0: fn(i8) -> i8  // return
              bb0:
                _0 = fn b0
                return
            }
        "#]],
    );
}
