//! Integer and `char` conversions: `into` and `try_into`.

use super::*;

#[test]
fn conversions_evaluate_in_const_contexts() {
    check_const(
        r#"
static small: u8 = 200;
static wide: i64 = small.into();
static fits: Result::<u8, OutOfRange> = const { let n: u16 = 255; n.try_into() };
static too_big: Result::<u8, OutOfRange> = const { let n: u16 = 256; n.try_into() };
static negative: Result::<u32, OutOfRange> = const { let n: i8 = -1; n.try_into() };
static digit: u32 = '7'.into::<u32>() - '0'.into::<u32>();
static letter: Result::<char, OutOfRange> = const { let n: u32 = 97; n.try_into() };
static surrogate: Result::<char, OutOfRange> = const { let n: u32 = 55296; n.try_into() };
"#,
        expect![[r#"
            small = 200
            wide = 200
            fits = Result::Ok(255)
            too_big = Result::Err({})
            negative = Result::Err({})
            digit = 7
            letter = Result::Ok('a')
            surrogate = Result::Err({})
        "#]],
    );
}

#[test]
fn unwrap_panics_when_the_value_did_not_fit() {
    check_run(
        r#"
static narrow = fn (x: u64) -> u8 { x.try_into().unwrap() };
"#,
        "narrow(300)",
        expect![[r#"
            error[Panic]: called `unwrap` on an `Err`
        "#]],
    );
}

#[test]
fn a_refused_conversion_traps_with_the_checkers_message() {
    check_run(
        r#"
static narrow = fn (x: u64) -> u8 { print("before;"); x.into() };
"#,
        "narrow(3)",
        expect![[r#"
            output: "before;"
            error[Trap]: not every `u64` fits in `u8`; use `try_into` and handle `Err`
        "#]],
    );
}

#[test]
fn a_mistyped_try_into_traps_as_a_mismatch_not_as_a_refused_into() {
    // The call's recorded type is the expected `u8`, not `Conversion`: the
    // lowering must not read it as an `into`, which would convert a value
    // that fits and trap with the refused-`into` message on one that does
    // not.
    let program = r#"
static narrow = fn (x: u64) -> u8 { x.try_into::<u8>() };
"#;
    for input in ["narrow(3)", "narrow(300)"] {
        check_run(
            program,
            input,
            expect![[r#"
                error[Trap]: type mismatch: expected `u8`, found `Result::<u8, OutOfRange>`
            "#]],
        );
    }
}
