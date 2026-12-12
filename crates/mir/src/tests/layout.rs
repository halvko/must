//! Layout calls: lowering asks the `layout` crate each `size_of`,
//! `align_of` and `offset_of` and keeps the question (T25, X19); one it
//! cannot answer is a diagnostic at the mention and a trap at the call.

use super::*;

/// The diagnostics of `text`, hir's then lowering's, with their ranges.
fn check_layout_answers(text: &str, expect: Expect) {
    let db = RootDatabase::default();
    let file = SourceFile::new(&db, "test.must".to_owned(), text.to_owned());
    let mut rendered = String::new();
    for diag in hir::file_diagnostics(&db, file)
        .into_iter()
        .chain(::layout::diagnostics(&db, file).iter().cloned())
    {
        rendered.push_str(&format!("{:?}: {}\n", diag.range, diag.message));
    }
    for item in hir::all_checkable_items(&db, file) {
        let (_, source_map) = hir::body_with_source_map(&db, item);
        for diag in &crate::mir_lowered(&db, item).diagnostics {
            if let Some(ptr) = source_map.node_for_expr(diag.expr()) {
                rendered.push_str(&format!("{:?}: {}\n", ptr.text_range(), diag.message()));
            }
        }
    }
    expect.assert_eq(&rendered);
}

#[test]
fn layout_calls_measure_an_ordered_type() {
    check_layout_answers(
        r#"
type Iovec = struct(ordered) { buf: u8.&raw, len: usize };
type Errno = enum(ordered, u16) { Success, TooBig };
type Plain = struct { a: u8 };
static fine = fn () -> usize {
    size_of::<Iovec>() + align_of::<Errno>() + offset_of::<Iovec, "len">()
};
static plain = fn () -> usize { size_of::<Plain>() };
static scalar = fn () -> usize { size_of::<u32>() };
static generic = fn::<T> () -> usize { size_of::<T>() };
static no_field = fn () -> usize { offset_of::<Iovec, "cap">() };
static enum_field = fn () -> usize { offset_of::<Errno, "Success">() };
type Loop = struct(ordered) { next: Loop };
static looped = fn () -> usize { size_of::<Loop>() };
"#,
        expect![[r#"
            591..595: `Loop` holds itself by value through `next`, so it has no size
            285..301: `size_of` measures an `ordered` type, and `Plain` is not one
            340..354: `size_of` measures an `ordered` type, and `u32` is not one
            399..411: `size_of` measures an `ordered` type, and `T` is not one
            452..477: `Iovec` has no field `cap`
            520..549: `Errno` has no field `Success`
            632..647: `Loop` holds itself by value, so it has no size
        "#]],
    );
}

#[test]
fn a_layout_answer_fits_the_targets_usize() {
    // wasm32's `usize` is 32 bits: a type of 4GiB has no size there.
    check_layout_answers(
        r#"
type Huge = struct(ordered) { a: [[u8; 65536]; 65536], b: u8 };
type Edge = struct(ordered) { a: [[u8; 65535]; 65536], b: u8 };
static huge = fn () -> usize { offset_of::<Huge, "b">() };
static huge_a = fn () -> usize { offset_of::<Huge, "a">() + align_of::<Huge>() };
static edge = fn () -> usize { offset_of::<Edge, "b">() };
"#,
        expect![[r#"
            34..54: `[[u8; 65536]; 65536]` does not fit the 32-bit target's address space
            160..182: `[[u8; 65536]; 65536]` does not fit the 32-bit target's address space
            221..243: `[[u8; 65536]; 65536]` does not fit the 32-bit target's address space
            248..264: `[[u8; 65536]; 65536]` does not fit the 32-bit target's address space
        "#]],
    );
}

/// MIR keeps the question, not a number: whoever runs the code answers it
/// on its own target (X19).
#[test]
fn a_layout_call_lowers_to_its_question() {
    check_mir(
        r#"
type Iovec = struct(ordered) { buf: u8.&raw, len: usize };
static f = fn () -> usize { offset_of::<Iovec, "len">() };
"#,
        expect![[r#"
            item Iovec:
            item f:
            fn b0() -> usize {
              _0: usize  // return
              bb0:
                _0 = offset_of::<Iovec, "len">()
                return
            }
            fn b1() -> fn() -> usize {
              _0: fn() -> usize  // return
              bb0:
                _0 = fn b0
                return
            }
        "#]],
    );
}
