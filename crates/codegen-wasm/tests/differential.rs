//! The targeted differential battery: one program per language feature
//! that has to survive compilation, each run under the interpreter and
//! under the compiled module and required to agree.
//!
//! `examples.rs` is the same machine pointed at `examples/`; this file is
//! where the sharp edges live (overflow at every width, division traps,
//! enum construction, dictionary dispatch, divergence).

mod harness;

use harness::{check, check_many, check_results, trap_kind};

// --- arithmetic, widths, and the ruled trap-on-overflow ------------------

#[test]
fn integer_arithmetic_of_every_width() {
    check(
        r#"
static main = fn () -> () {
    let a: u8 = 200;
    let b: u8 = 55;
    if a + b == 255 { print("u8 ok\n") } else { print("u8 bad\n") };
    let c: i8 = 0 - 128;
    if c < 0 { print("i8 ok\n") } else { print("i8 bad\n") };
    let d: u16 = 65535;
    if d / 5 == 13107 { print("u16 ok\n") } else { print("u16 bad\n") };
    let e: i16 = 0 - 32768;
    if e + 32767 == 0 - 1 { print("i16 ok\n") } else { print("i16 bad\n") };
    let f: u32 = 4294967295;
    if f - 1 == 4294967294 { print("u32 ok\n") } else { print("u32 bad\n") };
    let g: i32 = 2147483647;
    if g / 2 == 1073741823 { print("i32 ok\n") } else { print("i32 bad\n") };
    let h: u64 = 18446744073709551615;
    if h / 3 == 6148914691236517205 { print("u64 ok\n") } else { print("u64 bad\n") };
    let i: i64 = 0 - 9223372036854775808;
    if i + 1 < 0 { print("i64 ok\n") } else { print("i64 bad\n") };
    let j: usize = 12;
    if j * j == 144 { print("usize ok\n") } else { print("usize bad\n") };
    let k: isize = 0 - 7;
    if k * 3 == 0 - 21 { print("isize ok\n") } else { print("isize bad\n") };
}
"#,
        "main()",
    );
}

#[test]
fn remainder_truncates_toward_zero_at_every_width() {
    let zero = "trap: attempt to calculate the remainder with a divisor of zero";
    check_results(
        r#"
static rem_i8 = fn (a: i8, b: i8) -> i8 { a % b };
static rem_u8 = fn (a: u8, b: u8) -> u8 { a % b };
static rem_i32 = fn (a: i32, b: i32) -> i32 { a % b };
static rem_u32 = fn (a: u32, b: u32) -> u32 { a % b };
static rem_i64 = fn (a: i64, b: i64) -> i64 { a % b };
static rem_u64 = fn (a: u64, b: u64) -> u64 { a % b };
static rem_isize = fn (a: isize, b: isize) -> isize { a % b };
"#,
        &[
            ("rem_i8(-7, 2)", "-1"),
            ("rem_i8(7, -2)", "1"),
            ("rem_i8(-7, -2)", "-1"),
            ("rem_i8(-128, -1)", "0"),
            ("rem_u8(255, 7)", "3"),
            ("rem_i32(-2147483648, -1)", "0"),
            ("rem_i32(-2147483648, 7)", "-2"),
            ("rem_u32(4294967295, 10)", "5"),
            ("rem_i64(-9223372036854775808, -1)", "0"),
            ("rem_i64(-9223372036854775807, 10)", "-7"),
            ("rem_u64(18446744073709551615, 10)", "5"),
            ("rem_isize(-7, 2)", "-1"),
            ("rem_u8(1, 0)", zero),
            ("rem_i64(-1, 0)", zero),
        ],
    );
}

#[test]
fn conversions_agree_at_every_boundary() {
    // `try_into` at the edges of each target, from sources whose slot reads
    // signed, unsigned below 64 bits, and unsigned at 64 bits (a `u64`
    // above `i64::MAX` is negative as an `i64`).
    check_many(
        r#"
static u64_to_u8 = fn (x: u64) -> u8 {
    match x.try_into::<u8>() { ::Ok(v) => v, ::Err(_) => 7 }
};
static u64_to_i64 = fn (x: u64) -> i64 {
    match x.try_into::<i64>() { ::Ok(v) => v, ::Err(_) => 7 }
};
static i64_to_u64 = fn (x: i64) -> u64 {
    match x.try_into::<u64>() { ::Ok(v) => v, ::Err(_) => 7 }
};
static i32_to_i8 = fn (x: i32) -> i8 {
    match x.try_into::<i8>() { ::Ok(v) => v, ::Err(_) => 7 }
};
static u32_to_char = fn (x: u32) -> u32 {
    match x.try_into::<char>() { ::Ok(c) => c.into(), ::Err(_) => 7 }
};
static widen = fn (a: u8, b: i16, c: char) -> i64 {
    a.into::<i64>() + b.into::<i64>() + c.into::<i64>()
};
"#,
        &[
            "u64_to_u8(255)",
            "u64_to_u8(256)",
            "u64_to_u8(18446744073709551615)",
            "u64_to_i64(9223372036854775807)",
            "u64_to_i64(9223372036854775808)",
            "i64_to_u64(0)",
            "i64_to_u64(-1)",
            "i32_to_i8(-128)",
            "i32_to_i8(-129)",
            "i32_to_i8(127)",
            "i32_to_i8(128)",
            "u32_to_char(55295)",
            "u32_to_char(55296)",
            "u32_to_char(57343)",
            "u32_to_char(57344)",
            "u32_to_char(1114111)",
            "u32_to_char(1114112)",
            "widen(200, -300, 'a')",
        ],
    );
}

#[test]
fn usize_and_isize_are_32_bits_in_the_interpreter_and_the_module() {
    // wasm32's pointer width: overflow and `try_into` stop at 32
    // bits, under the interpreter as in the module.
    check_results(
        r#"
static to_usize = fn (x: u64) -> bool {
    match x.try_into::<usize>() { ::Ok(_) => true, ::Err(_) => false }
};
static to_isize = fn (x: i64) -> bool {
    match x.try_into::<isize>() { ::Ok(_) => true, ::Err(_) => false }
};
static from_usize = fn (x: usize) -> u32 {
    match x.try_into::<u32>() { ::Ok(v) => v, ::Err(_) => 7 }
};
static add_usize = fn (a: usize, b: usize) -> usize { a + b };
static mul_isize = fn (a: isize, b: isize) -> isize { a * b };
"#,
        &[
            ("to_usize(4294967295)", "true"),
            ("to_usize(4294967296)", "false"),
            ("to_isize(2147483647)", "true"),
            ("to_isize(2147483648)", "false"),
            ("to_isize(-2147483648)", "true"),
            ("to_isize(-2147483649)", "false"),
            ("from_usize(4294967295)", "4294967295"),
            ("add_usize(4294967294, 1)", "4294967295"),
            (
                "add_usize(4294967295, 1)",
                "trap: arithmetic overflow: `4294967295 + 1` does not fit in `usize`",
            ),
            ("mul_isize(65536, 32767)", "2147418112"),
            (
                "mul_isize(65536, 32768)",
                "trap: arithmetic overflow: `65536 * 32768` does not fit in `isize`",
            ),
        ],
    );
}

#[test]
fn the_trap_kinds_are_distinguishable() {
    use codegen_wasm::TrapKind;
    assert_eq!(
        trap_kind(
            "static main = fn () -> usize { let a: usize = 0; a - 1 }",
            "main()"
        ),
        TrapKind::Overflow
    );
    assert_eq!(
        trap_kind(
            "static main = fn () -> usize { let a: usize = 1; let b: usize = 0; a / b }",
            "main()"
        ),
        TrapKind::DivideByZero
    );
    assert_eq!(
        trap_kind(
            "static main = fn () -> usize { let a: usize = 1; let b: usize = 0; a % b }",
            "main()"
        ),
        TrapKind::DivideByZero
    );
    assert_eq!(
        trap_kind(
            r#"static main = fn () -> usize { panic("boom") }"#,
            "main()"
        ),
        TrapKind::Panic
    );
    assert_eq!(
        trap_kind(
            "static main = fn (i: usize) -> usize { let a = [1, 2, 3]; a[i] }",
            "main(9)"
        ),
        TrapKind::IndexOutOfBounds
    );
}

// --- control flow --------------------------------------------------------

#[test]
fn deferred_bindings_assigned_on_every_path() {
    check(
        r#"
static pick = fn (c: bool) -> usize {
    let mut x: usize;
    if c { x = 1; } else { x = 2; }
    x
};
static last_double = fn (n: usize) -> usize {
    let mut x;
    let mut i = 0;
    loop {
        x = i * 2;
        i = i + 1;
        if i > n { break; }
    }
    x
};
static main = fn () -> usize { pick(true) + pick(false) + last_double(3) }
"#,
        "main()",
    );
}

#[test]
fn divergence_shapes_survive() {
    // A `!`-typed callee: the call has no continuation at all.
    check(
        r#"
static bail = fn (n: usize) -> ! { panic("bail") };
static main = fn () -> usize {
    let x = 1;
    if x == 1 { bail(x) } else { 0 }
}
"#,
        "main()",
    );
    // A diverging body with no `return` at all.
    check(
        r#"
static spin = fn () -> ! { panic("never returns") };
static main = fn () -> usize { spin() }
"#,
        "main()",
    );
}

// --- data ----------------------------------------------------------------

#[test]
fn records_by_value_and_structural_equality() {
    check(
        r#"
type Point = struct { x: usize, y: str };
static main = fn () -> bool {
    let a = Point(struct { x = 1, y = "hi" });
    let b = Point(struct { x = 1, y = "hi" });
    let c = Point(struct { x = 1, y = "ho" });
    if a == b { print("equal\n") } else { print("unequal\n") };
    if a == c { print("wrong\n") } else { print("differs\n") };
    a.x == 1
}
"#,
        "main()",
    );
}

#[test]
fn nested_records_pass_through_calls_by_value() {
    check(
        r#"
type Inner = struct { a: usize, b: usize };
type Outer = struct { inner: Inner, tag: bool };
static bump = fn (o: Outer) -> Outer {
    Outer(struct { inner = Inner(struct { a = o.inner.a + 1, b = o.inner.b }), tag = o.tag })
};
static main = fn () -> usize {
    let o = bump(Outer(struct { inner = Inner(struct { a = 1, b = 2 }), tag = true }));
    o.inner.a + o.inner.b
}
"#,
        "main()",
    );
}

