//! `export` items: functions the host calls by name.

use super::*;

#[test]
fn an_export_item_is_an_ordinary_function_value() {
    // The host calls it by its export name; this side calls it like any
    // other item.
    check_diagnostics(
        r#"
unsafe export("_start") static start = fn () -> () { helper(); };
static helper = fn () -> () {};
static again = fn () -> () { start(); };
"#,
        expect![""],
    );
}

#[test]
fn one_host_name_exported_twice_is_an_error_at_both() {
    check_diagnostics(
        r#"
unsafe export("_start") static start = fn () -> () {};
unsafe export("_start") static begin = fn () -> () {};
unsafe export("other") static other = fn () -> () {};
"#,
        expect![[r#"
            32..37: `_start` is also exported by `begin`: the host finds one item under each export name (also exported here at 87..92)
            87..92: `_start` is also exported by `start`: the host finds one item under each export name (also exported here at 32..37)
        "#]],
    );
}

#[test]
fn an_export_item_must_be_a_function() {
    check_diagnostics(
        r#"
unsafe export("answer") static answer: u32 = 42;
"#,
        expect![[r#"
            32..38: an `export` item's value is a function the host calls: `fn (...) -> ... { ... }`
        "#]],
    );
}

#[test]
fn an_export_item_cannot_be_generic() {
    check_diagnostics(
        r#"
unsafe export("id") static id = fn::<T>(x: T) -> T { x };
"#,
        expect![[r#"
            28..30: an `export` item cannot be generic: the host calls one function, not a family of them
        "#]],
    );
}

#[test]
fn an_exports_signature_is_left_to_the_backend() {
    check_diagnostics(
        r#"
unsafe export("scalars") static scalars = fn (a: u8, b: bool, c: char, e: u8.&raw) -> i64 { 0 };
unsafe export("record") static record = fn (x: struct { b: bool }) -> str { "x" };
"#,
        expect![[r#""#]],
    );
}

#[test]
fn an_export_item_this_side_never_calls_may_be_unnamed() {
    // The host uses it, so an unnamed export binds nothing on purpose.
    check_diagnostics(
        r#"
unsafe export("_start") static _ = fn () -> () {};
unsafe export("other") static _ = fn () -> () {};
static _ = fn () -> () {};
"#,
        expect![[r#"
            109..110: this item binds nothing and its value cannot be used
        "#]],
    );
}
