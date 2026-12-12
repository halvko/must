use base_db::{RootDatabase, SourceFile};
use expect_test::{Expect, expect};

/// hir's diagnostics of `text`, then its layout errors, the order an editor
/// shows them in.
fn render_diagnostics(text: &str) -> String {
    let db = RootDatabase::default();
    let file = SourceFile::new(&db, "test.must".to_owned(), text.to_owned());
    (hir::file_diagnostics(&db, file).into_iter())
        .chain(crate::diagnostics(&db, file).iter().cloned())
        .map(|d| format!("{:?}: {}\n", d.range, d.message))
        .collect()
}

fn check_diagnostics(text: &str, expect: Expect) {
    expect.assert_eq(&render_diagnostics(text));
}

/// `text` once the layout fix labelled `label` is applied.
fn apply_fix(text: &str, label: &str) -> String {
    let db = RootDatabase::default();
    let file = SourceFile::new(&db, "test.must".to_owned(), text.to_owned());
    let fix = (crate::diagnostics(&db, file).iter())
        .find_map(|d| d.fix.clone().filter(|fix| fix.label == label))
        .unwrap_or_else(|| panic!("no fix labelled {label:?}"));
    let mut edits = fix.edits;
    edits.sort_by_key(|edit| std::cmp::Reverse(edit.range.start()));
    let mut out = text.to_owned();
    for edit in edits {
        out.replace_range(std::ops::Range::<usize>::from(edit.range), &edit.insert);
    }
    out
}

#[test]
fn the_data_model_sizes_pointers_and_usize() {
    let db = RootDatabase::default();
    let text = r#"
type Iovec = struct(ordered) { len: usize, buf: u8.&raw };
"#;
    let file = SourceFile::new(&db, "test.must".to_owned(), text.to_owned());
    let item = hir::file_item_ids(&db, file)[0];
    let iovec = hir::Ty::Named(hir::NamedTy::plain(hir::item_loc(&db, item)));
    let layout = |model| crate::fixed_layout(&db, &iovec, model).unwrap().clone();
    let wasm32 = layout(crate::DataModel::ILP32);
    let native = layout(crate::DataModel::LP64);
    // The offsets follow declaration order, not name order.
    assert_eq!(
        (wasm32.size, wasm32.align, wasm32.offsets),
        (8, 4, vec![("len".to_owned(), 0), ("buf".to_owned(), 4)])
    );
    assert_eq!(
        (native.size, native.align, native.offsets),
        (16, 8, vec![("len".to_owned(), 0), ("buf".to_owned(), 8)])
    );
}

