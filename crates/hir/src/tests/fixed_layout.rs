//! `extern(ordered)` types: what they may hold, and what crosses an
//! `extern` signature by value.

use super::*;

#[test]
fn an_extern_struct_holds_fixed_layout_fields() {
    check_diagnostics(
        r#"
type Errno = extern(ordered, u16) enum { Success, TooBig };
type Iovec = extern(ordered) struct { buf: u8.&raw, len: usize };
type Header = extern(ordered) struct::<T, const N: usize> {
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

#[test]
fn a_field_without_a_fixed_layout_is_refused() {
    check_diagnostics(
        r#"
type Plain = struct { a: u8 };
type Bad = extern(ordered) struct::<T> {
    text: str,
    letter: char,
    plain: Plain,
    plains: [Plain; 2],
    value: T,
    borrow: u8.&,
};
"#,
        expect![[r#"
            83..86: `str` has no fixed layout; a field of an `extern(ordered)` struct is an integer, `bool`, a raw pointer, an `extern(ordered)` type or an array of them
            100..104: `char` has no fixed layout; a field of an `extern(ordered)` struct is an integer, `bool`, a raw pointer, an `extern(ordered)` type or an array of them
            117..122: `Plain` has no fixed layout; a field of an `extern(ordered)` struct is an integer, `bool`, a raw pointer, an `extern(ordered)` type or an array of them
            136..146: `Plain` has no fixed layout; a field of an `extern(ordered)` struct is an integer, `bool`, a raw pointer, an `extern(ordered)` type or an array of them
            159..160: `T` has no fixed layout; a type parameter reaches an `extern(ordered)` struct only through a raw pointer
            174..178: `u8.&` has no fixed layout; a field of an `extern(ordered)` struct is an integer, `bool`, a raw pointer, an `extern(ordered)` type or an array of them
            177..178: a safe borrow must name its region (`T.&::<@a>`); regions are not elided in a signature yet
        "#]],
    );
}

#[test]
fn an_extern_enum_tag_is_an_integer_wide_enough() {
    check_diagnostics(
        r#"
type A = extern(ordered, bool) enum { X, Y };
type B = extern(ordered, i8) enum { X, Y };
"#,
        expect![[r#"
            26..30: an `extern(ordered)` enum's tag is an integer type, and `bool` is not one
        "#]],
    );
}

#[test]
fn an_extern_signature_takes_words_by_value() {
    check_diagnostics(
        r#"
type Iovec = extern(ordered) struct { buf: u8.&raw, len: usize };
type Errno = extern(ordered, u16) enum { Success, TooBig };
type Plain = struct { a: u8 };
unsafe extern static fd_read: unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> Errno;
unsafe extern static by_value: unsafe fn(Iovec, Plain, [u8; 2], str, bool) -> Plain;
"#,
        expect![[r#"
            285..290: an `extern(ordered)` struct crosses an `extern` signature by pointer: `Iovec.&raw`
            292..297: `Plain` cannot cross an `extern` signature by value; integers, `bool`, pointers and `extern(ordered)` enums can
            299..306: `[u8; 2]` cannot cross an `extern` signature by value; integers, `bool`, pointers and `extern(ordered)` enums can
            308..311: `str` cannot cross an `extern` signature by value; integers, `bool`, pointers and `extern(ordered)` enums can
            322..327: `Plain` cannot cross an `extern` signature by value; integers, `bool`, pointers and `extern(ordered)` enums can
        "#]],
    );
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
type Fits = extern(ordered, i8) enum {{ {} }};
type Over = extern(ordered, i8) enum {{ {} }};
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
fn layout_questions_measure_an_extern_type_they_name() {
    check_diagnostics(
        r#"
type Iovec = extern(ordered) struct { buf: u8.&raw, len: usize };
type Errno = extern(ordered, u16) enum { Success, TooBig };
type Plain = struct { a: u8 };
static fine = fn () -> usize {
    size_of::<Iovec>() + align_of::<Errno>() + offset_of::<Iovec, "len">()
};
static plain = fn () -> usize { size_of::<Plain>() };
static scalar = fn () -> usize { size_of::<u32>() };
static unnamed = fn () -> usize { size_of() };
static open = fn () -> usize { size_of::<_>() };
static value = fn () -> fn() -> usize { size_of::<Iovec> };
static no_field = fn () -> usize { offset_of::<Iovec, "cap">() };
static enum_field = fn () -> usize { offset_of::<Errno, "Success">() };
"#,
        expect![[r#"
            299..315: `size_of` measures an `extern(ordered)` type, and `Plain` is not one
            354..368: `size_of` measures an `extern(ordered)` type, and `u32` is not one
            408..415: `size_of` names the one type it measures: `size_of::<T>()`
            452..464: `size_of` measures a type written in full; `_` leaves it open
            510..526: `size_of` answers where it is called; it is not a value
            565..590: `Iovec` has no field `cap`
            633..662: `Errno` has no field `Success`
        "#]],
    );
}

/// `offset_of` takes the type and the field as generic arguments, the field a
/// string literal. A refused mention adds no call error; an unknown bare name
/// is still reported by name resolution.
#[test]
fn offset_of_names_its_type_and_field_as_generics() {
    check_diagnostics(
        r#"
type Iovec = extern(ordered) struct { buf: u8.&raw, len: usize };
static computed = fn () -> usize { offset_of::<Iovec, const { "len" }>() };
static no_name = fn () -> usize { offset_of::<Iovec>() };
static as_argument = fn () -> usize { offset_of::<Iovec>("len") };
static unresolved = fn () -> usize { offset_of::<Iovec, nope>() };
"#,
        expect![[r#"
            102..137: `offset_of` names its field with a string literal
            177..195: `offset_of` names the type it measures and the field: `offset_of::<T, "field">()`
            239..257: `offset_of` names the type it measures and the field: `offset_of::<T, "field">()`
            305..329: `offset_of` names its field with a string literal
            324..328: unknown type `nope`
        "#]],
    );
}

#[test]
fn the_data_model_sizes_pointers_and_usize() {
    let db = RootDatabase::default();
    let text = r#"
type Iovec = extern(ordered) struct { buf: u8.&raw, len: usize };
"#;
    let file = SourceFile::new(&db, "test.must".to_owned(), text.to_owned());
    let item = crate::file_item_ids(&db, file)[0];
    let iovec = crate::Ty::Named(crate::ty::NamedTy::plain(crate::item_loc(&db, item)));
    let layout = |model| crate::fixed_layout::fixed_layout(&db, &iovec, model).unwrap();
    let wasm32 = layout(crate::fixed_layout::DataModel::ILP32);
    let native = layout(crate::fixed_layout::DataModel::LP64);
    // The offsets follow declaration order.
    assert_eq!(
        (wasm32.size, wasm32.align, wasm32.offsets),
        (8, 4, vec![0, 4])
    );
    assert_eq!(
        (native.size, native.align, native.offsets),
        (16, 8, vec![0, 8])
    );
}

#[test]
fn an_extern_struct_holding_itself_has_no_size() {
    check_diagnostics(
        r#"
type A = extern(ordered) struct { next: A };
type B = extern(ordered) struct { c: C };
type C = extern(ordered) struct { b: B };
static a = size_of::<A>();
"#,
        expect![[r#"
            41..42: `A` holds itself by value through `next`, so it has no size
            83..84: `B` holds itself by value through `c`, so it has no size
            125..126: `C` holds itself by value through `b`, so it has no size
            141..153: `A` holds itself by value, so it has no size
        "#]],
    );
}

#[test]
fn a_tagless_extern_enum_has_one_error() {
    check_diagnostics(
        r#"
type E = extern(ordered) enum { A, B };
unsafe extern static f: unsafe fn(E) -> E;
"#,
        expect![[r#"
            10..25: an `extern(ordered)` enum names its tag type: `extern(ordered, u8)`
        "#]],
    );
}