#[test]
fn arrays_literals_repeat_and_indexing() {
    check(
        r#"
static main = fn () -> usize {
    let a: [usize; 3] = [1, 2, 3];
    let b: [usize; 4] = [7; 4];
    let mut c: [usize; 3] = [0; 3];
    let mut i = 0;
    loop {
        if i == 3 { break; };
        c[i] = a[i] * 2;
        i = i + 1;
    };
    let nested: [[usize; 2]; 2] = [[1, 2], [3, 4]];
    c[0] + c[2] + b[3] + nested[1][0]
}
"#,
        "main()",
    );
}

#[test]
fn a_runtime_index_out_of_bounds_traps_like_the_interpreter() {
    check(
        r#"
static main = fn (i: usize) -> usize {
    let a: [usize; 2] = [1, 2];
    a[i]
}
"#,
        "main(5)",
    );
}

#[test]
fn enums_construct_reassign_and_match() {
    check(
        r#"
type Light = enum { Red, Yellow, Green };
static advance = const fn (l: Light) -> Light {
    match l {
        ::Red => Light::Green,
        ::Green => Light::Yellow,
        ::Yellow => Light::Red,
    }
};
static describe = fn (l: Light) -> str {
    match l {
        ::Red => "stop",
        ::Yellow => "caution",
        ::Green => "go",
    }
};
static main = fn () -> () {
    print(describe(Light::Red));
    print("\n");
    print(describe(advance(Light::Red)));
    print("\n");
    let mut l = Light::Red;
    l = Light::Yellow;
    print(describe(l));
    print("\n");
}
"#,
        "main()",
    );
}

#[test]
fn enum_payloads_construct_and_destructure() {
    check(
        r#"
type Shape = enum { Point, Circle(usize), Rect(usize, usize) };
static area = fn (s: Shape) -> usize {
    match s {
        ::Point => 0,
        ::Circle(r) => r * r * 3,
        ::Rect(w, h) => w * h,
    }
};
static main = fn () -> usize {
    area(Shape::Circle(2)) + area(Shape::Rect(3, 4)) + area(Shape::Point)
}
"#,
        "main()",
    );
}

#[test]
fn a_non_exhaustive_match_traps_with_the_editors_message() {
    check(
        r#"
type Shape = enum { Point, Circle(usize) };
static describe = fn (s: Shape) -> usize {
    match s {
        ::Circle(r) => r,
    }
};
static main = fn () -> usize { describe(Shape::Point) }
"#,
        "main()",
    );
}

#[test]
fn a_refutable_parameter_pattern_traps_with_the_editors_message() {
    check(
        r#"
type S = enum { A(usize), B(usize, usize) };
static f = fn (::B(x, y): S) -> usize { x + y };
static main = fn () -> usize { f(S::A(1)) }
"#,
        "main()",
    );
}

// --- statics, const evaluation, strings ----------------------------------

#[test]
fn statics_are_const_baked() {
    check(
        r#"
static seconds_per_day: usize = 60 * 60 * 24;
static double: fn(usize) -> usize = const fn (n: usize) -> usize { n + n };
static fortnight = double(seconds_per_day) * 7;
static banner = "computed at compile time\n";
static table = const {
    let mut t = [0; 5];
    let mut i = 0;
    loop {
        if i == 5 { break t; };
        t[i] = i * i;
        i = i + 1;
    }
};
static main = fn () -> usize {
    print(banner);
    fortnight + table[4]
}
"#,
        "main()",
    );
}

#[test]
fn string_literals_print_and_compare() {
    check(
        r#"
static main = fn () -> bool {
    print("tabs\tand\nnewlines\n");
    print("quote: \" backslash: \\ nul-free\n");
    let a = "same";
    let b = "same";
    let c = "other";
    if a == b { print("eq\n") } else { print("ne\n") };
    if a == c { print("wrong\n") } else { print("differs\n") };
    a != c
}
"#,
        "main()",
    );
}

#[test]
fn character_literals_compare_and_dispatch() {
    // `char` is a scalar on this target — one slot, like `bool` — so
    // literals, `==`/`!=` and character-pattern dispatch all reach the
    // ordinary scalar paths. A multi-byte literal is the same one slot:
    // the value is a codepoint number, never its UTF-8 bytes.
    check(
        r#"
static classify = fn (c: char) -> usize {
    match c {
        '(' => 1,
        ')' => 2,
        '\n' => 3,
        'æ' => 4,
        _ => 0,
    }
};
static main = fn () -> bool {
    let a = 'x';
    let b = 'x';
    if a == b { print("eq\n") } else { print("ne\n") };
    if a == 'y' { print("wrong\n") } else { print("differs\n") };
    if classify('(') == 1 { print("open\n") } else { print("bad\n") };
    if classify(')') == 2 { print("close\n") } else { print("bad\n") };
    if classify('\n') == 3 { print("newline\n") } else { print("bad\n") };
    if classify('æ') == 4 { print("multibyte\n") } else { print("bad\n") };
    if classify('z') == 0 { print("other\n") } else { print("bad\n") };
    a != 'y'
}
"#,
        "main()",
    );
}

#[test]
fn integer_literal_patterns_dispatch() {
    // Integer patterns lower to the character lowering's own equality
    // chain, so the backend learns nothing new — but the CONSTANTS are
    // typed at the scrutinee's width, and a narrow one (`u8`) must be
    // emitted and compared at that width like every other narrow integer
    // on this target. Both widths in one program, so a wrong-width
    // constant would show up as a mismatch against the interpreter.
    check(
        r#"
static narrow = fn (b: u8) -> usize {
    match b {
        0 => 1,
        255 => 2,
        _ => 0,
    }
};
static wide = fn (d: usize) -> usize {
    match d {
        0 => 10,
        4294967296 => 20,
        _ => 0,
    }
};
static main = fn () -> bool {
    if narrow(0) == 1 { print("zero\n") } else { print("bad\n") };
    if narrow(255) == 2 { print("max\n") } else { print("bad\n") };
    if narrow(9) == 0 { print("other\n") } else { print("bad\n") };
    if wide(0) == 10 { print("wide zero\n") } else { print("bad\n") };
    if wide(4294967296) == 20 { print("past 32 bits\n") } else { print("bad\n") };
    if wide(1) == 0 { print("wide other\n") } else { print("bad\n") };
    narrow(255) == 2
}
"#,
        "main()",
    );
}

#[test]
fn negative_integer_literal_patterns_dispatch() {
    // The sign folds into the arm's constant at the scrutinee's width, so
    // `-1` on an `i8` is the narrow all-ones byte and `-128` its minimum,
    // and on an `i64` the wide value past 32 bits must survive too.
    check(
        r#"
static narrow = fn (b: i8) -> usize {
    match b {
        -1 => 1,
        -128 => 2,
        1 => 3,
        _ => 0,
    }
};
static wide = fn (d: i64) -> usize {
    match d {
        -4294967296 => 10,
        -1 => 20,
        _ => 0,
    }
};
static main = fn () -> bool {
    if narrow(-1) == 1 { print("minus one\n") } else { print("bad\n") };
    if narrow(-128) == 2 { print("min\n") } else { print("bad\n") };
    if narrow(1) == 3 { print("plus one\n") } else { print("bad\n") };
    if narrow(127) == 0 { print("other\n") } else { print("bad\n") };
    if wide(-4294967296) == 10 { print("past 32 bits\n") } else { print("bad\n") };
    if wide(-1) == 20 { print("wide minus one\n") } else { print("bad\n") };
    if wide(4294967296) == 0 { print("wide other\n") } else { print("bad\n") };
    narrow(-1) == 1
}
"#,
        "main()",
    );
}

#[test]
fn character_const_arguments_monomorphize() {
    // `char` reaches the const-argument domain through the same machinery
    // `usize`/`str`/`bool` use, which means it also reaches the INSTANCE
    // KEY: two instantiations at different characters must be two
    // functions with each one's value baked in, and two at the same
    // character must collapse back into one.
    check(
        r#"
static pick = const fn::<const C: char>() -> char { C };
static is_open = const fn::<const C: char>(c: char) -> bool { c == C };
static main = fn () -> bool {
    if pick::<'('>() == '(' { print("open\n") } else { print("bad\n") };
    if pick::<'æ'>() == 'æ' { print("multibyte\n") } else { print("bad\n") };
    if pick::<'('>() == pick::<')'>() { print("bad\n") } else { print("distinct\n") };
    if is_open::<'('>('(') { print("hit\n") } else { print("bad\n") };
    if is_open::<'('>(')') { print("bad\n") } else { print("miss\n") };
    pick::<'x'>() == pick::<'x'>()
}
"#,
        "main()",
    );
}

#[test]
fn next_char_is_refused_by_name() {
    // `next_char` decodes a `str` at a byte index, and this backend has no
    // way to do that: a string is (offset, length) into a data segment,
    // with no runtime decoder anywhere. Refused BY NAME, through the same
    // per-builtin path `read_line` takes — never half-implemented, and
    // never folded into a vaguer "strings are limited" excuse.
    let message = harness::refusal(
        r#"
static main = fn () -> usize {
    match "ab".next_char(0) {
        ::Char(c, next) => next,
        ::End => 0,
    }
}
"#,
        "main()",
    );
    assert!(
        message.contains("the `next_char` builtin is not supported by the wasm backend yet"),
        "unexpected refusal: {message}"
    );
}

#[test]
fn the_blesses_are_refused_by_name() {
    // TODO(#346): these should compile. Refused by name, as `read_line` and
    // `next_char` are.
    for spelling in ["str_from_utf8", "str_from_utf8_unchecked"] {
        let message = harness::refusal(
            &format!(
                r#"
static main = fn () -> usize {{
    let mut b: u8 = 104;
    unsafe {{ {spelling}(b.&raw, 1); }};
    0
}}
"#
            ),
            "main()",
        );
        assert!(
            message.contains(&format!(
                "the `{spelling}` builtin is not supported by the wasm backend yet"
            )),
            "unexpected refusal: {message}"
        );
    }
}