#[test]
fn an_ordered_struct_holds_fixed_layout_fields() {
    check_diagnostics(
        r#"
type Errno = enum(ordered, u16) { Success, TooBig };
type Iovec = struct(ordered) { buf: u8.&raw, len: usize };
type Header = struct(ordered)::<T, const N: usize> {
    flag: bool,
    errno: Errno,
    iov: [Iovec; 2],
    name: [u8; N],
    next: T.&raw,
};
"#,
        expect![[r#""#]],
    );
}

/// An `ordered` type has a layout on the build target or is refused where
/// it is declared: on the field too large by itself, else on the struct.
/// A type that holds a refused declaration is not refused again; a
/// generic instance is refused on the field that wrote its arguments.
#[test]
fn an_ordered_struct_past_the_address_space_is_refused() {
    check_diagnostics(
        r#"
type Field = struct(ordered) { a: [[u8; 65536]; 65536], b: u8 };
type Sum = struct(ordered) { a: [[u8; 65536]; 32768], b: [[u8; 65536]; 32768] };
type Holder = struct(ordered) { field: Field, sums: [Sum; 2] };
type Edge = struct(ordered) { a: [[u8; 65535]; 65536], b: u8 };
type Past64 = struct(ordered) { a: [[[u8; 4294967295]; 4294967295]; 2] };
type Buf = struct(ordered)::<const N: usize> { data: [u8; N], tail: u8 };
type Instance = struct(ordered) { buf: Buf::<4294967295> };
"#,
        expect![[r#"
            35..55: `[[u8; 65536]; 65536]` does not fit the 32-bit target's address space
            83..92: `Sum` does not fit the 32-bit target's address space
            310..345: `[[u8; 4294967295]; 4294967295]` does not fit the 32-bit target's address space
            462..479: `Buf::<4294967295>` does not fit the 32-bit target's address space
        "#]],
    );
}

#[test]
fn a_field_without_a_fixed_layout_is_refused() {
    check_diagnostics(
        r#"
type Plain = struct { a: u8 };
type Bad = struct(ordered)::<T> {
    text: str,
    letter: char,
    plain: Plain,
    plains: [Plain; 2],
    value: T,
    borrow: u8.&,
};
"#,
        expect![[r#"
            170..171: a safe borrow must name its region (`T.&::<@a>`); regions are not elided in a signature yet
            76..79: `str` has no fixed layout; a field of an `ordered` struct is an integer, `bool`, a raw pointer, an `ordered` type or an array of them
            93..97: `char` has no fixed layout; a field of an `ordered` struct is an integer, `bool`, a raw pointer, an `ordered` type or an array of them
            110..115: `Plain` has no fixed layout; a field of an `ordered` struct is an integer, `bool`, a raw pointer, an `ordered` type or an array of them
            129..139: `Plain` has no fixed layout; a field of an `ordered` struct is an integer, `bool`, a raw pointer, an `ordered` type or an array of them
            152..153: `T` has no fixed layout; a type parameter reaches an `ordered` struct only through a raw pointer
            167..171: `u8.&` has no fixed layout; a field of an `ordered` struct is an integer, `bool`, a raw pointer, an `ordered` type or an array of them
        "#]],
    );
}

#[test]
fn an_ordered_enum_tag_is_an_integer_wide_enough() {
    check_diagnostics(
        r#"
type A = enum(ordered, bool) { X, Y };
type B = enum(ordered, i8) { X, Y };
"#,
        expect![[r#"
            24..28: an `ordered` enum's tag is an integer type, and `bool` is not one
        "#]],
    );
}

#[test]
fn an_extern_signature_takes_words_by_value() {
    check_diagnostics(
        r#"
type Iovec = struct(ordered) { buf: u8.&raw, len: usize };
type Errno = enum(ordered, u16) { Success, TooBig };
type Plain = struct { a: u8 };
unsafe extern(struct { lib = "c" }) static fd_read: unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> Errno;
unsafe extern(struct { lib = "c" }) static by_value: unsafe fn(Iovec, Plain, [u8; 2], str, bool, fn(u8) -> u8, struct {}) -> Plain;
"#,
        expect![[r#"
            315..320: an `ordered` struct crosses an `extern` signature by pointer: `Iovec.&raw`
            322..327: `Plain` cannot cross an `extern` signature by value; integers, `bool`, pointers and `ordered` enums can
            329..336: `[u8; 2]` cannot cross an `extern` signature by value; integers, `bool`, pointers and `ordered` enums can
            338..341: `str` cannot cross an `extern` signature by value; integers, `bool`, pointers and `ordered` enums can
            349..361: `fn(u8) -> u8` cannot cross an `extern` signature by value; integers, `bool`, pointers and `ordered` enums can
            363..372: `struct {}` cannot cross an `extern` signature by value; integers, `bool`, pointers and `ordered` enums can
            377..382: `Plain` cannot cross an `extern` signature by value; integers, `bool`, pointers and `ordered` enums can
        "#]],
    );
}

#[test]
fn the_fix_for_an_ordered_struct_by_value_writes_it_behind_a_raw_pointer() {
    let text = r#"
type Iovec = struct(ordered) { len: usize };
unsafe extern(struct { lib = "c" }) static f: unsafe fn(Iovec) -> ();
"#;
    expect![[r#"

        type Iovec = struct(ordered) { len: usize };
        unsafe extern(struct { lib = "c" }) static f: unsafe fn(Iovec.&raw) -> ();
    "#]]
    .assert_eq(&apply_fix(text, "Pass it by pointer"));
}

#[test]
fn a_tag_numbers_its_variants_from_zero() {
    let variants = |n: usize| {
        (0..n)
            .map(|i| format!("V{i}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let text = format!(
        r#"
type Fits = enum(ordered, i8) {{ {} }};
type Over = enum(ordered, i8) {{ {} }};
"#,
        variants(128),
        variants(129)
    );
    let diagnostics = render_diagnostics(&text);
    expect![[r#"
        `i8` numbers at most 128 variants, and this enum has 129
    "#]]
    .assert_eq(&diagnostics[diagnostics.find(' ').unwrap() + 1..]);
}

#[test]
fn an_ordered_struct_holding_itself_has_no_size() {
    check_diagnostics(
        r#"
type A = struct(ordered) { next: A };
type B = struct(ordered) { c: C };
type C = struct(ordered) { b: B };
"#,
        expect![[r#"
            34..35: `A` holds itself by value through `next`, so it has no size
            69..70: `B` holds itself by value through `c`, so it has no size
            104..105: `C` holds itself by value through `b`, so it has no size
        "#]],
    );
}

#[test]
fn a_tagless_ordered_enum_has_one_error() {
    check_diagnostics(
        r#"
type E = enum(ordered) { A, B };
unsafe extern(struct { lib = "c" }) static f: unsafe fn(E) -> E;
"#,
        expect![[r#"
            14..23: an `ordered` enum names its tag type: `enum(ordered, u8)`
        "#]],
    );
}

/// No rule gives a type that holds itself by value a size, so every struct
/// and enum is refused one, plain or `ordered`, generic or not.
#[test]
fn a_type_holding_itself_by_value_has_no_size() {
    check_diagnostics(
        r#"
type P = struct { next: P, x: u32 };
type Wrap = struct::<T> { t: T };
type Q = struct { w: Wrap::<Q> };
type List = enum { Cons(u32, List), Nil };
type Tree = struct { kids: [Tree; 2] };
type Fine = struct { next: Fine.&raw, list: Wrap::<Fine.&raw> };
type Opt = enum::<T> { Some(T), None };
type Pair = struct::<A, B> { a: A, b: B };
type Twice = enum { C(Pair::<Opt::<u8>, Opt::<Twice>>), N };
type Node = enum { Leaf, Branch(struct { l: Opt::<u8>, r: Opt::<Node> }) };
type Nested = enum { C(Opt::<Opt::<Nested>>), N };
"#,
        expect![[r#"
            25..26: `P` holds itself by value through `next`, so it has no size
            93..102: `Q` holds itself by value through `w`, so it has no size
            135..139: `List` holds itself by value through `Cons`, so it has no size
            176..185: `Tree` holds itself by value through `kids`, so it has no size
            359..390: `Twice` holds itself by value through `C`, so it has no size
            430..469: `Node` holds itself by value through `Branch`, so it has no size
            497..517: `Nested` holds itself by value through `C`, so it has no size
        "#]],
    );
}

/// A cycle of any length is found, however deep a mention nests, and a type
/// that grows as it holds itself is answered without expanding it.
#[test]
fn self_holding_is_judged_over_declarations_not_instances() {
    let ring: String = (0..34)
        .map(|i| format!("type A{i} = struct {{ x: A{} }};\n", (i + 1) % 34))
        .collect();
    let nested = (0..33).fold("Deep".to_owned(), |inner, _| format!("Opt::<{inner}>"));
    let text = format!(
        r#"
type Opt = enum::<T> {{ Some(T), None }};
type Deep = enum {{ C({nested}), N }};
type K = enum::<T> {{ X(K::<[T; 1]>), Y(K::<[T; 2]>) }};
type HoldsK = struct {{ k: K::<u8> }};
{ring}"#
    );
    let rendered = render_diagnostics(&text);
    let refused: Vec<&str> = (rendered.lines())
        .filter_map(|line| line.split('`').nth(1))
        .collect();
    let mut expected = vec!["Deep", "K", "K"];
    let ring_names: Vec<String> = (0..34).map(|i| format!("A{i}")).collect();
    expected.extend(ring_names.iter().map(String::as_str));
    assert_eq!(refused, expected, "{rendered}");
}

/// An argument counts only where its declaration holds it by value.
#[test]
fn an_argument_behind_a_pointer_or_unused_is_not_held() {
    check_diagnostics(
        r#"
type W = enum::<T> { A(T.&raw), B };
type Node = struct { w: W::<Node> };
type P = struct::<T> { x: u8 };
type Q = struct { p: P::<Q> };
"#,
        expect![[r#""#]],
    );
}
