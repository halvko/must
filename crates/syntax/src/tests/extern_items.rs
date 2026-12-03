//! `extern` items, the vouch marker and fn type parameter names.

use super::*;

// ---- `extern static` — `extern` item declarations -----------------------

#[test]
fn an_extern_item_is_a_declaration_with_no_initializer() {
    // `extern("must") static name: TYPE;` — the marker leads the ITEM, the item has
    // no `=` at all, and the signature is an ordinary `unsafe fn` TYPE in
    // annotation position (named parameters and all).
    check(
        "extern(\"must\") static read: unsafe fn(u8.&raw, usize) -> isize;",
        expect![[r#"
            SOURCE_FILE@0..63
              STATIC_ITEM@0..63
                ITEM_HEAD@0..21
                  EXTERN_KW@0..6 "extern"
                  EXTERN_PROVIDER@6..14
                    L_PAREN@6..7 "("
                    STRING@7..13 "\"must\""
                    R_PAREN@13..14 ")"
                  WHITESPACE@14..15 " "
                  STATIC_KW@15..21 "static"
                WHITESPACE@21..22 " "
                NAME@22..26
                  IDENT@22..26 "read"
                COLON@26..27 ":"
                WHITESPACE@27..28 " "
                FN_TYPE@28..62
                  UNSAFE_KW@28..34 "unsafe"
                  WHITESPACE@34..35 " "
                  FN_KW@35..37 "fn"
                  PARAM_LIST@37..53
                    L_PAREN@37..38 "("
                    PARAM@38..45
                      RAW_PTR_TYPE@38..45
                        PATH_TYPE@38..40
                          NAME_REF@38..40
                            IDENT@38..40 "u8"
                        DOT@40..41 "."
                        AMP@41..42 "&"
                        RAW_KW@42..45 "raw"
                    COMMA@45..46 ","
                    WHITESPACE@46..47 " "
                    PARAM@47..52
                      PATH_TYPE@47..52
                        NAME_REF@47..52
                          IDENT@47..52 "usize"
                    R_PAREN@52..53 ")"
                  WHITESPACE@53..54 " "
                  RET_TYPE@54..62
                    THIN_ARROW@54..56 "->"
                    WHITESPACE@56..57 " "
                    PATH_TYPE@57..62
                      NAME_REF@57..62
                        IDENT@57..62 "isize"
                SEMICOLON@62..63 ";"
            error 0..6: declaring an `extern` item is a VOUCH: write `unsafe` before `extern`
        "#]],
    );
}

#[test]
fn a_fn_type_parameter_name_is_refused() {
    // A name is refused where it stands and consumed, so the parameter keeps
    // its type and the item parses on.
    check(
        "static f: fn(x: usize) -> usize = fn(n: usize) -> usize { n };",
        expect![[r#"
            SOURCE_FILE@0..62
              STATIC_ITEM@0..62
                ITEM_HEAD@0..6
                  STATIC_KW@0..6 "static"
                WHITESPACE@6..7 " "
                NAME@7..8
                  IDENT@7..8 "f"
                COLON@8..9 ":"
                WHITESPACE@9..10 " "
                FN_TYPE@10..31
                  FN_KW@10..12 "fn"
                  PARAM_LIST@12..22
                    L_PAREN@12..13 "("
                    PARAM@13..21
                      IDENT@13..14 "x"
                      COLON@14..15 ":"
                      WHITESPACE@15..16 " "
                      PATH_TYPE@16..21
                        NAME_REF@16..21
                          IDENT@16..21 "usize"
                    R_PAREN@21..22 ")"
                  WHITESPACE@22..23 " "
                  RET_TYPE@23..31
                    THIN_ARROW@23..25 "->"
                    WHITESPACE@25..26 " "
                    PATH_TYPE@26..31
                      NAME_REF@26..31
                        IDENT@26..31 "usize"
                WHITESPACE@31..32 " "
                EQ@32..33 "="
                WHITESPACE@33..34 " "
                FN_LITERAL@34..61
                  FN_KW@34..36 "fn"
                  PARAM_LIST@36..46
                    L_PAREN@36..37 "("
                    PARAM@37..45
                      BIND_PAT@37..38
                        NAME@37..38
                          IDENT@37..38 "n"
                      COLON@38..39 ":"
                      WHITESPACE@39..40 " "
                      PATH_TYPE@40..45
                        NAME_REF@40..45
                          IDENT@40..45 "usize"
                    R_PAREN@45..46 ")"
                  WHITESPACE@46..47 " "
                  RET_TYPE@47..55
                    THIN_ARROW@47..49 "->"
                    WHITESPACE@49..50 " "
                    PATH_TYPE@50..55
                      NAME_REF@50..55
                        IDENT@50..55 "usize"
                  WHITESPACE@55..56 " "
                  BLOCK_EXPR@56..61
                    L_BRACE@56..57 "{"
                    WHITESPACE@57..58 " "
                    PATH_EXPR@58..59
                      NAME_REF@58..59
                        IDENT@58..59 "n"
                    WHITESPACE@59..60 " "
                    R_BRACE@60..61 "}"
                SEMICOLON@61..62 ";"
            error 13..15: a function type's parameters are bare types, not patterns: write `fn(usize, str)`
        "#]],
    );
}

#[test]
fn extern_static_error_forms() {
    // `j`: the value wins, so the item is not an `extern` item and its
    // annotation is an ordinary one — the `_` is filled from the body
    // written on the same line. Only the initializer is refused, and none
    // of the contract rules (which would each be a sentence that is not
    // true of this program) fire.
    check_errors(
        r#"
unsafe extern("must") static a: unsafe fn(i64) -> i64 = 1;
unsafe extern("must") static c: usize;
unsafe extern("must") static d;
unsafe extern const e: unsafe fn() -> ();
unsafe extern type F = usize;
unsafe extern("must") static g: unsafe fn::<T>(T) -> i64;
unsafe extern("must") static i: unsafe fn(_) -> _;
unsafe extern("must") static j: unsafe fn(_) -> i64 = fn(n: i64) -> i64 { n };
static h: usize;
"#,
        expect![[r#"
            55..58: an `extern` item has no initializer: the declaration is the whole contract, and an `extern` item sets nothing to anything
            92..97: `extern` data is not supported yet — an `extern` item must have a function type
            128..129: an `extern` item must declare its type: `unsafe extern("provider") static name: fn(...) -> T;`
            138..144: only a `static` can be `extern`: an `extern` item declares one name with one type
            173..179: only an `extern` item can be `unsafe`: the marker vouches for its declared signature, and nothing else declares one
            244..249: an `extern` item cannot be generic: it has exactly one machine signature, and there is nothing to monomorphize it into
            303..304: an `extern` item's type must be written in full: the declaration is the whole contract, and there is no body for `_` to be inferred from
            309..310: an `extern` item's type must be written in full: the declaration is the whole contract, and there is no body for `_` to be inferred from
            364..389: an `extern` item has no initializer: the declaration is the whole contract, and an `extern` item sets nothing to anything
            406..407: expected `=` followed by the item's value
        "#]],
    );
}

#[test]
fn a_vouched_extern_item_may_be_declared_safe_to_call() {
    // A plain `fn` type is accepted: the item vouches, the type says calls are safe.
    for source in [
        "unsafe extern(\"must\") static now: fn() -> i64;",
        "unsafe extern(\"must\") static read: unsafe fn(u8.&raw, usize) -> isize;",
        "unsafe extern(\"must\") static tick: fn() -> ();",
    ] {
        assert_eq!(
            crate::parse(source).errors(),
            &[],
            "`{source}` must parse clean"
        );
    }
}

#[test]
fn an_unmarked_extern_item_names_the_vouch_and_offers_it() {
    // Missing `unsafe` is reported with a fix, never inserted silently.
    let source = "extern(\"must\") static read: unsafe fn(u8.&raw, usize) -> isize;";
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    assert_eq!(
        err.message,
        "declaring an `extern` item is a VOUCH: write `unsafe` before `extern`"
    );
    let fix = err.fix.as_ref().expect("the vouch is offered");
    let fixed = apply_fix(source, fix);
    assert_eq!(
        fixed,
        "unsafe extern(\"must\") static read: unsafe fn(u8.&raw, usize) -> isize;"
    );
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn a_bare_provider_string_is_offered_its_parentheses() {
    // `extern "p"` is Rust's spelling; Must's is `extern("p")`.
    let source = r#"unsafe extern "must" static tick: fn() -> i64;"#;
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    assert_eq!(
        err.message,
        r#"an `extern` item's provider goes in parentheses: `extern("must")`"#
    );
    let fixed = apply_fix(source, err.fix.as_ref().expect("the rewrite is offered"));
    assert_eq!(fixed, r#"unsafe extern("must") static tick: fn() -> i64;"#);
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn the_markers_come_first_unsafe_before_extern() {
    // A head in any other order parses as the same item; the fix rewrites it.
    for source in [
        "extern(\"must\") unsafe static read: unsafe fn(i64) -> i64;",
        "static unsafe extern(\"must\") read: unsafe fn(i64) -> i64;",
        "unsafe static extern(\"must\") read: unsafe fn(i64) -> i64;",
    ] {
        let parse = crate::parse(source);
        let [err] = parse.errors() else {
            panic!(
                "expected exactly one error for `{source}`, got {:?}",
                parse.errors()
            );
        };
        assert_eq!(
            err.message,
            r#"the markers come first, `unsafe` before `extern`: write `unsafe extern("must") static`"#
        );
        let fix = err.fix.as_ref().expect("the rewrite is offered");
        let fixed = apply_fix(source, fix);
        assert_eq!(
            fixed,
            "unsafe extern(\"must\") static read: unsafe fn(i64) -> i64;"
        );
        assert_eq!(crate::parse(&fixed).errors(), &[]);
    }
}

#[test]
fn an_extern_return_type_must_be_written() {
    let source = "unsafe extern(\"must\") static tick: fn();";
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    let fix = err.fix.as_ref().expect("`-> ()` is offered");
    let fixed = apply_fix(source, fix);
    assert_eq!(fixed, "unsafe extern(\"must\") static tick: fn() -> ();");
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn an_extern_const_is_fixed_to_an_extern_static() {
    let source = "unsafe extern(\"must\") const now: fn() -> i64;";
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    let fix = err.fix.as_ref().expect("the rewrite is offered");
    let fixed = apply_fix(source, fix);
    assert_eq!(fixed, "unsafe extern(\"must\") static now: fn() -> i64;");
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn a_doubled_vouch_marker_is_reported_once_and_removed() {
    // A duplicate `unsafe` is one diagnostic with a fix.
    let source = "unsafe extern(\"must\") unsafe static read: fn() -> i64;";
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    assert_eq!(err.message, "`unsafe` is written once, not twice");
    let fix = err.fix.as_ref().expect("the removal is offered");
    let fixed = apply_fix(source, fix);
    assert_eq!(fixed, "unsafe extern(\"must\") static read: fn() -> i64;");
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn every_marker_and_keyword_arrangement_parses_into_the_head() {
    // The head takes markers and keywords in any order and any number, so
    // the item reads; validation names what is wrong with one fix per
    // mistake.
    for (source, fixed) in [
        (
            "unsafe extern(\"must\") static static read: fn() -> i64;",
            "unsafe extern(\"must\") static read: fn() -> i64;",
        ),
        ("static static x: i64 = 1;", "static x: i64 = 1;"),
        ("static const x: i64 = 1;", "static x: i64 = 1;"),
        ("type type T = i64;", "type T = i64;"),
        ("trait trait T = requires { };", "trait T = requires { };"),
        (
            "unsafe unsafe extern(\"must\") static read: fn() -> i64;",
            "unsafe extern(\"must\") static read: fn() -> i64;",
        ),
        (
            "unsafe extern(\"must\") extern static read: fn() -> i64;",
            "unsafe extern(\"must\") static read: fn() -> i64;",
        ),
    ] {
        let parse = crate::parse(source);
        let [err] = parse.errors() else {
            panic!(
                "expected exactly one error for `{source}`, got {:?}",
                parse.errors()
            );
        };
        let fix = err.fix.as_ref().expect("the removal is offered");
        assert_eq!(apply_fix(source, fix), fixed);
    }
    check(
        "extern unsafe extern(\"must\") static read: fn() -> i64;",
        expect![[r#"
            SOURCE_FILE@0..54
              STATIC_ITEM@0..54
                ITEM_HEAD@0..35
                  EXTERN_KW@0..6 "extern"
                  WHITESPACE@6..7 " "
                  UNSAFE_KW@7..13 "unsafe"
                  WHITESPACE@13..14 " "
                  EXTERN_KW@14..20 "extern"
                  EXTERN_PROVIDER@20..28
                    L_PAREN@20..21 "("
                    STRING@21..27 "\"must\""
                    R_PAREN@27..28 ")"
                  WHITESPACE@28..29 " "
                  STATIC_KW@29..35 "static"
                WHITESPACE@35..36 " "
                NAME@36..40
                  IDENT@36..40 "read"
                COLON@40..41 ":"
                WHITESPACE@41..42 " "
                FN_TYPE@42..53
                  FN_KW@42..44 "fn"
                  PARAM_LIST@44..46
                    L_PAREN@44..45 "("
                    R_PAREN@45..46 ")"
                  WHITESPACE@46..47 " "
                  RET_TYPE@47..53
                    THIN_ARROW@47..49 "->"
                    WHITESPACE@49..50 " "
                    PATH_TYPE@50..53
                      NAME_REF@50..53
                        IDENT@50..53 "i64"
                SEMICOLON@53..54 ";"
            error 0..35: the markers come first, `unsafe` before `extern`: write `unsafe extern("must") static`
            error 14..20: `extern` is written once, not twice
        "#]],
    );
}

#[test]
fn only_an_extern_item_can_be_vouched_for() {
    // `unsafe` is only allowed on `extern static`.
    check_errors(
        r#"
unsafe static a = 1;
unsafe type F = usize;
unsafe trait T = requires { };
static unsafe b = 1;
type unsafe G = usize;
"#,
        expect![[r#"
            1..7: only an `extern` item can be `unsafe`: the marker vouches for its declared signature, and nothing else declares one
            22..28: only an `extern` item can be `unsafe`: the marker vouches for its declared signature, and nothing else declares one
            45..51: only an `extern` item can be `unsafe`: the marker vouches for its declared signature, and nothing else declares one
            83..89: only an `extern` item can be `unsafe`: the marker vouches for its declared signature, and nothing else declares one
            102..108: only an `extern` item can be `unsafe`: the marker vouches for its declared signature, and nothing else declares one
        "#]],
    );
}

#[test]
fn a_lone_vouch_marker_says_what_may_follow_it() {
    // A lone `unsafe` reports once and takes the rest as `ERROR`.
    check_errors(
        "unsafe fn g(n: i64) -> i64;\n",
        expect![[r#"
            7..9: expected `extern` after `unsafe`: the marker vouches for an `extern` item's declared signature, and only an `extern` item declares one
        "#]],
    );
}

#[test]
fn a_fn_types_parameter_name_is_refused_at_every_index() {
    // One error per name, at the name, and none of them derails the item.
    for (source, names) in [
        ("static f: fn(x: usize, y: usize) -> usize = g;", 2),
        ("static f: fn(usize, y: usize) -> usize = g;", 1),
        ("static f: fn(x: usize, usize) -> usize = g;", 1),
        ("static f: fn(_: usize, usize) -> usize = g;", 1),
    ] {
        let parse = crate::parse(source);
        let errors = parse.errors();
        assert_eq!(errors.len(), names, "`{source}`: {errors:?}");
        assert!(
            errors.iter().all(|e| e
                .message
                .starts_with("a function type's parameters are bare types")),
            "`{source}`: {errors:?}"
        );
    }
}

#[test]
fn a_fn_type_admits_no_patterns() {
    // A fn LITERAL's parameters are patterns and they BIND; a fn type's
    // are bare types, so the pattern grammar is not admitted at all.
    // Refused where it is written, never reinterpreted as something else.
    // A trait requirement (`d`) declares a signature, and its parameters
    // are a fn TYPE's, so the fn type's own refusal covers it: which parts
    // an implementation binds or picks apart is its own business.
    check_errors(
        r#"
static a: fn(mut x: usize) -> usize = g;
static b: fn(struct { x: usize }: usize) -> usize = g;
static c: fn(x:) -> usize = g;
trait D = requires { m: fn(mut n: usize) -> usize; };
"#,
        expect![[r#"
            14..20: a function type's parameters are bare types, not patterns: write `fn(usize, str)`
            55..75: a function type's parameters are bare types, not patterns: write `fn(usize, str)`
            110..112: a function type's parameters are bare types, not patterns: write `fn(usize, str)`
            112..113: expected a type
            155..161: a function type's parameters are bare types, not patterns: write `fn(usize, str)`
        "#]],
    );
}

#[test]
fn removing_an_extern_statics_initializer_keeps_the_declaration() {
    // The fix cuts the VALUE, not the contract: an `extern` item with its type
    // taken away would be a second error where there was one, and the type
    // is the whole of what the declaration says.
    let source = "unsafe extern(\"must\") static read: unsafe fn(u8.&raw, usize) -> isize = f;";
    let parse = crate::parse(source);
    let err = parse
        .errors()
        .iter()
        .find(|e| e.message.starts_with("an `extern` item has no initializer"))
        .expect("the initializer is refused");
    let fix = err.fix.as_ref().expect("with a removal fix");
    let fixed = apply_fix(source, fix);
    assert_eq!(
        fixed,
        "unsafe extern(\"must\") static read: unsafe fn(u8.&raw, usize) -> isize;"
    );
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn extern_fn_in_an_initializer_is_an_ordinary_parse_error() {
    // `extern` marks an item, not a fn literal: the old `static g = extern
    // fn(...);` spelling gets the parser's own errors, with `extern` opening
    // the next item.
    let source = "static g = extern fn(n: usize) -> usize;";
    check_errors(
        source,
        expect![[r#"
            9..10: expected `;`
            11..17: expected an expression
            18..20: expected `static` after `extern`: an `extern` item declares one name with one type
        "#]],
    );
}

// ---- the provider: `extern("provider"[, "foreign name"])` ---------------

#[test]
fn an_extern_item_names_its_provider_and_optionally_its_foreign_name() {
    check(
        r#"unsafe extern("wasi:cli/stdin@0.2.0", "get-stdin") static get_stdin: fn() -> u32;"#,
        expect![[r#"
            SOURCE_FILE@0..81
              STATIC_ITEM@0..81
                ITEM_HEAD@0..57
                  UNSAFE_KW@0..6 "unsafe"
                  WHITESPACE@6..7 " "
                  EXTERN_KW@7..13 "extern"
                  EXTERN_PROVIDER@13..50
                    L_PAREN@13..14 "("
                    STRING@14..36 "\"wasi:cli/stdin@0.2.0\""
                    COMMA@36..37 ","
                    WHITESPACE@37..38 " "
                    STRING@38..49 "\"get-stdin\""
                    R_PAREN@49..50 ")"
                  WHITESPACE@50..51 " "
                  STATIC_KW@51..57 "static"
                WHITESPACE@57..58 " "
                NAME@58..67
                  IDENT@58..67 "get_stdin"
                COLON@67..68 ":"
                WHITESPACE@68..69 " "
                FN_TYPE@69..80
                  FN_KW@69..71 "fn"
                  PARAM_LIST@71..73
                    L_PAREN@71..72 "("
                    R_PAREN@72..73 ")"
                  WHITESPACE@73..74 " "
                  RET_TYPE@74..80
                    THIN_ARROW@74..76 "->"
                    WHITESPACE@76..77 " "
                    PATH_TYPE@77..80
                      NAME_REF@77..80
                        IDENT@77..80 "u32"
                SEMICOLON@80..81 ";"
        "#]],
    );
}

#[test]
fn an_extern_item_without_a_provider_is_refused() {
    check_errors(
        r#"
unsafe extern static read: unsafe fn(u8.&raw, usize) -> isize;
unsafe extern() static a: fn() -> ();
unsafe extern("") static b: fn() -> ();
unsafe extern("p", "") static c: fn() -> ();
unsafe extern("p", "n", "x") static d: fn() -> ();
unsafe extern(p) static e: fn() -> ();
unsafe extern("p",) static f: fn() -> ();
"#,
        expect![[r#"
            8..14: an `extern` item must name its provider: `unsafe extern("provider") static ...`
            78..79: expected a string literal: the provider's name (and optionally the item's foreign name) as the other side spells it
            116..118: an `extern` item's provider cannot be empty
            161..163: an `extern` item's foreign name cannot be empty
            211..214: an `extern` item names a provider and at most one foreign name: `extern("provider", "name")`
            252..253: expected a string literal: the provider's name (and optionally the item's foreign name) as the other side spells it
        "#]],
    );
}

#[test]
fn a_misordered_head_keeps_its_provider_in_the_fix() {
    let source = "extern(\"wasi_snapshot_preview1\") unsafe static fd_close: fn(u32) -> u16;";
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    let fixed = apply_fix(source, err.fix.as_ref().expect("the rewrite is offered"));
    assert_eq!(
        fixed,
        "unsafe extern(\"wasi_snapshot_preview1\") static fd_close: fn(u32) -> u16;"
    );
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn a_third_string_is_removed_with_its_comma() {
    let source = "unsafe extern(\"p\", \"n\", \"x\") static d: fn() -> ();";
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    let fixed = apply_fix(source, err.fix.as_ref().expect("the removal is offered"));
    assert_eq!(fixed, "unsafe extern(\"p\", \"n\") static d: fn() -> ();");
}