// --- functions, generics, traits ----------------------------------------

#[test]
fn a_function_value_passed_as_an_argument_becomes_a_direct_call() {
    check(
        r#"
static double: fn(usize) -> usize = fn (n: usize) -> usize { n + n };
static triple: fn(usize) -> usize = fn (n: usize) -> usize { n * 3 };
static apply_twice: fn(fn(usize) -> usize, usize) -> usize =
    fn (f: fn(usize) -> usize, x: usize) -> usize { f(f(x)) };
static main = fn () -> usize { apply_twice(double, 5) + apply_twice(triple, 2) }
"#,
        "main()",
    );
}

#[test]
fn generic_functions_monomorphize_per_type_argument() {
    check(
        r#"
static id = fn::<T>(x: T) -> T { x };
static main = fn () -> usize {
    print(id::<str>("text"));
    print("\n");
    let n = id::<usize>(7);
    let b = id::<bool>(true);
    if b { n } else { 0 }
}
"#,
        "main()",
    );
}

#[test]
fn a_member_own_type_param_monomorphizes_per_instantiation() {
    // A member's OWN type argument, which is erased at the MIR boundary
    // like every other type argument and re-derived by `mono::unify` from
    // the concrete call site. Two `U`s of different LAYOUT through one
    // member body is the thing that has to survive that round trip.
    check(
        r#"
type Option = enum::<T> { Some(T), None } with {
    impl Self {
        unwrap = const fn(s: Self) -> T {
            match s { ::Some(t) => t, ::None => panic("none") }
        }
        flat_map = fn::<U>(s: Self, f: fn(T) -> Option::<U>) -> Option::<U> {
            match s {
                ::Some(v) => { f(v) }
                ::None => { Option::None }
            }
        }
    }
};
type Wide = struct { a: usize, b: usize };
static twice = fn (n: usize) -> Option::<usize> { Option::Some(n + n) };
static spread = fn (n: usize) -> Option::<Wide> { Option::Some(Wide(struct { a = n, b = n + 1 })) };
static main = fn () -> usize {
    let n = Option::Some(3).flat_map(twice).unwrap();
    let w = Option::Some(10).flat_map::<Wide>(spread).unwrap();
    let none: Option::<usize> = Option::None;
    let z = Option::unwrap(Option::flat_map::<usize>(Option::Some(1), twice));
    n + w.a + w.b + z
}
"#,
        "main()",
    );
}

#[test]
fn const_generics_instantiate_and_forward() {
    check(
        r#"
static square = const fn::<const N: usize>() -> usize { N * N };
static step = const fn::<const N: usize>(acc: usize) -> usize { acc * N };
static cube = const fn::<const N: usize>() -> usize { step::<const N>(N * N) };
static main = fn () -> usize { square::<7>() + cube::<3>() + square::<const { 3 + 4 }>() }
"#,
        "main()",
    );
}

#[test]
fn a_generic_type_with_a_const_length_lays_out_per_instantiation() {
    check(
        r#"
type Buf = struct::<const N: usize> { data: [usize; N], len: usize };
static main = fn () -> usize {
    let two: Buf::<2> = Buf::<2>(struct { data = [40, 2], len = 2 });
    let three: Buf::<3> = Buf::<3>(struct { data = [1, 2, 3], len = 3 });
    two.data[0] + two.data[1] + three.data[2]
}
"#,
        "main()",
    );
}

#[test]
fn trait_dictionaries_resolve_into_direct_calls() {
    // The milestone shape: a bound-directed dot-call inside a generic
    // body, a qualified short form, and impls in both homes.
    check(
        r#"
trait Write = requires {
    push: fn(Self, str) -> Self;
};
trait Display = requires {
    fmt: fn::<W: Write>(Self, W) -> W;
} with {
    impl str {
        fmt = fn::<W: Write>(x: str, w: W) -> W { w.push(x) };
    }
};
type Sink = struct { pushes: usize } with {
    impl Write {
        push = fn (w: Self, s: str) -> Self {
            print(s);
            Sink(struct { pushes = w.pushes + 1 })
        };
    }
};
type Tag = struct { name: str } with {
    impl Display {
        fmt = fn::<W: Write>(t: Self, w: W) -> W {
            let w = Display::fmt("<", w);
            let w = w.push(t.name);
            Display::fmt(">", w)
        };
    }
};
static show = fn::<T: Display>(x: T) -> usize {
    let s = Sink(struct { pushes = 0 });
    let s = x.fmt(s);
    s.pushes
};
static main = fn () -> usize {
    let a = show::<str>("bare");
    print("\n");
    let b = show::<Tag>(Tag(struct { name = "tagged" }));
    print("\n");
    a + b
}
"#,
        "main()",
    );
}

#[test]
fn qualified_and_named_self_call_forms() {
    check(
        r#"
trait Greet = requires {
    hello: fn(Self) -> str;
} with {
    impl usize {
        hello = fn (x: usize) -> str { "number" };
    }
};
type Name = struct { n: usize } with {
    impl Self {
        len = fn (x: Self) -> usize { x.n };
    }
    impl Greet {
        hello = fn (x: Self) -> str { "name" };
    }
};
static main = fn () -> usize {
    let n = Name(struct { n = 3 });
    let seven: usize = 7;
    print(Greet::hello(seven));
    print("\n");
    print(Greet::<Self = Name>::hello(n));
    print("\n");
    Name::len(n)
}
"#,
        "main()",
    );
}

// --- places: writing into aggregates ------------------------------------

#[test]
fn field_assignment_writes_through_a_place() {
    check(
        r#"
type Point = struct { x: usize, y: str };
static main = fn () -> usize {
    let mut p = Point(struct { x = 1, y = "start" });
    p.x = 40;
    p.y = "end";
    print(p.y);
    print("\n");
    p.x + 2
}
"#,
        "main()",
    );
}

#[test]
fn nested_field_and_element_assignment() {
    check(
        r#"
type Inner = struct { data: [usize; 3], tag: bool };
type Outer = struct { inner: Inner, count: usize };
static main = fn () -> usize {
    let mut o = Outer(struct {
        inner = Inner(struct { data = [1, 2, 3], tag = false }),
        count = 0,
    });
    o.inner.data[1] = 20;
    o.inner.tag = true;
    o.count = o.count + 1;
    let mut i = 0;
    let mut sum = 0;
    loop {
        if i == 3 { break; };
        sum = sum + o.inner.data[i];
        i = i + 1;
    };
    if o.inner.tag { sum + o.count } else { 0 }
}
"#,
        "main()",
    );
}

#[test]
fn arrays_and_records_compare_structurally() {
    check(
        r#"
type Pair = struct { a: [usize; 2], b: str };
static main = fn () -> bool {
    let x = Pair(struct { a = [1, 2], b = "same" });
    let y = Pair(struct { a = [1, 2], b = "same" });
    let z = Pair(struct { a = [1, 3], b = "same" });
    if x == y { print("eq\n") } else { print("ne\n") };
    if x == z { print("wrong\n") } else { print("differs\n") };
    x != z
}
"#,
        "main()",
    );
}

#[test]
fn a_catch_all_match_arm_takes_the_otherwise_edge() {
    check(
        r#"
type Shape = enum { Point, Circle(usize), Rect(usize, usize) };
static describe = fn (s: Shape) -> str {
    match s {
        ::Circle(r) => "circle",
        other => "something else",
    }
};
static main = fn () -> () {
    print(describe(Shape::Circle(1)));
    print("\n");
    print(describe(Shape::Rect(2, 3)));
    print("\n");
    print(describe(Shape::Point));
    print("\n");
}
"#,
        "main()",
    );
}

#[test]
fn statics_of_aggregate_and_string_types_bake_in() {
    check(
        r#"
static WORDS: [str; 3] = ["alpha", "beta", "gamma"];
type Config = struct { name: str, sizes: [usize; 2], on: bool };
static CONFIG = Config(struct { name = "cfg", sizes = [7, 8], on = true });
static main = fn () -> usize {
    print(WORDS[2]);
    print(" ");
    print(CONFIG.name);
    print("\n");
    if CONFIG.on { CONFIG.sizes[0] + CONFIG.sizes[1] } else { 0 }
}
"#,
        "main()",
    );
}

#[test]
fn a_generic_over_a_record_and_an_array_lays_out_per_instance() {
    check(
        r#"
type Point = struct { x: usize, y: usize };
static first = fn::<T>(a: T, b: T) -> T { a };
static main = fn () -> usize {
    let p = first::<Point>(Point(struct { x = 3, y = 4 }), Point(struct { x = 0, y = 0 }));
    let arr = first::<[usize; 2]>([5, 6], [0, 0]);
    let s = first::<str>("kept", "dropped");
    print(s);
    print("\n");
    p.x + p.y + arr[0] + arr[1]
}
"#,
        "main()",
    );
}

#[test]
fn a_const_block_reading_a_const_param_is_evaluated_per_instantiation() {
    check(
        r#"
static scaled = const fn::<const N: usize>(x: usize) -> usize {
    x * const { N * 2 }
};
static main = fn () -> usize { scaled::<3>(2) + scaled::<5>(2) }
"#,
        "main()",
    );
}

#[test]
fn a_runtime_index_into_an_array_of_records_selects_every_slot() {
    check(
        r#"
type Entry = struct { key: str, weight: usize };
static main = fn (i: usize) -> usize {
    let table: [Entry; 3] = [
        Entry(struct { key = "a", weight = 10 }),
        Entry(struct { key = "b", weight = 20 }),
        Entry(struct { key = "c", weight = 30 }),
    ];
    let picked = table[i];
    print(picked.key);
    print("\n");
    picked.weight
}
"#,
        "main(1)",
    );
}

#[test]
fn a_runtime_index_write_into_an_array_of_records() {
    check(
        r#"
type Entry = struct { key: str, weight: usize };
static main = fn (i: usize) -> usize {
    let mut table: [Entry; 3] = [
        Entry(struct { key = "a", weight = 1 }),
        Entry(struct { key = "b", weight = 2 }),
        Entry(struct { key = "c", weight = 3 }),
    ];
    table[i] = Entry(struct { key = "written", weight = 99 });
    print(table[2].key);
    print("\n");
    table[0].weight + table[1].weight + table[2].weight
}
"#,
        "main(2)",
    );
}

