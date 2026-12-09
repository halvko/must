//! Raw pointers: address-of, deref and pointer unification.

use super::*;

#[test]
fn raw_pointer_types_infer_and_display() {
    check_infer(
        r#"
static main = fn() -> usize {
    let mut x = 1;
    let p = x.&raw;
    let q = x.&raw;
    unsafe { p.* }
};
"#,
        expect![[r#"
            15..110 'fn() -> usize {  ...': fn() -> usize
            29..110 '{     let mut x =...': usize
            43..44 'x': usize
            47..48 '1': usize
            58..59 'p': usize.&raw
            62..63 'x': usize
            62..68 'x.&raw': usize.&raw
            78..79 'q': usize.&raw
            82..83 'x': usize
            82..88 'x.&raw': usize.&raw
            94..108 'unsafe { p.* }': usize
            101..108 '{ p.* }': usize
            103..104 'p': usize.&raw
            103..106 'p.*': usize
        "#]],
    );
}

#[test]
fn addr_of_needs_no_mut_root() {
    // `.&raw` of a non-`mut` local, or of a field of one, is legal; a write
    // through it is UB the interpreter detects, not a checker error.
    check_diagnostics(
        "static main = fn { let x: usize = 1; let r = struct { a: usize = 1 }; let p = x.&raw; let q = r.a.&raw; };",
        expect![[r#""#]],
    );
}

#[test]
fn addr_of_items_is_fine() {
    check_diagnostics(
        "static s = 7;\nconst c = 8;\nstatic main = fn { let p = s.&raw; let q = c.&raw; };",
        expect![[r#"
            11..12: cannot infer the type of this number: it has no defining use — add a type annotation
            24..25: cannot infer the type of this number: it has no defining use — add a type annotation
            54..55: not enough information to infer the type of `s`; add a type annotation to its definition (defined here at 7..8)
            70..71: not enough information to infer the type of `c`; add a type annotation to its definition (defined here at 20..21)
        "#]],
    );
}

/// A non-place `.&raw` operand materializes (M12) rather than erroring —
/// the only diagnostic left here is unrelated, the literal's own type
/// needing an annotation.
#[test]
fn addr_of_a_non_place_materializes() {
    check_diagnostics(
        "static main = fn { let p = 3.&raw; };",
        expect![[r#"
            27..28: cannot infer the type of this number: it has no defining use — add a type annotation
        "#]],
    );
}

#[test]
fn safe_borrow_expr_lowers_and_infers() {
    // `.&`/`.&mut` in expression position mint their own region variable
    // (no turbofish needed) and lower cleanly.
    check_diagnostics(
        "static main = fn { let mut x = 1; let a = x.&; let b = x.&mut; };",
        expect![[r#"
            31..32: cannot infer the type of this number: it has no defining use — add a type annotation
        "#]],
    );
}

#[test]
fn safe_borrow_type_without_a_region_is_reported() {
    // `T.&`/`T.&mut` in a field type is a SIGNATURE position: elision is
    // deferred, so an unannotated region is reported, not guessed.
    check_diagnostics(
        "type Bad = struct { r: usize.& };",
        expect![[r#"
            29..30: a safe borrow must name its region (`T.&::<@a>`); regions are not elided in a signature yet
        "#]],
    );
}

#[test]
fn addr_of_through_a_deref_works_inside_unsafe() {
    check_diagnostics(
        "static main = fn { let mut x = 1; let p = x.&raw; let q = unsafe { p.*.&raw }; };",
        expect![[r#"
            31..32: cannot infer the type of this number: it has no defining use — add a type annotation
        "#]],
    );
}

#[test]
fn addr_of_through_a_deref_still_requires_unsafe() {
    // The deref rule is uniform: the deref inside a `.&raw` place needs
    // `unsafe` like any other deref site.
    check_diagnostics(
        "static main = fn { let mut x = 1; let p = x.&raw; let q = p.*.&raw; };",
        expect![[r#"
            31..32: cannot infer the type of this number: it has no defining use — add a type annotation
            58..61: dereferencing a raw pointer requires an `unsafe { ... }` block
        "#]],
    );
}

#[test]
fn addr_of_through_any_pointer_is_fine() {
    // Through a raw pointer, and through a SHARED borrow: the address
    // carries no write permission of its own. A write through it lands
    // on the borrow's frozen aliasing node, which the interpreter
    // detects.
    check_diagnostics(
        r#"
static f = fn::<@a>(b: struct { a: usize }.&::<@a>) -> usize.&raw { b.*.a.&raw };
static main = fn {
    let mut r = struct { a = 1 };
    let p = r.&raw;
    let q = unsafe { p.*.a.&raw };
};
"#,
        expect![[r#"
            131..132: cannot infer the type of this number: it has no defining use — add a type annotation
        "#]],
    );
}

#[test]
fn addr_of_through_a_deref_types_as_the_projected_pointee() {
    check_infer(
        r#"
static main = fn {
    let mut r = struct { a = 1, b = 2 };
    let p = r.&raw;
    let q = unsafe { p.*.a.&raw };
};
"#,
        expect![[r#"
            15..117 'fn {     let mut ...': fn()
            18..117 '{     let mut r =...': ()
            32..33 'r': struct { a: {number}, b: {number} }
            36..59 'struct { a = 1, b...': struct { a: {number}, b: {number} }
            49..50 '1': {number}
            56..57 '2': {number}
            69..70 'p': struct { a: {number}, b: {number} }.&raw
            73..74 'r': struct { a: {number}, b: {number} }
            73..79 'r.&raw': struct { a: {number}, b: {number} }.&raw
            89..90 'q': {number}.&raw
            93..114 'unsafe { p.*.a.&r...': {number}.&raw
            100..114 '{ p.*.a.&raw }': {number}.&raw
            102..103 'p': struct { a: {number}, b: {number} }.&raw
            102..105 'p.*': struct { a: {number}, b: {number} }
            102..107 'p.*.a': {number}
            102..112 'p.*.a.&raw': {number}.&raw
        "#]],
    );
}

#[test]
fn deref_outside_unsafe_errors() {
    check_diagnostics(
        "static main = fn() -> usize { let mut x = 1; let p = x.&raw; p.* };",
        expect![[r#"
            61..64: dereferencing a raw pointer requires an `unsafe { ... }` block
        "#]],
    );
}

#[test]
fn an_operation_outside_unsafe_offers_the_block() {
    // A block's tail is wrapped as it stands.
    let fixed = apply_fix(
        "static main = fn(p: usize.&raw) -> usize { p.* };",
        "Wrap in `unsafe { }`",
    );
    assert!(fixed.contains("{ unsafe { p.* } }"), "fixed: {fixed}");
    check_diagnostics(&fixed, expect![[r#""#]]);
    // A write wraps its whole statement: wrapping the place alone would
    // make it a value.
    let fixed = apply_fix(
        "static main = fn(p: struct { a: usize }.&raw) { p.*.a = 2; };",
        "Wrap in `unsafe { }`",
    );
    assert!(
        fixed.contains("{ unsafe { p.*.a = 2; } }"),
        "fixed: {fixed}"
    );
    check_diagnostics(&fixed, expect![[r#""#]]);
    // An operand is wrapped alone, not the expression around it.
    let fixed = apply_fix(
        "static main = fn(p: usize.&raw) -> usize { let x = p.* + 1; x };",
        "Wrap in `unsafe { }`",
    );
    assert!(
        fixed.contains("let x = unsafe { p.* } + 1;"),
        "fixed: {fixed}"
    );
    check_diagnostics(&fixed, expect![[r#""#]]);
    // A place read is wrapped whole, so only the field is copied out.
    let fixed = apply_fix(
        "static main = fn(p: struct { a: usize }.&raw) -> usize { p.*.a + 1 };",
        "Wrap in `unsafe { }`",
    );
    assert!(fixed.contains("{ unsafe { p.*.a } + 1 }"), "fixed: {fixed}");
    check_diagnostics(&fixed, expect![[r#""#]]);
    // A call is wrapped as an expression; its statement keeps its `;`.
    let fixed = apply_fix(
        r#"
static f = fn (p: usize.&raw) {
    dealloc_array(p, 1);
};
"#,
        "Wrap in `unsafe { }`",
    );
    assert!(
        fixed.contains("    unsafe { dealloc_array(p, 1) };"),
        "fixed: {fixed}"
    );
    check_diagnostics(&fixed, expect![[r#""#]]);
}

#[test]
fn the_unsafe_wrap_never_swallows_the_branches_around_the_operation() {
    // Wrapping the whole `if` would vouch for both branches too.
    let fixed = apply_fix(
        "static main = fn(p: usize.&raw) -> usize { if p.* == 0 { 1 } else { 2 } };",
        "Wrap in `unsafe { }`",
    );
    assert!(
        fixed.contains("{ if unsafe { p.* } == 0 { 1 } else { 2 } }"),
        "fixed: {fixed}"
    );
    check_diagnostics(&fixed, expect![[r#""#]]);
    let fixed = apply_fix(
        "static main = fn(p: usize.&raw) -> usize { match p.* { 0 => 1, n => n } };",
        "Wrap in `unsafe { }`",
    );
    assert!(
        fixed.contains("{ match unsafe { p.* } { 0 => 1, n => n } }"),
        "fixed: {fixed}"
    );
    check_diagnostics(&fixed, expect![[r#""#]]);
}

#[test]
fn a_wrapped_write_is_closed_off_from_a_statement_that_would_continue_it() {
    // `unsafe { ... }` ends in a brace, so a following `-n`, `(n)` or
    // `[n]` would continue it as an operand; a `;` keeps the two apart.
    for next in ["-n", "(n)", "[n]"] {
        let fixed = apply_fix(
            &format!("static main = fn(p: isize.&raw, n: isize) {{ p.* = 2; {next}; }};"),
            "Wrap in `unsafe { }`",
        );
        assert!(
            fixed.contains(&format!("{{ unsafe {{ p.* = 2; }}; {next}; }}")),
            "fixed: {fixed}"
        );
        assert_eq!(render_diagnostics(&fixed), "", "fixed: {fixed}");
    }
    // Any other next statement needs no `;`.
    let fixed = apply_fix(
        "static main = fn(p: isize.&raw, n: isize) { p.* = 2; let m = n; };",
        "Wrap in `unsafe { }`",
    );
    assert!(
        fixed.contains("{ unsafe { p.* = 2; } let m = n; }"),
        "fixed: {fixed}"
    );
    check_diagnostics(&fixed, expect![[r#""#]]);
}

/// The wrap follows the place through every spelling of it, so the block
/// never copies a value out of a place it should have left whole.
#[test]
fn the_unsafe_wrap_keeps_a_place_whole() {
    let cases = [
        // An index base.
        (
            "static main = fn(p: [usize; 2].&raw) -> usize { p.*[0] + 1 };",
            "{ unsafe { p.*[0] } + 1 }",
        ),
        // An assigned index place wraps its statement.
        (
            "static main = fn(p: [usize; 2].&raw) { p.*[0] = 1; };",
            "{ unsafe { p.*[0] = 1; } }",
        ),
        // Parentheses are part of the place.
        (
            "static main = fn(p: struct { a: usize }.&raw) -> usize { (p.*).a + 1 };",
            "{ unsafe { (p.*).a } + 1 }",
        ),
        // A raw borrow of a field points into the place, not at a copy.
        (
            "static main = fn(p: struct { a: usize }.&raw) -> usize.&raw { p.*.a.&raw };",
            "{ unsafe { p.*.a.&raw } }",
        ),
        // A deref of a deref is one place.
        (
            "static main = fn(p: usize.&raw.&raw) -> usize { p.*.* };",
            "{ unsafe { p.*.* } }",
        ),
    ];
    for (source, wrapped) in cases {
        let fixed = apply_fix_among(source, "Wrap in `unsafe { }`");
        assert!(fixed.contains(wrapped), "fixed: {fixed}");
        assert_eq!(render_diagnostics(&fixed), "", "fixed: {fixed}");
    }
}

/// Every error on one place carries the same wrap, whichever deref it is.
#[test]
fn every_deref_on_a_place_offers_the_same_wrap() {
    let source = "static main = fn(p: usize.&raw.&raw) -> usize { p.*.* };";
    let fixes = fixes_of(source);
    assert_eq!(fixes.len(), 2, "{fixes:?}");
    assert_eq!(fixes[0].edits, fixes[1].edits);
    let fixed = apply_fix_among(source, "Wrap in `unsafe { }`");
    assert!(fixed.contains("{ unsafe { p.*.* } }"), "fixed: {fixed}");
    check_diagnostics(&fixed, expect![[r#""#]]);
}

/// A dot-call on the place keeps it whole too.
#[test]
fn the_unsafe_wrap_keeps_a_called_place_whole() {
    let cases = [(
        r#"
type S = struct { a: usize } with {
    impl Self { get = fn(s: Self) -> usize { let S(struct { a }) = s; a }; }
};
static main = fn(p: S.&raw) -> usize { p.*.get() + 1 };
"#,
        "unsafe { p.*.get() } + 1",
    )];
    for (source, wrapped) in cases {
        let fixed = apply_fix(source, "Wrap in `unsafe { }`");
        assert!(fixed.contains(wrapped), "fixed: {fixed}");
        assert_eq!(render_diagnostics(&fixed), "", "fixed: {fixed}");
    }
}

/// An index operand or a right-hand side would ride along inside the
/// block; one holding an unsafe operation of its own gets no wrap from the
/// place's error, only from its own.
#[test]
fn the_unsafe_wrap_never_vouches_for_another_operation() {
    for (source, wrapped) in [
        (
            "static main = fn(p: [usize; 2].&raw, q: usize.&raw) -> usize { p.*[q.*] };",
            "p.*[unsafe { q.* }]",
        ),
        (
            "static main = fn(p: usize.&raw, q: usize.&raw) { p.* = q.*; };",
            "p.* = unsafe { q.* };",
        ),
        (
            r#"
type S = struct { a: usize } with {
    impl Self { add = fn(s: Self, n: usize) -> usize { n }; }
};
static main = fn(p: S.&raw, q: usize.&raw) -> usize { p.*.add(q.*) };
"#,
            "p.*.add(unsafe { q.* })",
        ),
    ] {
        // Two errors, one fix: the inner operation's own.
        assert_eq!(fixes_of(source).len(), 1, "{:?}", fixes_of(source));
        let fixed = apply_fix_among(source, "Wrap in `unsafe { }`");
        assert!(fixed.contains(wrapped), "fixed: {fixed}");
    }
    // An unsafe call through the place is an operation of its own: the
    // deref's error does not vouch for it, the call's own fix does.
    let source = r#"
type H = struct { go: unsafe fn(usize) -> usize };
static main = fn(h: H.&raw) -> usize { h.*.go(1) };
"#;
    check_diagnostics(
        source,
        expect![[r#"
        91..94: dereferencing a raw pointer requires an `unsafe { ... }` block
        91..100: calling a value of `unsafe fn` type requires an `unsafe { ... }` block
    "#]],
    );
    assert_eq!(fixes_of(source).len(), 1, "{:?}", fixes_of(source));
    let fixed = apply_fix_among(source, "Wrap in `unsafe { }`");
    assert!(fixed.contains("{ unsafe { h.*.go(1) } }"), "fixed: {fixed}");
    check_diagnostics(&fixed, expect![[r#""#]]);
}

/// The wrap of a place ends at a call: a deref of the call's result is
/// another operation, and a call argument is wrapped alone.
#[test]
fn the_unsafe_wrap_ends_at_a_call() {
    // The deref of the call's result keeps its own error.
    let source = r#"
type H = struct { ptr: fn() -> usize.&raw };
static main = fn(h: H.&raw) -> usize { h.*.ptr().* };
"#;
    assert_eq!(fixes_of(source).len(), 1, "{:?}", fixes_of(source));
    let fixed = apply_fix_among(source, "Wrap in `unsafe { }`");
    assert!(
        fixed.contains("{ unsafe { h.*.ptr() }.* }"),
        "fixed: {fixed}"
    );
    let fixed = apply_fix_among(&fixed, "Wrap in `unsafe { }`");
    assert!(
        fixed.contains("{ unsafe { unsafe { h.*.ptr() }.* } }"),
        "fixed: {fixed}"
    );
    check_diagnostics(&fixed, expect![[r#""#]]);
    // An unsafe call's own wrap covers its callee place however it is
    // written, as for the dot-call `h.*.go(1)`.
    let source = r#"
type H = struct { go: unsafe fn(usize) -> usize };
static main = fn(h: H.&raw) -> usize { (h.*.go)(1) };
"#;
    let fixed = fixes_of(source)
        .into_iter()
        .map(|fix| apply_edits(source, fix.edits))
        .find(|fixed| fixed.contains("{ unsafe { (h.*.go)(1) } }"))
        .expect("the call's own wrap");
    check_diagnostics(&fixed, expect![[r#""#]]);
    // A plain call argument wraps alone.
    let fixed = apply_fix(
        "static f = fn(n: usize) -> usize { n }; static main = fn(p: usize.&raw) -> usize { f(p.*) };",
        "Wrap in `unsafe { }`",
    );
    assert!(fixed.contains("f(unsafe { p.* })"), "fixed: {fixed}");
    check_diagnostics(&fixed, expect![[r#""#]]);
}

#[test]
fn deref_inside_unsafe_is_clean() {
    check_diagnostics(
        "static main = fn() -> usize { let mut x = 1; let p = x.&raw; unsafe { p.* } };",
        expect![[r#""#]],
    );
}

#[test]
fn deref_write_outside_unsafe_errors() {
    check_diagnostics(
        "static main = fn { let mut x = 1; let p = x.&raw; p.* = 2; };",
        expect![[r#"
            31..32: cannot infer the type of this number: it has no defining use — add a type annotation
            50..53: dereferencing a raw pointer requires an `unsafe { ... }` block
        "#]],
    );
}

#[test]
fn deref_write_through_a_pointer_to_a_non_mut_local_is_accepted() {
    // The checker does not judge a raw write's permission (#183): the
    // write is UB, detected by the interpreter, which mints `x` read-only.
    check_diagnostics(
        "static main = fn { let x: usize = 1; let p = x.&raw; unsafe { p.* = 2; } };",
        expect![[r#""#]],
    );
}

#[test]
fn deref_write_into_a_pointee_field_works() {
    check_diagnostics(
        "static main = fn { let mut r = struct { a = 1 }; let p = r.&raw; unsafe { p.*.a = 2; } };",
        expect![[r#"
            44..45: cannot infer the type of this number: it has no defining use — add a type annotation
        "#]],
    );
}

#[test]
fn deref_write_into_a_pointee_field_still_requires_unsafe() {
    check_diagnostics(
        "static main = fn { let mut r = struct { a = 1 }; let p = r.&raw; p.*.a = 2; };",
        expect![[r#"
            44..45: cannot infer the type of this number: it has no defining use — add a type annotation
            65..68: dereferencing a raw pointer requires an `unsafe { ... }` block
        "#]],
    );
}

#[test]
fn deref_write_needs_no_mut_binding_on_the_pointer() {
    // `p` itself is not `mut` — writing through it does not reassign it,
    // for projected targets exactly like for `p.* = v;`.
    check_diagnostics(
        "static main = fn { let mut r = struct { a = 1 }; let p = r.&raw; unsafe { p.*.a = 2; }; let x = p; };",
        expect![[r#"
            44..45: cannot infer the type of this number: it has no defining use — add a type annotation
        "#]],
    );
}

#[test]
fn pointee_field_reads_work() {
    check_diagnostics(
        "static main = fn() -> usize { let mut r = struct { a = 1, b = 2 }; let p = r.&raw; unsafe { p.*.a + p.*.b } };",
        expect![[r#""#]],
    );
}

#[test]
fn raw_pointers_have_one_kind() {
    // `x.&raw` of a `mut` and a non-`mut` root are the same type.
    check_diagnostics(
        "static f = fn(p: usize.&raw) {};\nstatic main = fn { let mut x: usize = 1; let y: usize = 2; f(x.&raw); f(y.&raw); };",
        expect![""],
    );
}

#[test]
fn raw_pointer_pointee_must_match_exactly() {
    check_diagnostics(
        r#"static main = fn { let mut x = 1; let p: str.&raw = x.&raw; };"#,
        expect![[r#"
            52..58: type mismatch: expected `str.&raw`, found `{number}.&raw` (expected `str.&raw` because of this annotation at 41..49)
        "#]],
    );
}

#[test]
fn raw_pointer_does_not_coerce_to_pointee() {
    check_diagnostics(
        "static main = fn { let mut x = 1; let y: usize = x.&raw; };",
        expect![[r#"
            49..55: type mismatch: expected `usize`, found `{number}.&raw` (expected `usize` because of this annotation at 41..46)
        "#]],
    );
}

#[test]
fn deref_of_a_non_pointer_errors() {
    check_diagnostics(
        "static main = fn { let x = 1; unsafe { x.*; } };",
        expect![[r#"
            27..28: cannot infer the type of this number: it has no defining use — add a type annotation
            39..40: cannot determine the type of this expression; add a type annotation
        "#]],
    );
}

#[test]
fn pointer_equality_is_legal_and_safe() {
    check_diagnostics(
        "static main = fn() -> bool { let mut x = 1; x.&raw == x.&raw };",
        expect![[r#"
            41..42: cannot infer the type of this number: it has no defining use — add a type annotation
        "#]],
    );
}

#[test]
fn addresses_are_refused_in_const_contexts() {
    // An address exists only once the program runs: reading one and
    // following one are both refused; `with_addr` is pure.
    check_diagnostics(
        r#"
static a = const {
    let x: usize = 1;
    x.&raw.expose()
};
static b = const fn () -> () { let p: usize.&raw = unsafe { from_addr(8) }; };
static ok = const {
    let x: usize = 1;
    let p = unsafe { x.&raw.with_addr(x.&raw) };
    x
};
"#,
        expect![[r#"
            46..59: cannot call `expose` during compile-time evaluation: addresses exist only when the program runs (this `const` block is a const context at 12..17)
            125..134: cannot call `from_addr` during compile-time evaluation: addresses exist only when the program runs (this `const fn` is always a const context at 76..81)
        "#]],
    );
}

#[test]
fn expose_is_a_member_of_every_raw_pointer() {
    check_infer(
        r#"
static f = fn (p: u8.&raw, q: struct { a: bool }.&raw) {
    let a = p.expose();
    let b = q.expose();
    let r = unsafe { p.with_addr(p) };
};
"#,
        expect![[r#"
            12..146 'fn (p: u8.&raw, q...': fn(u8.&raw, struct { a: bool }.&raw)
            16..17 'p': u8.&raw
            28..29 'q': struct { a: bool }.&raw
            56..146 '{     let a = p.e...': ()
            66..67 'a': usize
            70..71 'p': u8.&raw
            70..78 'p.expose': fn(u8.&raw) -> usize
            70..80 'p.expose()': usize
            90..91 'b': usize
            94..95 'q': struct { a: bool }.&raw
            94..102 'q.expose': fn(struct { a: bool }.&raw) -> usize
            94..104 'q.expose()': usize
            114..115 'r': u8.&raw
            118..143 'unsafe { p.with_a...': u8.&raw
            125..143 '{ p.with_addr(p) }': u8.&raw
            127..128 'p': u8.&raw
            127..138 'p.with_addr': unsafe fn(u8.&raw, u8.&raw) -> u8.&raw
            127..141 'p.with_addr(p)': u8.&raw
            139..140 'p': u8.&raw
        "#]],
    );
}

#[test]
fn cast_is_a_safe_member_of_every_raw_pointer() {
    // The new pointee comes from the turbofish or from the expected type.
    check_infer(
        r#"
static f = fn (p: [u8; 4].&raw) {
    let a = p.cast::<u8>();
    let b: bool.&raw = a.cast();
};
"#,
        expect![[r#"
            12..97 'fn (p: [u8; 4].&r...': fn([u8; 4].&raw)
            16..17 'p': [u8; 4].&raw
            33..97 '{     let a = p.c...': ()
            43..44 'a': u8.&raw
            47..48 'p': [u8; 4].&raw
            47..59 'p.cast::<u8>': fn([u8; 4].&raw) -> u8.&raw
            47..61 'p.cast::<u8>()': u8.&raw
            71..72 'b': bool.&raw
            86..87 'a': u8.&raw
            86..92 'a.cast': fn(u8.&raw) -> bool.&raw
            86..94 'a.cast()': bool.&raw
        "#]],
    );
}

#[test]
fn cast_is_only_a_member_of_raw_pointers() {
    check_diagnostics(
        r#"
static f = fn (x: usize) {
    let r = x.&;
    let a = r.cast::<u8>();
    let b = x.cast::<u8>();
};
"#,
        expect![[r#"
            57..71: no field or member `cast` on `usize`
            85..99: no field or member `cast` on `usize`
        "#]],
    );
}
