//! `ordered` types: how a layout call is written. What a declaration may
//! hold is the `layout` crate's (its tests).

use super::*;

/// The checker judges how a layout call is written; what it answers is the
/// `layout` crate's, asked while lowering (mir's `layout` tests).
#[test]
fn layout_questions_name_the_type_they_measure() {
    check_diagnostics(
        r#"
type Iovec = struct(ordered) { buf: u8.&raw, len: usize };
type Errno = enum(ordered, u16) { Success, TooBig };
static fine = fn () -> usize {
    size_of::<Iovec>() + align_of::<Errno>() + offset_of::<Iovec, "len">()
};
static unnamed = fn () -> usize { size_of() };
static open = fn () -> usize { size_of::<_>() };
static value = fn () -> fn() -> usize { size_of::<Iovec> };
"#,
        expect![[r#"
            256..263: `size_of` names the one type it measures: `size_of::<T>()`
            300..312: `size_of` measures a type written in full; `_` leaves it open
            358..374: `size_of` answers where it is called; it is not a value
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
type Iovec = struct(ordered) { buf: u8.&raw, len: usize };
static computed = fn () -> usize { offset_of::<Iovec, const { "len" }>() };
static no_name = fn () -> usize { offset_of::<Iovec>() };
static as_argument = fn () -> usize { offset_of::<Iovec>("len") };
static unresolved = fn () -> usize { offset_of::<Iovec, nope>() };
"#,
        expect![[r#"
            95..130: `offset_of` names its field with a string literal
            170..188: `offset_of` names the type it measures and the field: `offset_of::<T, "field">()`
            232..250: `offset_of` names the type it measures and the field: `offset_of::<T, "field">()`
            298..322: `offset_of` names its field with a string literal
            317..321: unknown type `nope`
        "#]],
    );
}