// --- two width bugs that a validating engine cannot catch on its own -----
//
// Both classes below compile to a module that validates and runs, so a
// wrong answer is the only sign anything is off. Each has a fixture pinning
// the bug class directly plus neighbours that vary the shape.

#[test]
fn a_tagged_enum_payload_read_is_sized_by_its_binding_not_by_variant_order() {
    // The payload column's type must NOT be taken from the first variant
    // declaring that position: a wider matched variant would then read
    // too few slots and the binding's tail would be zero-filled.
    // `enum { Small(u8), Big(u64, u64), Txt(str) }` matched at `::Txt(s)`
    // pins this — sizing the read from `Small`'s one slot would print
    // nothing at all, since the string's length slot would read as zero.
    check(
        r#"
type Wide = enum { Small(u8), Big(u64, u64), Txt(str) };
static which = fn (w: Wide) -> u64 {
    match w {
        ::Small(x) => 100,
        ::Big(a, b) => b - a,
        ::Txt(s) => { print(s); print("\n"); 0 },
    }
};
static main = fn () -> u64 {
    which(Wide::Txt("a string, printed in full")) + which(Wide::Big(7, 20)) + which(Wide::Small(3))
}
"#,
        "main()",
    );
}

#[test]
fn a_tagged_enum_payload_wider_than_the_first_variants() {
    // The same class with an aggregate payload: sizing `::B(r) => r.x *
    // 1000 + r.y`'s read from `A`'s one-slot `u8` column instead of the
    // matched `B(R2)` binding would drop `r.y` — a 2-slot record read
    // truncated to 1.
    check(
        r#"
type R2 = struct { x: usize, y: usize };
type Mix = enum { A(u8), B(R2) };
static go = fn (m: Mix) -> usize {
    match m {
        ::A(a) => 1,
        ::B(r) => r.x * 1000 + r.y,
    }
};
static main = fn (v: usize) -> usize { go(Mix::B(R2(struct { x = v, y = v + 1 }))) + go(Mix::A(3)) }
"#,
        "main(5)",
    );
}

#[test]
fn a_tagged_enum_payload_narrower_than_the_first_variants() {
    // The benign direction of the same layout question — pinned so a
    // binding narrower than an earlier variant cannot be sized from that
    // wider variant and over-read.
    check(
        r#"
type R2 = struct { x: usize, y: usize };
type Mix6 = enum { W(R2), N(u8) };
static go6 = fn (m: Mix6) -> usize {
    match m { ::W(r) => r.y, ::N(x) => 500 }
};
static main = fn () -> usize { go6(Mix6::N(9)) + go6(Mix6::W(R2(struct { x = 1, y = 77 }))) }
"#,
        "main()",
    );
}

#[test]
fn a_result_shaped_enum_carries_both_arms_through_a_tagged_parameter() {
    // The shape that made this urgent: `Ok(u64) / Err(str)` is ordinary
    // code, and both payloads sit in the same column.
    check(
        r#"
type Outcome = enum { Ok(u64), Err(str) };
static report = fn (o: Outcome) -> u64 {
    match o {
        ::Ok(v) => v,
        ::Err(message) => { print("failed: "); print(message); print("\n"); 0 },
    }
};
static divide = fn (a: u64, b: u64) -> Outcome {
    if b == 0 { Outcome::Err("division by zero") } else { Outcome::Ok(a / b) }
};
static main = fn () -> u64 { report(divide(84, 2)) + report(divide(1, 0)) }
"#,
        "main()",
    );
}

#[test]
fn a_heterogeneous_enum_survives_being_a_static_and_an_entry_value() {
    // Const-baked on one side, returned (and now DECODED by the harness)
    // on the other.
    check(
        r#"
type Wide = enum { Small(u8), Big(u64, u64), Txt(str) };
static baked: Wide = Wide::Txt("baked");
static echo = fn (w: Wide) -> u64 {
    match w {
        ::Small(x) => 1,
        ::Big(a, b) => a + b,
        ::Txt(s) => { print(s); 0 },
    }
};
static main = fn () -> u64 { let w = baked; echo(w) }
"#,
        "main()",
    );
    // The entry VALUE is the tagged enum itself: its tag and payload
    // columns are read back and compared.
    check(
        r#"
type Wide = enum { Small(u8), Big(u64, u64), Txt(str) };
static pick = fn (n: usize) -> Wide {
    if n == 0 { Wide::Small(3) } else if n == 1 { Wide::Big(4, 5) } else { Wide::Txt("chosen") }
};
static main = fn () -> Wide { pick(2) }
"#,
        "main()",
    );
}

#[test]
fn a_fn_literal_passed_to_a_generic_keeps_its_own_return_type() {
    // A `fn` literal operand must NOT be typed as the dummy `fn() -> ()`:
    // unification would then read that as `T = ()`, every `T` local would
    // become zero slots, and `call0(fn() -> usize { 5 })` would produce 0
    // while a `str`-returning literal printed nothing.
    check(
        r#"
static call0 = fn::<T>(f: fn() -> T) -> T { f() };
static call1 = fn::<T>(f: fn(T) -> T, x: T) -> T { f(x) };
static call0b = fn::<T>(f: fn() -> T, d: T) -> T { f() };
static five = fn () -> usize { 5 };
static main = fn () -> usize {
    print(call0(fn () -> str { "a literal's own type\n" }));
    let a = call0(fn () -> usize { 5 });
    let b = call1(fn (x: usize) -> usize { x + 2 }, 40);
    let c = call0b(fn () -> usize { 100 }, 9);
    let d = call0(five);
    a + b + c + d
}
"#,
        "main()",
    );
}

#[test]
fn a_fn_literal_returning_an_aggregate_through_a_generic() {
    // The same seam with a multi-slot `T`, where getting the width wrong
    // would corrupt every field rather than one value.
    check(
        r#"
type Point = struct { x: usize, y: str };
static call0 = fn::<T>(f: fn() -> T) -> T { f() };
static main = fn () -> usize {
    let p = call0(fn () -> Point { Point(struct { x = 7, y = "seven" }) });
    print(p.y);
    print("\n");
    let arr = call0(fn () -> [usize; 3] { [1, 2, 3] });
    p.x + arr[0] + arr[1] + arr[2]
}
"#,
        "main()",
    );
}

// --- adversarial batteries -------------------------------------------------
//
// Each battery below targets one class of correctness risk in the backend
// directly: overflow completeness, type-argument re-derivation, the
// dispatch loop, the trap-reason channel, dictionary-only type arguments,
// zero-width values, and instantiations passed as values.

