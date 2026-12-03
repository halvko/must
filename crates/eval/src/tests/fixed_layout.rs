//! `extern(ordered)` types: their layout questions answer constants of the
//! build target, and their values run like any struct or enum.

use super::*;

#[test]
fn layout_questions_answer_the_ordered_layout() {
    check_const(
        r#"
type Iovec = extern(ordered) struct { buf: u8.&raw, len: usize };
type Errno = extern(ordered, u16) enum { Success, TooBig };
type Mixed = extern(ordered) struct { a: u8, errno: Errno, b: u32, c: bool, d: [u16; 3] };
type Outer = extern(ordered) struct { tag: u8, inner: Mixed };
static iovec = [size_of::<Iovec>(), align_of::<Iovec>(), offset_of::<Iovec, "buf">(), offset_of::<Iovec, "len">()];
static errno = [size_of::<Errno>(), align_of::<Errno>()];
static mixed = [
    size_of::<Mixed>(),
    align_of::<Mixed>(),
    offset_of::<Mixed, "a">(),
    offset_of::<Mixed, "errno">(),
    offset_of::<Mixed, "b">(),
    offset_of::<Mixed, "c">(),
    offset_of::<Mixed, "d">(),
];
static outer = [size_of::<Outer>(), offset_of::<Outer, "inner">()];
static in_const = const { size_of::<Iovec>() * 2 };
"#,
        expect![[r#"
            iovec = [16, 8, 0, 8]
            errno = [2, 2]
            mixed = [16, 4, 0, 2, 4, 8, 10]
            outer = [20, 4]
            in_const = 32
        "#]],
    );
}

#[test]
fn extern_values_run_like_any_other() {
    check_run(
        r#"
type Errno = extern(ordered, u16) enum { Success, TooBig };
type Iovec = extern(ordered) struct { buf: u8.&raw, len: usize };
static check = fn (e: Errno) -> usize {
    match e {
        ::Success => 0,
        ::TooBig => 1,
    }
};
static main = fn () -> usize {
    let mut byte: u8 = 7;
    let iov = Iovec(struct { buf = byte.&raw, len = 1 });
    let got = unsafe { iov.buf.* };
    check(Errno::TooBig) + iov.len + usize_of(got)
};
static usize_of = fn (b: u8) -> usize { if b == 7 { 10 } else { 0 } };
"#,
        "main()",
        expect![[r#"
            => 12
        "#]],
    );
}

#[test]
fn a_layout_call_with_an_argument_too_many_traps_with_its_error() {
    check_run(
        r#"
type Iovec = extern(ordered) struct { buf: u8.&raw, len: usize };
static f = fn () -> usize { size_of::<Iovec>(1) };
"#,
        "f()",
        expect![[r#"
            error[Trap]: expected 0 argument(s), found 1
        "#]],
    );
}

#[test]
fn a_broken_offset_of_field_traps_with_its_error() {
    check_run(
        r#"
type Iovec = extern(ordered) struct { buf: u8.&raw, len: usize };
static f = fn () -> usize { offset_of::<Iovec, nope>() };
"#,
        "f()",
        expect![[r#"
            error[Trap]: unknown type `nope`
        "#]],
    );
}

#[test]
fn a_refused_layout_mention_traps_with_its_error() {
    check_run(
        r#"
type Iovec = extern(ordered) struct { buf: u8.&raw, len: usize };
static f = fn () -> usize { offset_of::<Iovec>("len") };
"#,
        "f()",
        expect![[r#"
            error[Trap]: `offset_of` names the type it measures and the field: `offset_of::<T, "field">()`
        "#]],
    );
}
