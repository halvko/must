//! Integer and `char` conversions: `x.into::<T>()` and `x.try_into::<T>()`.

use super::*;
use crate::{IntKind, Scalar};

#[test]
fn which_conversions_into_allows() {
    // Row: the receiver's type. A `+` column: `into` converts to it; `.`:
    // only `try_into` does.
    let all: Vec<Scalar> = IntKind::ALL
        .iter()
        .map(|kind| Scalar::Int(*kind))
        .chain([Scalar::Char])
        .collect();
    let mut table = String::from(" from ");
    for to in &all {
        table.push_str(&format!("{:>6}", to.display()));
    }
    table.push('\n');
    for from in &all {
        table.push_str(&format!("{:>5} ", from.display()));
        for to in &all {
            let mark = if from.converts_losslessly_to(*to) {
                "+"
            } else {
                "."
            };
            table.push_str(&format!("{mark:>6}"));
        }
        table.push('\n');
    }
    expect![[r#"
         from     i8   i16   i32   i64    u8   u16   u32   u64 usize isize  char
           i8      +     +     +     +     .     .     .     .     .     +     .
          i16      .     +     +     +     .     .     .     .     .     +     .
          i32      .     .     +     +     .     .     .     .     .     .     .
          i64      .     .     .     +     .     .     .     .     .     .     .
           u8      .     +     +     +     +     +     +     +     +     +     +
          u16      .     .     +     +     .     +     +     +     +     .     .
          u32      .     .     .     +     .     .     +     +     .     .     .
          u64      .     .     .     .     .     .     .     +     .     .     .
        usize      .     .     .     .     .     .     .     .     +     .     .
        isize      .     .     .     .     .     .     .     .     .     +     .
         char      .     .     +     +     .     .     +     +     .     .     +
    "#]]
    .assert_eq(&table);
}

#[test]
fn the_target_comes_from_the_turbofish_or_the_expected_type() {
    check_diagnostics(
        r#"
static spelled = fn(x: u8) -> u64 { x.into::<u64>() };
static expected = fn(x: u8) -> u64 { x.into() };
static added = fn(x: u8, y: u32) -> u32 { y + x.into() };
static fallible = fn(x: u64) -> Result::<u8, OutOfRange> { x.try_into() };
static to_char = fn(x: u32) -> Result::<char, OutOfRange> { x.try_into() };
static from_char = fn(c: char) -> u32 { c.into() };
"#,
        expect![""],
    );
}

#[test]
fn a_file_with_its_own_result_still_matches_and_unwraps_try_into() {
    // `try_into` answers the prelude's `Result` (M03): the file's own
    // `Result` shadows the name, so the prelude's can't be written here.
    check_diagnostics(
        r#"
type Result = enum { Fine, Broken };
static matched = fn(x: u64) -> u8 { match x.try_into::<u8>() { ::Ok(v) => v, ::Err(_) => 0 } };
static unwrapped = fn(x: u64) -> u8 { x.try_into::<u8>().unwrap() };
static named = fn(x: u64) -> Result { x.try_into::<u8>() };
"#,
        expect![[r#"
            241..259: type mismatch: expected `Result`, found `Result::<u8, OutOfRange>` (expected `Result` because of this return type at 229..238)
        "#]],
    );
}

#[test]
fn into_refuses_a_target_that_may_not_hold_the_value() {
    // Squiggled on the member and its turbofish, not the receiver.
    check_diagnostics(
        r#"
static narrow = fn(x: u64) -> u8 { x.into() };
static pointer = fn(x: usize) -> u64 { x.into::<u64>() };
static sign = fn(x: i8) -> u8 { x.into() };
static surrogates = fn(x: u16) -> char { x.into() };
"#,
        expect![[r#"
            38..42: not every `u64` fits in `u8`; use `try_into` and handle `Err`
            89..100: not every `usize` fits in `u64`; use `try_into` and handle `Err`
            140..144: not every `i8` fits in `u8`; use `try_into` and handle `Err`
            193..197: not every `u16` fits in `char`; use `try_into` and handle `Err`
        "#]],
    );
}

#[test]
fn a_conversion_target_must_be_an_integer_or_char() {
    check_diagnostics(
        r#"
static to_str = fn(x: u8) -> str { x.into() };
static try_bool = fn(x: u8) -> Result::<bool, OutOfRange> { x.try_into() };
"#,
        expect![[r#"
            38..42: cannot convert to `str`: conversions are between integer types and `char`
            110..118: cannot convert to `bool`: conversions are between integer types and `char`
        "#]],
    );
}

#[test]
fn an_undetermined_target_asks_for_the_turbofish() {
    check_diagnostics(
        r#"
static f = fn(x: u8) -> () { let y = x.into(); };
"#,
        expect![[r#"
            38..46: cannot infer the type parameter `T` of `into`; write `.into::<...>(...)` to specify it
        "#]],
    );
}

#[test]
fn conversions_are_members_of_integers_and_char_only() {
    check_diagnostics(
        r#"
static f = fn(b: bool) -> u8 { b.into() };
"#,
        expect![[r#"
            32..40: no field or member `into` on `bool`
        "#]],
    );
}

#[test]
fn the_prelude_out_of_range_is_an_empty_struct() {
    // MIR builds `OutOfRange` as the empty record without looking.
    let db = RootDatabase::default();
    let underlying = crate::type_underlying_for(&db, &crate::out_of_range(&db));
    assert!(
        matches!(&underlying, Some(crate::Ty::Record(record)) if record.fields.is_empty()),
        "{underlying:?}"
    );
}