/// Overflow completeness: every operation at every width, at and around
/// each boundary — including the cases where the 64-bit carrier itself
/// wraps (`u32::MAX * u32::MAX`, `2^32 * 2^32`) and the ones where a
/// naively-written CHECK would trap (`MIN * -1` in both operand orders,
/// `MIN / -1` at every signed width).
#[test]
fn the_overflow_battery_agrees_at_every_boundary() {
    const PROGRAM: &str = "// Overflow-check completeness. One fn per (op, width); boundary values
// supplied from the entry expression. MIN values derived in-body to avoid
// literal-range questions at the entry.
static add_u8 = fn(a: u8, b: u8) -> u8 { a + b };
static sub_u8 = fn(a: u8, b: u8) -> u8 { a - b };
static mul_u8 = fn(a: u8, b: u8) -> u8 { a * b };
static div_u8 = fn(a: u8, b: u8) -> u8 { a / b };
static neg_u8 = fn(a: u8) -> u8 { -a };

static add_i8 = fn(a: i8, b: i8) -> i8 { a + b };
static sub_i8 = fn(a: i8, b: i8) -> i8 { a - b };
static mul_i8 = fn(a: i8, b: i8) -> i8 { a * b };
static div_i8 = fn(a: i8, b: i8) -> i8 { a / b };
static neg_i8 = fn(a: i8) -> i8 { -a };
static i8_min = fn() -> i8 { (0 - 127) - 1 };
static i8_m1 = fn() -> i8 { 0 - 1 };

static add_u16 = fn(a: u16, b: u16) -> u16 { a + b };
static mul_u16 = fn(a: u16, b: u16) -> u16 { a * b };
static add_i16 = fn(a: i16, b: i16) -> i16 { a + b };
static i16_min = fn() -> i16 { (0 - 32767) - 1 };
static neg_i16 = fn(a: i16) -> i16 { -a };
static div_i16 = fn(a: i16, b: i16) -> i16 { a / b };
static mul_i16 = fn(a: i16, b: i16) -> i16 { a * b };

static add_u32 = fn(a: u32, b: u32) -> u32 { a + b };
static sub_u32 = fn(a: u32, b: u32) -> u32 { a - b };
static mul_u32 = fn(a: u32, b: u32) -> u32 { a * b };
static add_i32 = fn(a: i32, b: i32) -> i32 { a + b };
static sub_i32 = fn(a: i32, b: i32) -> i32 { a - b };
static mul_i32 = fn(a: i32, b: i32) -> i32 { a * b };
static div_i32 = fn(a: i32, b: i32) -> i32 { a / b };
static neg_i32 = fn(a: i32) -> i32 { -a };
static i32_min = fn() -> i32 { (0 - 2147483647) - 1 };
static i32_m1 = fn() -> i32 { 0 - 1 };

static add_u64 = fn(a: u64, b: u64) -> u64 { a + b };
static sub_u64 = fn(a: u64, b: u64) -> u64 { a - b };
static mul_u64 = fn(a: u64, b: u64) -> u64 { a * b };
static div_u64 = fn(a: u64, b: u64) -> u64 { a / b };
static neg_u64 = fn(a: u64) -> u64 { -a };

static add_i64 = fn(a: i64, b: i64) -> i64 { a + b };
static sub_i64 = fn(a: i64, b: i64) -> i64 { a - b };
static mul_i64 = fn(a: i64, b: i64) -> i64 { a * b };
static div_i64 = fn(a: i64, b: i64) -> i64 { a / b };
static neg_i64 = fn(a: i64) -> i64 { -a };
static i64_min = fn() -> i64 { (0 - 9223372036854775807) - 1 };
static i64_m1 = fn() -> i64 { 0 - 1 };

static add_us = fn(a: usize, b: usize) -> usize { a + b };
static sub_us = fn(a: usize, b: usize) -> usize { a - b };
static mul_us = fn(a: usize, b: usize) -> usize { a * b };
static add_is = fn(a: isize, b: isize) -> isize { a + b };
static is_min = fn() -> isize { (0 - 9223372036854775807) - 1 };
static mul_is = fn(a: isize, b: isize) -> isize { a * b };

// signedness of comparisons
static lt_u64 = fn(a: u64, b: u64) -> bool { a < b };
static lt_i64 = fn(a: i64, b: i64) -> bool { a < b };
static ge_u8 = fn(a: u8, b: u8) -> bool { a >= b };
static lt_i8 = fn(a: i8, b: i8) -> bool { a < b };
";
    const CASES: &[&str] = &[
        "add_u8(255, 1)",
        "add_u8(254, 1)",
        "sub_u8(0, 1)",
        "sub_u8(1, 1)",
        "mul_u8(16, 16)",
        "mul_u8(255, 255)",
        "mul_u8(15, 17)",
        "div_u8(7, 0)",
        "div_u8(255, 1)",
        "neg_u8(1)",
        "neg_u8(0)",
        "add_i8(127, 1)",
        "add_i8(126, 1)",
        "sub_i8(i8_min(), 1)",
        "sub_i8(0, 127)",
        "mul_i8(i8_min(), i8_m1())",
        "mul_i8(i8_m1(), i8_min())",
        "mul_i8(100, 2)",
        "div_i8(i8_min(), i8_m1())",
        "div_i8(i8_min(), 1)",
        "neg_i8(i8_min())",
        "neg_i8(127)",
        "add_u16(65535, 1)",
        "mul_u16(256, 256)",
        "mul_u16(255, 257)",
        "add_i16(32767, 1)",
        "neg_i16(i16_min())",
        "div_i16(i16_min(), 0 - 1)",
        "mul_i16(i16_min(), 0 - 1)",
        "add_u32(4294967295, 1)",
        "add_u32(4294967294, 1)",
        "sub_u32(0, 1)",
        "mul_u32(4294967295, 4294967295)",
        "mul_u32(65536, 65536)",
        "mul_u32(65535, 65537)",
        "add_i32(2147483647, 1)",
        "sub_i32(i32_min(), 1)",
        "mul_i32(i32_min(), i32_m1())",
        "mul_i32(46341, 46341)",
        "div_i32(i32_min(), i32_m1())",
        "div_i32(i32_min(), 1)",
        "neg_i32(i32_min())",
        "neg_i32(2147483647)",
        "add_u64(18446744073709551615, 1)",
        "add_u64(18446744073709551614, 1)",
        "sub_u64(0, 1)",
        "sub_u64(18446744073709551615, 18446744073709551615)",
        "mul_u64(4294967296, 4294967296)",
        "mul_u64(18446744073709551615, 2)",
        "mul_u64(18446744073709551615, 1)",
        "mul_u64(0, 18446744073709551615)",
        "mul_u64(2, 9223372036854775807)",
        "mul_u64(2, 9223372036854775808)",
        "div_u64(1, 0)",
        "div_u64(18446744073709551615, 3)",
        "neg_u64(1)",
        "add_i64(9223372036854775806, 1)",
        "add_i64(9223372036854775807, 1)",
        "add_i64(i64_min(), i64_m1())",
        "sub_i64(i64_min(), 1)",
        "sub_i64(0, 9223372036854775807)",
        "mul_i64(i64_min(), i64_m1())",
        "mul_i64(i64_m1(), i64_min())",
        "mul_i64(3037000500, 3037000500)",
        "mul_i64(3037000499, 3037000499)",
        "mul_i64(2147483648, 4294967296)",
        "mul_i64(i64_m1(), 9223372036854775807)",
        "div_i64(i64_min(), i64_m1())",
        "div_i64(i64_min(), 1)",
        "div_i64(i64_min(), 2)",
        "div_i64(7, 0)",
        "neg_i64(i64_min())",
        "neg_i64(9223372036854775807)",
        "add_us(18446744073709551615, 1)",
        "sub_us(0, 1)",
        "mul_us(4294967296, 4294967296)",
        "add_is(is_min(), 0 - 1)",
        "mul_is(is_min(), 0 - 1)",
        "lt_u64(9223372036854775808, 1)",
        "lt_i64(0 - 9223372036854775808, 1)",
        "ge_u8(255, 1)",
        "lt_i8(0 - 1, 1)",
    ];
    check_many(PROGRAM, CASES);
}

