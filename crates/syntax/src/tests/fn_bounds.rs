//! Fn bounds (`F: Fn(A) -> R`) in a generic binder.

use super::*;

#[test]
fn fn_bound_parses_as_its_own_node() {
    check(
        "static f = fn::<F: unsafe Fn(usize) -> u8>() -> () { () };",
        expect![[r#"
            SOURCE_FILE@0..58
              STATIC_ITEM@0..58
                ITEM_HEAD@0..6
                  STATIC_KW@0..6 "static"
                WHITESPACE@6..7 " "
                NAME@7..8
                  IDENT@7..8 "f"
                WHITESPACE@8..9 " "
                EQ@9..10 "="
                WHITESPACE@10..11 " "
                FN_LITERAL@11..57
                  FN_KW@11..13 "fn"
                  GENERIC_PARAM_LIST@13..42
                    COLON2@13..15 "::"
                    L_ANGLE@15..16 "<"
                    TYPE_PARAM@16..41
                      NAME@16..17
                        IDENT@16..17 "F"
                      COLON@17..18 ":"
                      WHITESPACE@18..19 " "
                      FN_BOUND@19..41
                        UNSAFE_KW@19..25 "unsafe"
                        WHITESPACE@25..26 " "
                        NAME_REF@26..28
                          IDENT@26..28 "Fn"
                        PARAM_LIST@28..35
                          L_PAREN@28..29 "("
                          PARAM@29..34
                            PATH_TYPE@29..34
                              NAME_REF@29..34
                                IDENT@29..34 "usize"
                          R_PAREN@34..35 ")"
                        WHITESPACE@35..36 " "
                        RET_TYPE@36..41
                          THIN_ARROW@36..38 "->"
                          WHITESPACE@38..39 " "
                          PATH_TYPE@39..41
                            NAME_REF@39..41
                              IDENT@39..41 "u8"
                    R_ANGLE@41..42 ">"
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
                  BLOCK_EXPR@51..57
                    L_BRACE@51..52 "{"
                    WHITESPACE@52..53 " "
                    UNIT_EXPR@53..55
                      L_PAREN@53..54 "("
                      R_PAREN@54..55 ")"
                    WHITESPACE@55..56 " "
                    R_BRACE@56..57 "}"
                SEMICOLON@57..58 ";"
        "#]],
    );
}

#[test]
fn a_parameter_list_on_a_non_fn_bound_is_rejected() {
    let parse = crate::parse("static f = fn::<G: Wrap(usize)>() -> () { () };");
    let messages: Vec<_> = parse.errors().iter().map(|e| e.message.as_str()).collect();
    assert_eq!(messages, ["only `Fn` takes a parameter list in a bound"]);
}

#[test]
fn bare_fn_bound_is_fixed_to_take_a_parameter_list() {
    let text = "static f = fn::<F: Fn>(f: F) -> () { () };";
    let parse = crate::parse(text);
    let error = &parse.errors()[0];
    assert_eq!(
        error.message,
        "a fn bound writes its parameters and return type: `Fn(A) -> R`"
    );
    let fix = error.fix.as_ref().expect("expected a fix");
    assert_eq!(
        apply_fix(text, fix),
        "static f = fn::<F: Fn() -> ()>(f: F) -> () { () };"
    );
}

#[test]
fn a_trait_named_fn_is_rejected() {
    let parse = crate::parse("trait Fn = requires { };");
    let messages: Vec<_> = parse.errors().iter().map(|e| e.message.as_str()).collect();
    assert_eq!(
        messages,
        ["`Fn` is the language's fn bound, so no trait can take its name"]
    );
}

#[test]
fn fn_type_as_a_bound_is_fixed_to_fn_bound() {
    let text = "static f = fn::<F: fn(usize) -> usize>(f: F) -> usize { f(1) };";
    let parse = crate::parse(text);
    let fix = parse
        .errors()
        .iter()
        .find_map(|e| e.fix.as_ref())
        .expect("expected the fn-type-as-bound fix");
    assert_eq!(fix.label, "Write `Fn`");
    assert_eq!(
        apply_fix(text, fix),
        "static f = fn::<F: Fn(usize) -> usize>(f: F) -> usize { f(1) };"
    );
}
