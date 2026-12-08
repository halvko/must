//! `export` items: a value defined here that the host calls by name.

use super::*;

#[test]
fn an_export_item_names_what_the_host_calls_it() {
    check(
        "unsafe export(\"_start\") static start = fn () -> () {};",
        expect![[r#"
            SOURCE_FILE@0..54
              STATIC_ITEM@0..54
                ITEM_HEAD@0..30
                  UNSAFE_KW@0..6 "unsafe"
                  WHITESPACE@6..7 " "
                  EXPORT_KW@7..13 "export"
                  EXPORT_NAME@13..23
                    L_PAREN@13..14 "("
                    STRING@14..22 "\"_start\""
                    R_PAREN@22..23 ")"
                  WHITESPACE@23..24 " "
                  STATIC_KW@24..30 "static"
                WHITESPACE@30..31 " "
                NAME@31..36
                  IDENT@31..36 "start"
                WHITESPACE@36..37 " "
                EQ@37..38 "="
                WHITESPACE@38..39 " "
                FN_LITERAL@39..53
                  FN_KW@39..41 "fn"
                  WHITESPACE@41..42 " "
                  PARAM_LIST@42..44
                    L_PAREN@42..43 "("
                    R_PAREN@43..44 ")"
                  WHITESPACE@44..45 " "
                  RET_TYPE@45..50
                    THIN_ARROW@45..47 "->"
                    WHITESPACE@47..48 " "
                    UNIT_TYPE@48..50
                      L_PAREN@48..49 "("
                      R_PAREN@49..50 ")"
                  WHITESPACE@50..51 " "
                  BLOCK_EXPR@51..53
                    L_BRACE@51..52 "{"
                    R_BRACE@52..53 "}"
                SEMICOLON@53..54 ";"
        "#]],
    );
}

#[test]
fn export_error_forms() {
    check_errors(
        r#"
unsafe export static start = fn () -> () {};
unsafe export() static a = fn () -> () {};
unsafe export("") static b = fn () -> () {};
unsafe export("x", "y") static c = fn () -> () {};
unsafe export("x") const d = fn () -> () {};
export("x") static e = fn () -> () {};
unsafe extern(struct { lib = "p" }) export("x") static f: fn() -> ();
unsafe static export("x") g = fn () -> () {};
unsafe export("x") type H = struct {};
unsafe export("x") static i: fn() -> ();
unsafe export("x") fn j() {}
"#,
        expect![[r#"
            8..14: an `export` item must name what the host calls it: `unsafe export("name") static ...`
            60..61: expected a string literal: the name the host calls this item by
            103..105: an `export` item's name cannot be empty
            153..156: an `export` item has one name: `export("name")`
            192..198: only a `static` can be `export`: an `export` item gives one value a name the host calls
            230..236: declaring an `export` item is a VOUCH: write `unsafe` before `export`
            305..311: an item is `extern` (the other side defines it) or `export` (this side defines it and the other side calls it), not both
            339..364: the markers come first, `unsafe` before `export`: write `unsafe export("x") static`
            392..398: only a `static` can be `export`: an `export` item gives one value a name the host calls
            463..464: expected `=` followed by the item's value
            484..486: expected `static` after `export`: an `export` item gives one value a name the host calls
        "#]],
    );
}

#[test]
fn a_missing_export_name_is_offered_the_items_own() {
    let source = "unsafe export static run = fn () -> () {};";
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    let fixed = apply_fix(source, err.fix.as_ref().expect("the name is offered"));
    assert_eq!(fixed, "unsafe export(\"run\") static run = fn () -> () {};");
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn a_misordered_export_head_is_rewritten_with_its_name() {
    let source = "static unsafe export(\"_start\") start = fn () -> () {};";
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    let fixed = apply_fix(source, err.fix.as_ref().expect("the rewrite is offered"));
    assert_eq!(
        fixed,
        "unsafe export(\"_start\") static start = fn () -> () {};"
    );
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn a_second_export_name_is_removed_with_its_comma() {
    let source = "unsafe export(\"x\", \"y\") static c = fn () -> () {};";
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    let fixed = apply_fix(source, err.fix.as_ref().expect("the removal is offered"));
    assert_eq!(fixed, "unsafe export(\"x\") static c = fn () -> () {};");
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn an_unvouched_export_is_offered_the_vouch() {
    let source = "export(\"run\") static run = fn () -> () {};";
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    let fixed = apply_fix(source, err.fix.as_ref().expect("the vouch is offered"));
    assert_eq!(fixed, "unsafe export(\"run\") static run = fn () -> () {};");
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}