/// Type-argument re-derivation under pressure: nested generics,
/// const and type arguments interleaved on one binder, a type argument
/// taught through a chain of generics, same-SHAPED nominal types kept
/// apart, enum-vs-variant unification in both spellings, a type argument
/// reachable only through an array element, and a named function value
/// through a higher-order generic.
#[test]
fn type_argument_rederivation_under_pressure() {
    const PROGRAM: &str = "// Adversarial type-argument re-derivation.
type Pair = struct::<T> { a: T, b: T };
type Option = enum::<T> { Some(T), None };

// nested generics: Pair<Pair<u8>>
static mk = fn::<T>(a: T, b: T) -> Pair::<T> { Pair::<T>(struct { a, b }) };
static nested = fn(v: u8) -> u8 {
    let inner = mk(v, v);
    let outer = mk(inner, inner);
    outer.b.a
};

// const args and type args interleaved on one binder
static rep = fn::<T, const N: usize>(x: T) -> [T; N] { [x; N] };
static interleaved = fn() -> u16 {
    let xs = rep::<u16, 4>(7);
    xs[3] + xs[0]
};

// generic forwarding through a second generic (T teaches through a chain)
static idg = fn::<T>(x: T) -> T { x };
static chain = fn::<T>(x: T) -> T { idg(x) };
static chained = fn() -> str { chain(\"deep\") };

// same-shaped NOMINAL types through one generic: distinct decls must stay
// distinct (expect duplicate-but-correct instances, never a merge that
// changes behavior).
type Meters = struct { v: usize };
type Feet = struct { v: usize };
static getv = fn::<T>(x: T) -> T { x };
static shapes = fn() -> usize {
    let m = getv(Meters(struct { v = 3 }));
    let f = getv(Feet(struct { v = 4 }));
    let r = getv(struct { v = 5 });
    m.v + f.v + r.v
};

// enum/variant unification: declared Option::<T> vs a concrete variant and
// a concrete enum, T bound through both spellings.
static unwrap_or = fn::<T>(o: Option::<T>, d: T) -> T {
    match o {
        ::Some(x) => x,
        ::None => d,
    }
};
static via_variant = fn() -> usize { unwrap_or(Option::<usize>::Some(41), 1) };
static via_enum = fn(f: bool) -> usize {
    let mut o = Option::<usize>::None;
    if f { o = Option::<usize>::Some(10); };
    unwrap_or(o, 32)
};

// T only reachable through an ARRAY argument's element
static head2 = fn::<T>(xs: [T; 2]) -> T { xs[0] };
static arr_elem = fn() -> str { head2([\"x\", \"y\"]) };

// a generic fn VALUE passed to a higher-order generic and called inside
static apply = fn::<T>(f: fn(T) -> T, x: T) -> T { f(x) };
static double_u8 = fn(x: u8) -> u8 { x + x };
static ho = fn() -> u8 { apply(double_u8, 21) };
";
    check_many(
        PROGRAM,
        &[
            "nested(9)",
            "interleaved()",
            "chained()",
            "shapes()",
            "via_variant()",
            "via_enum(true)",
            "via_enum(false)",
            "arr_elem()",
            "ho()",
        ],
    );
}

/// Dispatch-loop adversaries: a `match` as the loop header driving
/// `continue`/value-`break`/`return`, nested loops whose inner breaks must
/// not leave the outer one, a `return` from three nests deep past two
/// value-carrying breaks, and a loop that traps mid-iteration after
/// printing.
#[test]
fn dispatch_loop_adversaries() {
    const PROGRAM: &str = "// Dispatch-loop adversaries — nested loops, break/continue/return
// interleaved, match in loop headers, value-carrying breaks across nests.
type Cmd = enum { Go, Skip, Stop(usize), Restart };

static next_cmd = fn(i: usize) -> Cmd {
    if i == 7 { Cmd::Stop(i * 10) }
    else if (i / 3) * 3 == i { Cmd::Skip }
    else if i == 5 { Cmd::Restart }
    else { Cmd::Go }
};

// match IS the loop header; continue + value-break + return interleave.
static drive = fn(limit: usize) -> usize {
    let mut i = 0;
    let mut acc = 0;
    let r = loop {
        i = i + 1;
        if i > limit { break 999; };
        match next_cmd(i) {
            ::Skip => { continue; },
            ::Stop(code) => { break code; },
            ::Restart => {
                acc = 0;
                continue;
            },
            ::Go => {},
        };
        acc = acc + i;
        if acc > 100 { return acc; };
    };
    r + acc
};

// nested loops: inner break must not leave the outer; outer carries a value
// computed by inner loops.
static grid = fn(n: usize) -> usize {
    let mut row = 0;
    let mut total = 0;
    loop {
        if row == n { break; };
        let mut col = 0;
        let rowsum = loop {
            if col == n { break col * row; };
            if col == row { col = col + 1; continue; };
            total = total + 1;
            col = col + 1;
        };
        total = total + rowsum;
        row = row + 1;
    };
    total
};

// return from the innermost of three nests, past two value-carrying breaks
static deep_return = fn(x: usize) -> usize {
    let a = loop {
        let b = loop {
            loop {
                if x > 5 { return x * 100; };
                break;
            };
            break x + 1;
        };
        break b + 1;
    };
    a
};

// a loop whose scrutinee computation can trap mid-iteration
static trap_mid = fn(n: usize) -> usize {
    let mut i = 0;
    let mut acc = 0;
    loop {
        if i == n { break acc; };
        print(\"step\\n\");
        acc = acc + 10 / (2 - i);
        i = i + 1;
    }
};
";
    check_many(
        PROGRAM,
        &[
            "drive(6)",
            "drive(20)",
            "grid(3)",
            "grid(0)",
            "deep_return(4)",
            "deep_return(9)",
            "trap_mid(3)",
            "next_cmd(7)",
        ],
    );
}

/// Does the trap-reason channel ever lie? A `u8` add nested inside
/// successful `usize` adds must report the `u8` entry; two checks in one
/// statement must report the one that fired; a runtime panic message
/// under recursion must publish the DEEPEST call's message; per-length
/// bounds entries must stay distinct.
#[test]
fn the_trap_reason_channel_never_lies() {
    const PROGRAM: &str = "// Does the trap-reason channel ever lie?
static tiny = fn(a: u8, b: u8) -> u8 { a + b };
static wide = fn(a: usize, b: usize) -> usize { a + b };

// outer usize adds succeed, inner u8 add traps: the recorded trap must be
// the `+` on `u8` entry, not the usize one.
static layered = fn() -> usize {
    let x = wide(1, 2);
    let y = tiny(250, 10);
    wide(x, 1)
};

// two checks in one statement: first op fine, second traps
static second_of_two = fn(a: usize) -> usize { (a + 1) / (a - a) };

// runtime-computed panic message under recursion: the message set by the
// DEEPEST call is the one that must be published.
static descend = fn(n: usize, m: str) -> usize {
    if n == 0 { panic(m); };
    descend(n - 1, \"inner message\")
};

// literal panic vs runtime panic
static lit = fn() -> usize { panic(\"exact literal\"); };

// bounds message: runtime index (prefix); distinct lengths, distinct entries
static idx3 = fn(xs: [usize; 3], i: usize) -> usize { xs[i] };
static idx2 = fn(xs: [u8; 2], i: usize) -> u8 { xs[i] };
static run_idx = fn(i: usize) -> u8 {
    let a = idx3([1, 2, 3], 0);
    print(\"first index fine\\n\");
    idx2([9, 8], i)
};
";
    check_many(
        PROGRAM,
        &[
            "layered()",
            "second_of_two(3)",
            "descend(2, \"outer message\")",
            "descend(0, \"outer message\")",
            "lit()",
            "run_idx(0)",
            "run_idx(5)",
        ],
    );
}

/// Dictionaries where the type argument is reachable ONLY through them:
/// `T` in no parameter and no return position, `T` known only from
/// a dictionary member's return type, and a dictionary forwarded through
/// a middleman generic.
#[test]
fn dictionary_only_type_arguments() {
    const PROGRAM: &str = "// Dictionaries — Self only reachable through the dict, not the params.
trait Named = requires {
    name: fn() -> str;
};
trait Zero = requires {
    zero: fn() -> Self;
    score: fn(Self) -> usize;
};

type Meters = struct { v: usize } with {
    impl Named { name = fn() -> str { \"meters\" }; }
    impl Zero {
        zero = fn() -> Self { Meters(struct { v = 0 }) };
        score = fn(x: Self) -> usize { x.v + 1 };
    }
};
type Feet = struct { v: usize } with {
    impl Named { name = fn() -> str { \"feet\" }; }
    impl Zero {
        zero = fn() -> Self { Feet(struct { v = 10 }) };
        score = fn(x: Self) -> usize { x.v + 2 };
    }
};

// T appears in NO param and NO return: only the dictionary knows it.
static noself = fn::<T: Named>() -> str { Named::<Self = T>::name() };
static both = fn() -> () {
    print(noself::<Meters>());
    print(\"/\");
    print(noself::<Feet>());
};

// T reachable only through the RETURN position of a dict member call:
// let x: T = Zero::<Self = T>::zero() — the local needs T's layout.
static zscore = fn::<T: Zero>() -> usize {
    let x = Zero::<Self = T>::zero();
    Zero::<Self = T>::score(x)
};
static zboth = fn() -> usize { zscore::<Meters>() + zscore::<Feet>() };

// dictionary forwarded through a generic middleman
static via = fn::<T: Named>() -> str { noself::<T>() };
static forwarded = fn() -> str { via::<Feet>() };
";
    check_many(PROGRAM, &["both()", "zboth()", "forwarded()"]);
}

/// Zero-width values and structural equality.
#[test]
fn zero_width_values_and_structural_equality() {
    const PROGRAM: &str = "type Empty = struct {};
static unitf = fn(e: Empty, n: usize) -> () { print(\"u\\n\") };
static mixed = fn() -> usize {
    let e = Empty(struct {});
    unitf(e, 3);
    7
};
static eqs = fn(a: str, b: str) -> bool { a == b };
static eqrec = fn(n: usize) -> bool {
    struct { s = \"hi\", n = n } == struct { s = \"hi\", n = 4 }
};
static nerec = fn(n: usize) -> bool {
    struct { s = \"hi\", n = n } != struct { s = \"ho\", n = n }
};
static eqarr = fn(x: u8) -> bool { [x, 2] == [1, 2] };
static eqempty = fn() -> bool {
    let e = Empty(struct {});
    e == Empty(struct {})
};
";
    check_many(
        PROGRAM,
        &[
            "mixed()",
            "eqs(\"a\", \"a\")",
            "eqs(\"a\", \"b\")",
            "eqrec(4)",
            "eqrec(5)",
            "nerec(1)",
            "eqarr(1)",
            "eqarr(3)",
            "eqempty()",
        ],
    );
}

/// Instantiations passed as values: `square::<7>` and `square::<9>`
/// handed to a higher-order function must stay two instances.
#[test]
fn instantiations_passed_as_values() {
    check(
        "static square = const fn::<const N: usize>() -> usize { N * N };
static app0 = fn(f: fn() -> usize) -> usize { f() };
static go = fn() -> usize { app0(square::<7>) + app0(square::<9>) };
",
        "go()",
    );
}

/// G24: a name is read where it stands, before a later operand writes it.
#[test]
fn operands_are_read_left_to_right() {
    const PROGRAM: &str = r#"
static pack = fn(a: usize, b: usize) -> usize { a * 10 + b };
static binop = fn() -> usize {
    let mut x: usize = 1;
    x + { x = 5; 1 }
};
static call = fn() -> usize {
    let mut x: usize = 1;
    pack(x, { x = 5; 2 })
};
static array = fn() -> usize {
    let mut x: usize = 1;
    let arr = [x, { x = 5; 2 }];
    arr[0] * 10 + arr[1]
};
"#;
    check_many(PROGRAM, &["binop()", "call()", "array()"]);
}

#[test]
fn nested_patterns_dispatch_at_every_depth() {
    check(
        r#"
type S = enum { A(usize), B(usize, usize) };
type T = enum { Wrap(S), Arr([usize; 2]), Ch(char), Nil };
static owned = fn (t: T) -> usize {
    match t {
        ::Wrap(::A(0)) => 100,
        ::Wrap(::A(n)) => n,
        ::Wrap(::B(x, y)) => x + y,
        ::Arr([a, 0]) => a,
        ::Arr([_, b]) => b,
        ::Ch('x') => 10,
        ::Ch(_) => 11,
        ::Nil => 0,
    }
};
static main = fn () -> usize {
    owned(T::Wrap(S::A(0))) + owned(T::Wrap(S::A(7))) + owned(T::Wrap(S::B(1, 2)))
        + owned(T::Arr([9, 0])) + owned(T::Arr([9, 1])) + owned(T::Ch('x'))
        + owned(T::Ch('y')) + owned(T::Nil)
}
"#,
        "main()",
    );
}

// --- safe borrows: frame slots on the shadow stack -------------------------

#[test]
fn a_runtime_index_through_a_borrow_reads_writes_and_traps() {
    const PROGRAM: &str = r#"
static set = fn::<@a>(r: [usize; 4].&mut::<@a>, i: usize, v: usize) -> () {
    r.*[i] = v;
};
static get = fn::<@a>(r: [usize; 4].&::<@a>, i: usize) -> usize { r.*[i] };
static go = fn(i: usize) -> usize {
    let mut a: [usize; 4] = [1, 2, 3, 4];
    set(a.&mut, i, 40);
    get(a.&, i) + a[0] + a[3]
};
static elem = fn(i: usize) -> usize {
    let mut a: [usize; 3] = [7, 8, 9];
    let e = a[i].&mut;
    e.* = e.* + 1;
    a[0] + a[1] + a[2]
};
"#;
    for entry in ["go(1)", "go(3)", "go(4)", "elem(2)", "elem(3)"] {
        check(PROGRAM, entry);
    }
}

#[test]
fn borrowed_frames_nest_under_recursion_and_unwind_on_return() {
    // Every level borrows its own local; a frame that was not popped, or
    // two levels sharing a slot, would change the sum.
    check(
        r#"
static add_to = fn::<@a>(r: usize.&mut::<@a>, v: usize) -> () { r.* = r.* + v; };
static walk = fn(n: usize) -> usize {
    let mut here: usize = n;
    add_to(here.&mut, 1);
    if n == 0 { here } else { here + walk(n - 1) }
};
static go = fn() -> usize { walk(30) + walk(5) };
"#,
        "go()",
    );
}

#[test]
fn the_shadow_stack_grows_memory_past_its_first_page() {
    // 300 frames of a 64-slot array: well past one 64KiB page.
    check(
        r#"
static first = fn::<@a>(r: [u64; 64].&::<@a>) -> u64 { r.*[63] };
static deep = fn(n: u64) -> u64 {
    let big: [u64; 64] = [n; 64];
    let mine = first(big.&);
    if n == 0 { mine } else { mine + deep(n - 1) }
};
"#,
        "deep(300)",
    );
}

#[test]
fn a_borrowed_parameter_and_a_returned_borrow_point_into_the_callers_frame() {
    check(
        r#"
static pick = fn::<@a>(x: struct { a: usize, b: usize }.&::<@a>) -> usize.&::<@a> { x.*.b.& };
static bump_param = fn(n: usize) -> usize {
    let r = n.&;
    r.* + n
};
static go = fn() -> usize {
    let s = struct { a = 1, b = 2 };
    let b = pick(s.&);
    b.* * 100 + bump_param(21)
};
"#,
        "go()",
    );
}

#[test]
fn writes_through_a_borrow_land_in_the_borrowed_field() {
    check(
        r#"
type P = struct { x: usize, y: usize };
static shift = fn::<@a>(p: P.&mut::<@a>) -> () {
    p.*.x = p.*.x + 10;
    p.*.y = p.*.y * 2;
};
static make = fn() -> P { P(struct { x = 1, y = 2 }) };
static go = fn() -> usize {
    let mut p = make();
    shift(p.&mut);
    shift(p.&mut);
    let mut total: usize = 0;
    let mut i: usize = 0;
    loop {
        if i == 3 { break; }
        let r = total.&mut;
        r.* = r.* + p.x;
        i = i + 1;
    };
    total + p.y
};
"#,
        "go()",
    );
}

#[test]
fn a_borrowed_str_prints_through_the_borrow() {
    check(
        r#"
static say = fn::<@a>(s: str.&::<@a>) -> () { print(s.*); };
static main = fn() -> () {
    let s = "through a borrow\n";
    say(s.&);
    let pair = struct { left = "l\n", right = "r\n" };
    say(pair.right.&);
};
"#,
        "main()",
    );
}

#[test]
fn a_borrowed_static_reads_its_baked_value_from_the_module_data() {
    const PROGRAM: &str = r#"
static TABLE: [usize; 4] = [10, 20, 30, 40];
static GREETING = "hello from a static\n";
static PAIR: struct { left: usize, right: str } = struct { left = 3, right = "right\n" };
static at = fn::<@a>(t: [usize; 4].&::<@a>, i: usize) -> usize { t.*[i] };
static say = fn::<@a>(s: str.&::<@a>) -> () { print(s.*); };
static go = fn(i: usize) -> usize {
    say(GREETING.&);
    say(PAIR.right.&);
    let third = TABLE[2].&;
    at(TABLE.&, i) + third.* + PAIR.left.&.*
};
"#;
    for entry in ["go(0)", "go(3)", "go(4)"] {
        check(PROGRAM, entry);
    }
}

#[test]
fn a_borrowed_temporary_gets_a_frame_slot() {
    const PROGRAM: &str = r#"
static get = fn::<@a>(r: i64.&::<@a>) -> i64 { r.* };
static bump = fn::<@a>(r: i64.&mut::<@a>) -> i64 { r.* = r.* + 1; r.* };
static mk = fn () -> i64 { 7 };
static go = fn () -> i64 { get(mk().&) * 10 + bump(mk().&mut) };
"#;
    check(PROGRAM, "go()");
}

/// The backend checks no aliasing at runtime: a borrow the loan checker
/// refused must trap where it was refused, before the conflicting access
/// runs, exactly as under the interpreter.
#[test]
fn a_loan_refusal_traps_before_the_conflicting_access() {
    const PROGRAM: &str = r#"
static go = fn () -> usize {
    let mut a: usize = 1;
    let m = a.&mut;
    print("before\n");
    a = 5;
    m.* = 2;
    print("after\n");
    a
};
"#;
    check(PROGRAM, "go()");
    assert_eq!(
        trap_kind(PROGRAM, "go()"),
        codegen_wasm::TrapKind::Diagnostic
    );
}

/// Every `a[i]` borrows its array, so a runtime index into one of any
/// length is address arithmetic.
#[test]
fn a_runtime_index_reaches_any_array_length() {
    check(
        r#"
static main = fn () -> usize {
    let mut a: [usize; 2000] = [0; 2000];
    let mut i: usize = 0;
    loop {
        if i == 2000 { break; }
        a[i] = i * 3;
        i = i + 1;
    }
    a[1999] + a[i - 1000]
}
"#,
        "main()",
    );
}

// --- raw pointers: the same addresses, unchecked --------------------------

#[test]
fn element_arithmetic_walks_an_array_both_ways() {
    // `add` and `offset` count elements, so the stride is the element's
    // size: 4 bytes for `usize`, 12 for the record.
    check(
        r#"
type P = struct { x: usize, y: usize, z: usize };
static sum = fn(p: usize.&raw, n: usize) -> usize {
    let mut total = 0;
    let mut i = 0;
    loop {
        if i == n { break total; }
        total = total + unsafe { add(p, i).* };
        i = i + 1;
    }
};
static go = fn() -> usize {
    let mut a: [usize; 5] = [1, 2, 3, 4, 5];
    let last = unsafe { add(a.&raw.cast::<usize>(), 4) };
    let back = unsafe { offset(last, -2) };
    unsafe { back.* = 30; }
    let mut ps: [P; 3] = [P(struct { x = 1, y = 2, z = 3 }); 3];
    let q = unsafe { add(ps.&raw.cast::<P>(), 2) };
    unsafe { q.*.y = 20; }
    let qy = unsafe { q.*.y.&raw };
    unsafe { qy.* = qy.* + 1; }
    sum(a.&raw.cast::<usize>(), 5) * 100 + ps[2].y + ps[1].y
};
"#,
        "go()",
    );
}

#[test]
fn copy_is_a_memmove_in_both_directions() {
    check_many(
        r#"
type R = struct { a: usize, b: bool };
static go = fn(up: bool) -> usize {
    let mut a: [usize; 6] = [1, 2, 3, 4, 5, 6];
    let base = a.&raw.cast::<usize>();
    unsafe {
        if up {
            copy(base, add(base, 2), 4);
        } else {
            copy(add(base, 2), base, 4);
        }
    }
    a[0] * 100000 + a[1] * 10000 + a[2] * 1000 + a[3] * 100 + a[4] * 10 + a[5]
};
static records = fn() -> usize {
    let src: [R; 2] = [R(struct { a = 7, b = true }), R(struct { a = 8, b = false })];
    let mut dst: [R; 2] = [R(struct { a = 0, b = false }); 2];
    unsafe { copy(src.&raw.cast::<R>(), dst.&raw.cast::<R>(), 2); }
    let flags = if dst[0].b { if dst[1].b { 0 } else { 1000 } } else { 0 };
    flags + dst[0].a * 10 + dst[1].a
};
"#,
        &["go(true)", "go(false)", "records()"],
    );
}

#[test]
fn exposed_addresses_round_trip() {
    // An address and a pointer are the same slot, so `expose` and
    // `from_addr` are copies, and `with_addr` changes nothing at run time.
    check_many(
        r#"
static round_trip = fn() -> usize {
    let mut a: [usize; 3] = [1, 2, 3];
    let addr = a[2].&raw.expose();
    let p: usize.&raw = unsafe { from_addr(addr) };
    unsafe { p.* = 30; }
    let q = unsafe { a.&raw.cast::<usize>().with_addr(p) };
    unsafe { q.* + a[0] }
};
static distinct = fn() -> bool {
    let mut a: [usize; 2] = [1, 2];
    let first = a[0].&raw.expose();
    if first == a[0].&raw.expose() { first != a[1].&raw.expose() } else { false }
};
"#,
        &["round_trip()", "distinct()"],
    );
}

#[test]
fn pointer_equality_keeps_what_m03_promises() {
    // Same place equal, distinct live places of nonzero size unequal, and
    // one past the end of an array compares by index within that array.
    // The rest (one past the end against anything outside its array, e.g.
    // the next row, zero-size places, dead allocations, `dangling()`) is
    // unspecified, so it is not pinned here.
    check(
        r#"
static S: [usize; 2] = [1, 2];
static go = fn() -> usize {
    let mut a: [usize; 3] = [0; 3];
    let p = a[1].&raw;
    let mut score = 0;
    if p == unsafe { add(a[0].&raw, 1) } { score = score + 1; }
    if p != a[2].&raw { score = score + 10; }
    let end = unsafe { add(a[0].&raw, 3) };
    if end == unsafe { add(a[2].&raw, 1) } { score = score + 100; }
    if end != a[2].&raw { score = score + 1000; }
    if S[1].&raw == unsafe { add(S[0].&raw, 1) } { score = score + 10000; }
    score + unsafe { S[1].&raw.* }
};
"#,
        "go()",
    );
}

#[test]
fn a_zero_length_copy_is_defined_through_any_pointer() {
    // `memory.copy` traps on an address past the memory even for zero
    // bytes; the language defines these.
    check(
        r#"
static go = fn() -> usize {
    let mut a: [usize; 2] = [1, 2];
    let far = unsafe { add(a[0].&raw, 100000000) };
    unsafe {
        copy(far, a[0].&raw, 0);
        copy(a[0].&raw, far, 0);
        copy(dangling::<usize>(), a[1].&raw, 0);
    }
    a[0] + a[1]
};
"#,
        "go()",
    );
}

#[test]
fn pointers_cross_calls_and_live_in_records() {
    // A pointer to a parameter, one stored in a record and followed from
    // the callee, and one minted through a deref (`p.*.f.&raw`).
    check(
        r#"
type Cursor = struct { at: usize.&raw, step: usize };
static bump = fn(c: Cursor) -> () {
    unsafe { c.at.* = c.at.* + c.step; }
};
static twice = fn(n: usize) -> usize {
    let p = n.&raw;
    unsafe { p.* + p.* }
};
static go = fn() -> usize {
    let mut r: struct { a: usize, b: usize } = struct { a = 1, b = 2 };
    let whole = r.&raw;
    let b = unsafe { whole.*.b.&raw };
    bump(Cursor(struct { at = b, step = 5 }));
    bump(Cursor(struct { at = r.a.&raw, step = 40 }));
    r.a * 100 + r.b + twice(21)
};
"#,
        "go()",
    );
}

// --- `shared mut` fields: statics that change -------------------------------

#[test]
fn a_shared_mut_field_of_a_static_is_written_through_a_raw_pointer() {
    // The static is read whole, by field and through a borrow after the
    // writes, so a compiled read that baked the initial value in would
    // disagree with the interpreter.
    check(
        r#"
type Counter = struct { shared mut hits: usize, step: usize };
static C = Counter(struct { hits = 0, step = 3 });
static bump = fn() -> () {
    let p = C.hits.&raw;
    unsafe { p.* = p.* + C.step; }
};
static go = fn() -> usize {
    bump();
    bump();
    let whole = C;
    let r = C.&;
    whole.hits * 100 + C.hits * 10 + r.*.hits / 3
};
"#,
        "go()",
    );
}

#[test]
fn a_shared_mut_field_nested_in_a_static_is_written_through_its_container() {
    // The field sits inside an array inside the static, and the pointer is
    // minted from the whole static: the write enters the field below it.
    check(
        r#"
type Cell = struct { shared mut value: usize };
type Table = struct { cells: [Cell; 3], name: usize };
static T = Table(struct { cells = [Cell(struct { value = 1 }); 3], name = 7 });
static go = fn() -> usize {
    let whole = T.&raw;
    unsafe {
        whole.*.cells[1].value = 20;
        let last = whole.*.cells[2].value.&raw;
        last.* = 300;
    }
    T.cells[0].value + T.cells[1].value + T.cells[2].value + T.name * 1000
};
"#,
        "go()",
    );
}

#[test]
fn a_shared_mut_field_through_a_generic_a_nested_type_and_a_payload() {
    // Each way a static can hold the field makes compiled code read it
    // from its place: both statics are written, then read.
    check(
        r#"
type Cell = struct::<T> { shared mut value: T };
type Pair = struct { left: Cell::<usize>, right: usize };
type Slot = enum { Empty, Full(Pair) };
static P = Pair(struct { left = Cell::<usize>(struct { value = 1 }), right = 2 });
static S = Slot::Full(Pair(struct { left = Cell::<usize>(struct { value = 3 }), right = 4 }));
static go = fn() -> usize {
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
        "go()",
    );
}

#[test]
fn a_static_built_from_a_shared_mut_static_keeps_its_initial_value() {
    // `D` is computed at compile time from `C`'s initial value; the
    // interpreter, forcing it after the write, must agree.
    check(
        r#"
type Counter = struct { shared mut hits: usize };
static C = Counter(struct { hits = 1 });
static D = C.hits * 10;
static go = fn() -> usize {
    let p = C.hits.&raw;
    unsafe { p.* = 5; }
    D + C.hits * 100
};
"#,
        "go()",
    );
}

#[test]
fn a_static_of_a_type_holding_itself_twice_is_refused_quickly() {
    // `holds_shared_mut` meets `E` again inside `E`, twice per level; it
    // must stop at once rather than branch, so layout's refusal is reached.
    let message = harness::refusal(
        r#"
type E = enum { Leaf, Node(E, E) };
static S = E::Leaf;
static go = fn() -> usize {
    match S {
        E::Leaf => 1,
        E::Node(_, _) => 2,
    }
};
"#,
        "go()",
    );
    assert!(message.contains("a recursive type"), "{message}");
}

#[test]
fn a_deeply_nested_type_is_not_a_recursive_one() {
    let depth = 100;
    let mut source = String::from("type T0 = struct { x: u8 };\n");
    let mut value = "T0(struct { x = 7 })".to_owned();
    for i in 1..depth {
        source += &format!("type T{i} = struct {{ x: T{} }};\n", i - 1);
        value = format!("T{i}(struct {{ x = {value} }})");
    }
    let read = ".x".repeat(depth);
    source += &format!("static go = fn() -> u8 {{ let v = {value}; let b = v.&; b.*{read} }};");
    check_results(&source, &[("go()", "7")]);
}

#[test]
fn a_shared_mut_field_under_a_generic_nested_in_itself() {
    // A `shared mut` field is found under a generic declaration nested in
    // itself with other args.
    check(
        r#"
type Cell = struct::<T> { shared mut value: T };
type W = struct::<T> { inner: T };
static S = W::<W::<Cell::<usize>>>(struct {
    inner = W::<Cell::<usize>>(struct { inner = Cell::<usize>(struct { value = 1 }) }),
});
static go = fn() -> usize {
    let p = S.inner.inner.value.&raw;
    unsafe { p.* = 9; }
    S.inner.inner.value
};
"#,
        "go()",
    );
}

// --- memory in the target's byte layout (#307) ----------------------------

#[test]
fn wasi_fd_write_reads_ordered_iovecs_from_memory() {
    // The host reads each iovec as WASI lays it out (a 4-byte `buf`, then a
    // 4-byte `buf_len`) and stores the 4-byte count, so the module's frame
    // has to hold them exactly there.
    check_results(
        r#"
type Iovec = struct(ordered) { buf: u8.&raw, buf_len: usize };
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static fd_write:
    unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> u16;

static go = fn() -> usize {
    let mut text: [u8; 3] = [104, 105, 10];
    let p = text.&raw.cast::<u8>();
    let mut iov: [Iovec; 2] = [
        Iovec(struct { buf = p, buf_len = 2 }),
        Iovec(struct { buf = unsafe { add(p, 2) }, buf_len = 1 }),
    ];
    let mut count: [usize; 1] = [0];
    let errno = unsafe { fd_write(1, iov.&raw.cast::<Iovec>(), 2, count.&raw.cast::<usize>()) };
    if errno == 0 { count[0] } else { 1000 }
};
"#,
        &[("go()", "3")],
    );
}

#[test]
fn narrow_signed_scalars_survive_memory() {
    check_results(
        r#"
static go = fn(i: usize) -> i8 {
    let mut bytes: [i8; 4] = [-1, -2, 127, -128];
    let p = bytes.&raw.cast::<i8>();
    unsafe { add(p, 1).* = -50; };
    unsafe { add(p, i).* }
};
"#,
        &[
            ("go(0)", "-1"),
            ("go(1)", "-50"),
            ("go(2)", "127"),
            ("go(3)", "-128"),
        ],
    );
}

/// A record of mixed widths, and an enum whose variants put different
/// types in one payload column.
const MIXED: &str = r#"
type Mix = struct { a: u8, b: i64, c: i16, d: bool, e: char };
type E = enum { A(u8), B(i64, i8), C(Mix), D };
static mix = fn(m: Mix) -> [i64; 5] {
    [m.a.into::<i64>(), m.b, m.c.into::<i64>(), if m.d { 1 } else { 0 }, if m.e == 'z' { 1 } else { 0 }]
};
static show = fn(e: E) -> [i64; 5] {
    match e {
        ::A(x) => [x.into::<i64>(), 0, 0, 0, 0],
        ::B(w, n) => [w, n.into::<i64>(), 0, 0, 0],
        ::C(m) => mix(m),
        ::D => [42, 0, 0, 0, 0],
    }
};
"#;

/// [`check_results`] of a program that uses [`MIXED`].
fn check_mixed(source: &str, cases: &[(&str, &str)]) {
    check_results(&[MIXED, source].concat(), cases);
}

#[test]
fn a_record_of_mixed_widths_survives_memory() {
    check_mixed(
        r#"
static go = fn() -> [i64; 5] {
    let mut m = Mix(struct { a = 200, b = -2, c = -300, d = true, e = 'z' });
    let p = m.&raw;
    unsafe { p.*.c = p.*.c - 1; };
    mix(m)
};
"#,
        &[("go()", "[200, -2, -301, 1, 1]")],
    );
}

#[test]
fn enum_payloads_are_written_through_borrows_in_memory() {
    check_mixed(
        r#"
static bump = fn::<@a>(e: E.&mut::<@a>) -> () {
    match e {
        ::A(x) => { x.* = x.* + 5; },
        ::B(w, n) => { w.* = w.* - 1; n.* = n.* + 100; },
        ::C(m) => { m.*.c = m.*.c - 1; m.*.a = 255; },
        ::D => {},
    }
};
static go = fn(i: usize) -> [i64; 5] {
    let mut es: [E; 4] = [
        E::A(1),
        E::B(1000, -128),
        E::C(Mix(struct { a = 9, b = 3, c = -7, d = false, e = 'z' })),
        E::D,
    ];
    bump(es[i].&mut);
    show(es[i])
};
"#,
        &[
            ("go(0)", "[6, 0, 0, 0, 0]"),
            ("go(1)", "[999, -28, 0, 0, 0]"),
            ("go(2)", "[255, 3, -8, 0, 1]"),
            ("go(3)", "[42, 0, 0, 0, 0]"),
        ],
    );
}

#[test]
fn a_borrowed_static_enum_is_baked_as_a_load_reads_it() {
    check_mixed(
        r#"
static T: [E; 4] = [
    E::A(250),
    E::B(-5, -3),
    E::C(Mix(struct { a = 1, b = -2, c = -300, d = true, e = 'z' })),
    E::D,
];
static go = fn(i: usize) -> [i64; 5] { let t = T.&; show(t.*[i]) };
"#,
        &[
            ("go(0)", "[250, 0, 0, 0, 0]"),
            ("go(1)", "[-5, -3, 0, 0, 0]"),
            ("go(2)", "[1, -2, -300, 1, 1]"),
            ("go(3)", "[42, 0, 0, 0, 0]"),
        ],
    );
}

#[test]
fn an_ordered_struct_is_written_through_a_raw_pointer() {
    check_results(
        r#"
type O = struct(ordered) { tag: u8, wide: u32, half: i16 };
static go = fn() -> [i64; 3] {
    let mut o = O(struct { tag = 200, wide = 4000000000, half = -2 });
    let q = o.&raw;
    unsafe { q.*.half = q.*.half - 1; q.*.wide = q.*.wide + 1; };
    [o.tag.into::<i64>(), o.wide.into::<i64>(), o.half.into::<i64>()]
};
"#,
        &[("go()", "[200, 4000000001, -3]")],
    );
}

#[test]
fn copy_moves_whole_records_of_mixed_widths() {
    check_mixed(
        r#"
static go = fn(i: usize) -> [i64; 5] {
    let mut ms: [Mix; 2] = [
        Mix(struct { a = 1, b = 2, c = 3, d = true, e = 'z' }),
        Mix(struct { a = 0, b = 0, c = 0, d = false, e = 'a' }),
    ];
    let p = ms.&raw.cast::<Mix>();
    unsafe { copy(p, add(p, 1), 1); };
    ms[1].c = -9;
    mix(ms[i])
};
"#,
        &[("go(0)", "[1, 2, 3, 1, 1]"), ("go(1)", "[1, 2, -9, 1, 1]")],
    );
}
