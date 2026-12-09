//! `extern` items, the vouch marker and fn type parameter names.

use super::*;

// ---- `extern static` — `extern` item declarations -----------------------

#[test]
fn an_extern_item_is_a_declaration_with_no_initializer() {
    // `extern(struct { lib = "must" }) static name: TYPE;` — the marker leads the ITEM, the item has
    // no `=` at all, and the signature is an ordinary `unsafe fn` TYPE in
    // annotation position (named parameters and all).
    check(
        "extern(struct { lib = \"must\" }) static read: unsafe fn(u8.&raw, usize) -> isize;",
        expect![[r#"
            SOURCE_FILE@0..80
              STATIC_ITEM@0..80
                ITEM_HEAD@0..38
                  EXTERN_KW@0..6 "extern"
                  EXTERN_PROVIDER@6..31
                    L_PAREN@6..7 "("
                    RECORD_EXPR@7..30
                      STRUCT_KW@7..13 "struct"
                      WHITESPACE@13..14 " "
                      L_BRACE@14..15 "{"
                      WHITESPACE@15..16 " "
                      RECORD_EXPR_FIELD@16..28
                        NAME_REF@16..19
                          IDENT@16..19 "lib"
                        WHITESPACE@19..20 " "
                        EQ@20..21 "="
                        WHITESPACE@21..22 " "
                        LITERAL@22..28
                          STRING@22..28 "\"must\""
                      WHITESPACE@28..29 " "
                      R_BRACE@29..30 "}"
                    R_PAREN@30..31 ")"
                  WHITESPACE@31..32 " "
                  STATIC_KW@32..38 "static"
                WHITESPACE@38..39 " "
                NAME@39..43
                  IDENT@39..43 "read"
                COLON@43..44 ":"
                WHITESPACE@44..45 " "
                FN_TYPE@45..79
                  UNSAFE_KW@45..51 "unsafe"
                  WHITESPACE@51..52 " "
                  FN_KW@52..54 "fn"
                  PARAM_LIST@54..70
                    L_PAREN@54..55 "("
                    PARAM@55..62
                      RAW_PTR_TYPE@55..62
                        PATH_TYPE@55..57
                          NAME_REF@55..57
                            IDENT@55..57 "u8"
                        DOT@57..58 "."
                        AMP@58..59 "&"
                        RAW_KW@59..62 "raw"
                    COMMA@62..63 ","
                    WHITESPACE@63..64 " "
                    PARAM@64..69
                      PATH_TYPE@64..69
                        NAME_REF@64..69
                          IDENT@64..69 "usize"
                    R_PAREN@69..70 ")"
                  WHITESPACE@70..71 " "
                  RET_TYPE@71..79
                    THIN_ARROW@71..73 "->"
                    WHITESPACE@73..74 " "
                    PATH_TYPE@74..79
                      NAME_REF@74..79
                        IDENT@74..79 "isize"
                SEMICOLON@79..80 ";"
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
unsafe extern(struct { lib = "must" }) static a: unsafe fn(i64) -> i64 = 1;
unsafe extern(struct { lib = "must" }) static c: usize;
unsafe extern(struct { lib = "must" }) static d;
unsafe extern const e: unsafe fn() -> ();
unsafe extern type F = usize;
unsafe extern(struct { lib = "must" }) static g: unsafe fn::<T>(T) -> i64;
unsafe extern(struct { lib = "must" }) static i: unsafe fn(_) -> _;
unsafe extern(struct { lib = "must" }) static j: unsafe fn(_) -> i64 = fn(n: i64) -> i64 { n };
static h: usize;
"#,
        expect![[r#"
            72..75: an `extern` item has no initializer: the declaration is the whole contract, and an `extern` item sets nothing to anything
            126..131: `extern` data is not supported yet — an `extern` item must have a function type
            179..180: an `extern` item must declare its type: `unsafe extern(provider) static name: fn(...) -> T;`
            189..195: only a `static` can be `extern`: an `extern` item declares one name with one type
            224..230: only an `extern` item can be `unsafe`: the marker vouches for its declared signature, and nothing else declares one
            312..317: an `extern` item cannot be generic: it has exactly one machine signature, and there is nothing to monomorphize it into
            388..389: an `extern` item's type must be written in full: the declaration is the whole contract, and there is no body for `_` to be inferred from
            394..395: an `extern` item's type must be written in full: the declaration is the whole contract, and there is no body for `_` to be inferred from
            466..491: an `extern` item has no initializer: the declaration is the whole contract, and an `extern` item sets nothing to anything
            508..509: expected `=` followed by the item's value
        "#]],
    );
}

#[test]
fn a_vouched_extern_item_may_be_declared_safe_to_call() {
    // A plain `fn` type is accepted: the item vouches, the type says calls are safe.
    for source in [
        "unsafe extern(struct { lib = \"must\" }) static now: fn() -> i64;",
        "unsafe extern(struct { lib = \"must\" }) static read: unsafe fn(u8.&raw, usize) -> isize;",
        "unsafe extern(struct { lib = \"must\" }) static tick: fn() -> ();",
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
    let source =
        "extern(struct { lib = \"must\" }) static read: unsafe fn(u8.&raw, usize) -> isize;";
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
        "unsafe extern(struct { lib = \"must\" }) static read: unsafe fn(u8.&raw, usize) -> isize;"
    );
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn a_bare_provider_string_is_offered_its_parentheses() {
    // `extern "p"` is Rust's spelling; Must's is `extern(struct { lib = "p" })`.
    let source = r#"unsafe extern "must" static tick: fn() -> i64;"#;
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    assert_eq!(
        err.message,
        r#"an `extern` item's provider is a record in parentheses: `extern(struct { lib = "must" })`"#
    );
    let fixed = apply_fix(source, err.fix.as_ref().expect("the rewrite is offered"));
    assert_eq!(
        fixed,
        r#"unsafe extern(struct { lib = "must" }) static tick: fn() -> i64;"#
    );
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn the_markers_come_first_unsafe_before_extern() {
    // A head in any other order parses as the same item; the fix rewrites it.
    for source in [
        "extern(struct { lib = \"must\" }) unsafe static read: unsafe fn(i64) -> i64;",
        "static unsafe extern(struct { lib = \"must\" }) read: unsafe fn(i64) -> i64;",
        "unsafe static extern(struct { lib = \"must\" }) read: unsafe fn(i64) -> i64;",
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
            r#"the markers come first, `unsafe` before `extern`: write `unsafe extern(struct { lib = "must" }) static`"#
        );
        let fix = err.fix.as_ref().expect("the rewrite is offered");
        let fixed = apply_fix(source, fix);
        assert_eq!(
            fixed,
            "unsafe extern(struct { lib = \"must\" }) static read: unsafe fn(i64) -> i64;"
        );
        assert_eq!(crate::parse(&fixed).errors(), &[]);
    }
}

#[test]
fn an_extern_return_type_must_be_written() {
    let source = "unsafe extern(struct { lib = \"must\" }) static tick: fn();";
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    let fix = err.fix.as_ref().expect("`-> ()` is offered");
    let fixed = apply_fix(source, fix);
    assert_eq!(
        fixed,
        "unsafe extern(struct { lib = \"must\" }) static tick: fn() -> ();"
    );
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn an_extern_const_is_fixed_to_an_extern_static() {
    let source = "unsafe extern(struct { lib = \"must\" }) const now: fn() -> i64;";
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    let fix = err.fix.as_ref().expect("the rewrite is offered");
    let fixed = apply_fix(source, fix);
    assert_eq!(
        fixed,
        "unsafe extern(struct { lib = \"must\" }) static now: fn() -> i64;"
    );
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn a_doubled_vouch_marker_is_reported_once_and_removed() {
    // A duplicate `unsafe` is one diagnostic with a fix.
    let source = "unsafe extern(struct { lib = \"must\" }) unsafe static read: fn() -> i64;";
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    assert_eq!(err.message, "`unsafe` is written once, not twice");
    let fix = err.fix.as_ref().expect("the removal is offered");
    let fixed = apply_fix(source, fix);
    assert_eq!(
        fixed,
        "unsafe extern(struct { lib = \"must\" }) static read: fn() -> i64;"
    );
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn every_marker_and_keyword_arrangement_parses_into_the_head() {
    // The head takes markers and keywords in any order and any number, so
    // the item reads; validation names what is wrong with one fix per
    // mistake.
    for (source, fixed) in [
        (
            "unsafe extern(struct { lib = \"must\" }) static static read: fn() -> i64;",
            "unsafe extern(struct { lib = \"must\" }) static read: fn() -> i64;",
        ),
        ("static static x: i64 = 1;", "static x: i64 = 1;"),
        ("static const x: i64 = 1;", "static x: i64 = 1;"),
        ("type type T = i64;", "type T = i64;"),
        ("trait trait T = requires { };", "trait T = requires { };"),
        (
            "unsafe unsafe extern(struct { lib = \"must\" }) static read: fn() -> i64;",
            "unsafe extern(struct { lib = \"must\" }) static read: fn() -> i64;",
        ),
        (
            "unsafe extern(struct { lib = \"must\" }) extern static read: fn() -> i64;",
            "unsafe extern(struct { lib = \"must\" }) static read: fn() -> i64;",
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
        "extern unsafe extern(struct { lib = \"must\" }) static read: fn() -> i64;",
        expect![[r#"
            SOURCE_FILE@0..71
              STATIC_ITEM@0..71
                ITEM_HEAD@0..52
                  EXTERN_KW@0..6 "extern"
                  WHITESPACE@6..7 " "
                  UNSAFE_KW@7..13 "unsafe"
                  WHITESPACE@13..14 " "
                  EXTERN_KW@14..20 "extern"
                  EXTERN_PROVIDER@20..45
                    L_PAREN@20..21 "("
                    RECORD_EXPR@21..44
                      STRUCT_KW@21..27 "struct"
                      WHITESPACE@27..28 " "
                      L_BRACE@28..29 "{"
                      WHITESPACE@29..30 " "
                      RECORD_EXPR_FIELD@30..42
                        NAME_REF@30..33
                          IDENT@30..33 "lib"
                        WHITESPACE@33..34 " "
                        EQ@34..35 "="
                        WHITESPACE@35..36 " "
                        LITERAL@36..42
                          STRING@36..42 "\"must\""
                      WHITESPACE@42..43 " "
                      R_BRACE@43..44 "}"
                    R_PAREN@44..45 ")"
                  WHITESPACE@45..46 " "
                  STATIC_KW@46..52 "static"
                WHITESPACE@52..53 " "
                NAME@53..57
                  IDENT@53..57 "read"
                COLON@57..58 ":"
                WHITESPACE@58..59 " "
                FN_TYPE@59..70
                  FN_KW@59..61 "fn"
                  PARAM_LIST@61..63
                    L_PAREN@61..62 "("
                    R_PAREN@62..63 ")"
                  WHITESPACE@63..64 " "
                  RET_TYPE@64..70
                    THIN_ARROW@64..66 "->"
                    WHITESPACE@66..67 " "
                    PATH_TYPE@67..70
                      NAME_REF@67..70
                        IDENT@67..70 "i64"
                SEMICOLON@70..71 ";"
            error 0..52: the markers come first, `unsafe` before `extern`: write `unsafe extern(struct { lib = "must" }) static`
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
    let source = "unsafe extern(struct { lib = \"must\" }) static read: unsafe fn(u8.&raw, usize) -> isize = f;";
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
        "unsafe extern(struct { lib = \"must\" }) static read: unsafe fn(u8.&raw, usize) -> isize;"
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

// ---- the provider: `extern(struct { lib = "provider" }[, "foreign name"])` ---------------

#[test]
fn an_extern_item_names_its_provider_and_optionally_its_foreign_name() {
    check(
        r#"unsafe extern(struct { lib = "wasi:cli/stdin@0.2.0" }, "get-stdin") static get_stdin: fn() -> u32;"#,
        expect![[r#"
            SOURCE_FILE@0..98
              STATIC_ITEM@0..98
                ITEM_HEAD@0..74
                  UNSAFE_KW@0..6 "unsafe"
                  WHITESPACE@6..7 " "
                  EXTERN_KW@7..13 "extern"
                  EXTERN_PROVIDER@13..67
                    L_PAREN@13..14 "("
                    RECORD_EXPR@14..53
                      STRUCT_KW@14..20 "struct"
                      WHITESPACE@20..21 " "
                      L_BRACE@21..22 "{"
                      WHITESPACE@22..23 " "
                      RECORD_EXPR_FIELD@23..51
                        NAME_REF@23..26
                          IDENT@23..26 "lib"
                        WHITESPACE@26..27 " "
                        EQ@27..28 "="
                        WHITESPACE@28..29 " "
                        LITERAL@29..51
                          STRING@29..51 "\"wasi:cli/stdin@0.2.0\""
                      WHITESPACE@51..52 " "
                      R_BRACE@52..53 "}"
                    COMMA@53..54 ","
                    WHITESPACE@54..55 " "
                    LITERAL@55..66
                      STRING@55..66 "\"get-stdin\""
                    R_PAREN@66..67 ")"
                  WHITESPACE@67..68 " "
                  STATIC_KW@68..74 "static"
                WHITESPACE@74..75 " "
                NAME@75..84
                  IDENT@75..84 "get_stdin"
                COLON@84..85 ":"
                WHITESPACE@85..86 " "
                FN_TYPE@86..97
                  FN_KW@86..88 "fn"
                  PARAM_LIST@88..90
                    L_PAREN@88..89 "("
                    R_PAREN@89..90 ")"
                  WHITESPACE@90..91 " "
                  RET_TYPE@91..97
                    THIN_ARROW@91..93 "->"
                    WHITESPACE@93..94 " "
                    PATH_TYPE@94..97
                      NAME_REF@94..97
                        IDENT@94..97 "u32"
                SEMICOLON@97..98 ";"
        "#]],
    );
}

#[test]
fn an_extern_item_without_a_provider_is_refused() {
    // What a record or a name says is hir's (an empty `lib` included); the
    // form of each argument is this side's.
    check_errors(
        r#"
unsafe extern static read: unsafe fn(u8.&raw, usize) -> isize;
unsafe extern() static a: fn() -> ();
unsafe extern(struct { lib = "" }) static b: fn() -> ();
unsafe extern(struct { lib = "p" }, "") static c: fn() -> ();
unsafe extern(struct { lib = "p" }, "n", "x") static d: fn() -> ();
unsafe extern(p) static e: fn() -> ();
unsafe extern(struct { lib = "p" },) static f: fn() -> ();
unsafe extern(p, name) static g: fn() -> ();
unsafe extern(1 + 2) static h: fn() -> ();
unsafe extern(Shape::Dot) static i: fn() -> ();
"#,
        expect![[r#"
            8..14: an `extern` item must name its provider: `unsafe extern(struct { lib = "c" }) static ...`
            78..79: expected the provider (`struct { lib = "c" }`, or a const naming one), then optionally the item's foreign name as a string literal
            195..197: an `extern` item's foreign name cannot be empty
            262..265: an `extern` item names a provider and at most one foreign name: `extern(provider, "name")`
            404..408: an `extern` item's foreign name is a string literal: `extern(provider, "name")`
            446..451: an `extern` item's provider is a record literal, `struct { lib = "c" }`, or the name of a const holding one
            489..499: an `extern` item's provider is a record literal, `struct { lib = "c" }`, or the name of a const holding one
        "#]],
    );
}

#[test]
fn a_provider_string_is_offered_its_record() {
    // The earlier spelling, and a natural guess: the string is a library's name.
    let source = r#"unsafe extern("c", "write") static write: fn() -> ();"#;
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    assert_eq!(
        err.message,
        r#"an `extern` item's provider is a record: `struct { lib = "c" }`"#
    );
    let fixed = apply_fix(source, err.fix.as_ref().expect("the rewrite is offered"));
    assert_eq!(
        fixed,
        r#"unsafe extern(struct { lib = "c" }, "write") static write: fn() -> ();"#
    );
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn a_misordered_head_keeps_its_provider_in_the_fix() {
    let source = "extern(struct { lib = \"wasi_snapshot_preview1\" }) unsafe static fd_close: fn(u32) -> u16;";
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    let fixed = apply_fix(source, err.fix.as_ref().expect("the rewrite is offered"));
    assert_eq!(
        fixed,
        "unsafe extern(struct { lib = \"wasi_snapshot_preview1\" }) static fd_close: fn(u32) -> u16;"
    );
    assert_eq!(crate::parse(&fixed).errors(), &[]);
}

#[test]
fn a_third_string_is_removed_with_its_comma() {
    let source = "unsafe extern(struct { lib = \"p\" }, \"n\", \"x\") static d: fn() -> ();";
    let parse = crate::parse(source);
    let [err] = parse.errors() else {
        panic!("expected exactly one error, got {:?}", parse.errors());
    };
    let fixed = apply_fix(source, err.fix.as_ref().expect("the removal is offered"));
    assert_eq!(
        fixed,
        "unsafe extern(struct { lib = \"p\" }, \"n\") static d: fn() -> ();"
    );
}
