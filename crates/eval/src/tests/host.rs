//! `extern` items and the host's `read`.

use super::*;

// ---- the `read` `extern` item — the host byte read ----------------------

#[test]
fn the_host_read_fills_a_byte_buffer_and_answers_the_count() {
    // The whole boundary in one program: a caller-owned buffer, a
    // machine-shaped count, and no text policy anywhere — the bytes come
    // back as bytes.
    check_run_with_input(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> isize;
static f = fn() -> isize {
    match alloc_array::<u8>(8) {
        AllocResult::Ok(p) => {
            let n = unsafe { read(p, 8) };
            let first = unsafe { p.* };
            unsafe { dealloc_array(p, 8); };
            if first == 104 { n } else { 0 - n }
        }
        AllocResult::Err => 0,
    }
};
"#,
        "f()",
        "hi",
        expect![[r#"
            => 2
        "#]],
    );
}

#[test]
fn the_host_read_reports_zero_at_end_of_input() {
    check_run(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> isize;
static f = fn() -> isize {
    match alloc_array::<u8>(4) {
        AllocResult::Ok(p) => {
            let n = unsafe { read(p, 4) };
            unsafe { dealloc_array(p, 4); };
            n
        }
        AllocResult::Err => 0 - 1,
    }
};
"#,
        "f()",
        expect![[r#"
            => 0
        "#]],
    );
}

#[test]
fn an_extern_item_this_host_does_not_provide_is_refused_by_name() {
    // The P01 layer-1 property, stated at run time: a host that does not
    // provide a hook has denied the capability. Saying WHICH one is the
    // whole difference between a refusal and a crash.
    check_run(
        r#"
unsafe extern(struct { lib = "must" }) static launch_missiles: unsafe fn(i64) -> i64;
static f = fn() -> i64 { unsafe { launch_missiles(1) } };
"#,
        "f()",
        expect![[r#"
            error[Runtime]: no host implementation for `must.launch_missiles` (the `extern` item `launch_missiles`); the interpreter provides `must.read`, `wasi_snapshot_preview1.fd_read`, `wasi_snapshot_preview1.fd_write`, `wasi_snapshot_preview1.proc_exit`
        "#]],
    );
}

#[test]
fn an_extern_item_without_its_vouch_traps_with_the_declaration_error() {
    check_run(
        r#"
extern(struct { lib = "must" }) static example: fn() -> ();
static f = fn() -> i64 { print("Hello"); example(); 0 };
"#,
        "f()",
        expect![[r#"
            output: "Hello"
            error[Trap]: declaring an `extern` item is a VOUCH: write `unsafe` before `extern`
        "#]],
    );
}

#[test]
fn a_misplaced_vouch_traps_with_the_declaration_error() {
    check_run(
        r#"
extern(struct { lib = "must" }) unsafe static example: fn() -> i64;
static f = fn() -> i64 { example() };
"#,
        "f()",
        expect![[r#"
            error[Trap]: the markers come first, `unsafe` before `extern`: write `unsafe extern(struct { lib = "must" }) static`
        "#]],
    );
}

#[test]
fn a_doubled_marker_traps_with_the_declaration_error() {
    check_run(
        r#"
unsafe unsafe extern(struct { lib = "must" }) static example: fn() -> i64;
static f = fn() -> i64 { example() };
"#,
        "f()",
        expect![[r#"
            error[Trap]: `unsafe` is written once, not twice
        "#]],
    );
}

#[test]
fn an_unsafe_non_extern_static_traps_when_read() {
    check_run(
        r#"
unsafe static x: i64 = 1;
static f = fn() -> i64 { x };
"#,
        "f()",
        expect![[r#"
            error[Trap]: only an `extern` or `export` item can be `unsafe`: the marker vouches for its declared signature or its exported name
        "#]],
    );
}

#[test]
fn a_safe_typed_extern_item_is_called_with_no_marker_and_still_reaches_the_host() {
    // A `fn`-typed extern item is callable without `unsafe` and still reaches the
    // host's name check.
    check_run(
        r#"
unsafe extern(struct { lib = "must" }) static now: fn() -> i64;
static f = fn() -> i64 { now() };"#,
        "f()",
        expect![[r#"
            error[Runtime]: no host implementation for `must.now` (the `extern` item `now`); the interpreter provides `must.read`, `wasi_snapshot_preview1.fd_read`, `wasi_snapshot_preview1.fd_write`, `wasi_snapshot_preview1.proc_exit`
        "#]],
    );
}

#[test]
fn the_host_read_refuses_a_buffer_shorter_than_the_request() {
    // Judged BEFORE the read runs: a read that consumed input and then
    // trapped would have eaten bytes nobody can get back.
    check_run_with_input(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> isize;
static f = fn() -> i64 {
    match alloc_array::<u8>(2) {
        AllocResult::Ok(p) => unsafe { read(p, 8) },
        AllocResult::Err => 0,
    }
};
"#,
        "f()",
        "hello",
        expect![[r#"
            error[UndefinedBehavior]: `read` out of bounds — the buffer names 8 element(s) from index 0, but the array has 2
              note: allocated here
        "#]],
    );
}

#[test]
fn a_zero_length_host_read_touches_nothing() {
    // The `copy` rule: a zero-length request judges no buffer, so a caller
    // can ask for "however much room is left" without a special case when
    // the answer is none. `0` here is NOT end of input.
    check_run_with_input(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> isize;
static f = fn() -> isize { unsafe { read(dangling::<u8>(), 0) } };
"#,
        "f()",
        "hello",
        expect![[r#"
            => 0
        "#]],
    );
}

#[test]
fn the_host_read_invalidates_a_safe_borrow_of_the_bytes_it_writes() {
    // The host's fill is a WRITE, judged against the aliasing tree like
    // `copy`'s destination range: `m` borrows a byte the read overwrites,
    // so reading through `m` afterwards is detected UB, exactly as it
    // would be after `p.*[3] = v`.
    check_run_with_input(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> isize;
static f = fn() -> u8 {
    let mut a: [u8; 4] = [1, 2, 3, 4];
    let p = a.&raw.cast::<u8>();
    let m = a[3].&mut;
    unsafe { read(p, 4); };
    m.*
};
"#,
        "f()",
        "abcd",
        expect![[r#"
            error[UndefinedBehavior]: read through a borrow that is no longer valid: the value was borrowed again, written through another borrow, or moved away, while this borrow was still live
              note: this borrow was created here
              note: invalidated here — the value was borrowed again, written through another borrow, or moved away
        "#]],
    );
}

#[test]
fn the_host_read_is_fine_with_no_live_borrow_of_the_buffer() {
    // The twin: the same write, with nothing borrowing the range.
    check_run_with_input(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> isize;
static f = fn() -> u8 {
    let mut a: [u8; 4] = [1, 2, 3, 4];
    let p = a.&raw.cast::<u8>();
    unsafe { read(p, 4); };
    unsafe { p.* }
};
"#,
        "f()",
        "abcd",
        expect![[r#"
            => 97
        "#]],
    );
}

#[test]
fn the_host_read_judges_aliasing_before_consuming_input() {
    // The discriminating case for the PRE-consume judgement: with no input
    // arriving, `read`'s post-consume `write_range` is never reached at
    // all (`host_read` returns early on an empty read) — an empty-input
    // run of this program traps only if the judgement on the FULL
    // requested length, before `self.mode.read`, is the one doing the
    // work.
    check_run_with_input(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> isize;
static f = fn () -> u8 {
    let mut a: [u8; 4] = [1, 2, 3, 4];
    let m = a[0].&mut;
    unsafe { read(a.&raw.cast::<u8>(), 2); };
    m.*
};
"#,
        "f()",
        "",
        expect![[r#"
            error[UndefinedBehavior]: read through a borrow that is no longer valid: the value was borrowed again, written through another borrow, or moved away, while this borrow was still live
              note: this borrow was created here
              note: invalidated here — the value was borrowed again, written through another borrow, or moved away
        "#]],
    );
}

// ---- the host judges the DECLARATION, in full ---------------------------

/// Every way of declaring `read` that this host does not provide.
///
/// The buffer's POINTEE is the one that matters most, and the reason is that
/// no argument VALUE can carry it: a fresh `alloc_array::<bool>(n)` and a
/// fresh `alloc_array::<u8>(n)` hold the same uninitialized elements. Only
/// the declared type says which array this is, and filling a `bool` array
/// with bytes mints values the type system says cannot exist — discovered
/// much later, as an internal error blaming the compiler.
#[test]
fn an_extern_item_declared_with_the_wrong_signature_is_refused() {
    let program = |buf: &str, arg: &str, len: &str, ret: &str| {
        format!(
            r#"
unsafe extern(struct {{ lib = "must" }}) static read: unsafe fn({buf}, usize) -> {ret};
static f = fn() -> {ret} {{
    match alloc_array::<u8>(8) {{
        ::Ok(p) => {{ unsafe {{ p.* = 0; }}; unsafe {{ read({arg}, {len}) }} }}
        ::Err => panic("oom"),
    }}
}};"#
        )
    };
    // A pointer to the wrong element type — the case that used to write
    // bytes into a `bool` array and print `104` as a boolean.
    check_run(
        &program("bool.&raw", "dangling::<bool>()", "8", "isize"),
        "f()",
        expect![[r#"
            error[Runtime]: the `extern` item `read` was declared with a signature this host does not provide for `must.read`; it provides `unsafe fn(u8.&raw, usize) -> isize`
        "#]],
    );
    // Not a pointer at all. These used to blame the compiler ("internal
    // error: expected a raw pointer") for what the declaration said.
    check_run(
        &program("i64", "1", "8", "isize"),
        "f()",
        expect![[r#"
            error[Runtime]: the `extern` item `read` was declared with a signature this host does not provide for `must.read`; it provides `unsafe fn(u8.&raw, usize) -> isize`
        "#]],
    );
    check_run(
        &program("bool", "true", "8", "isize"),
        "f()",
        expect![[r#"
            error[Runtime]: the `extern` item `read` was declared with a signature this host does not provide for `must.read`; it provides `unsafe fn(u8.&raw, usize) -> isize`
        "#]],
    );
    // A zero-length request touches no buffer, and is judged all the same:
    // the signature is wrong before any argument is looked at.
    check_run(
        &program("i64", "1", "0", "isize"),
        "f()",
        expect![[r#"
            error[Runtime]: the `extern` item `read` was declared with a signature this host does not provide for `must.read`; it provides `unsafe fn(u8.&raw, usize) -> isize`
        "#]],
    );
    // A return type that is not a signed machine word.
    check_run(
        &program("u8.&raw", "p", "8", "bool"),
        "f()",
        expect![[r#"
            error[Runtime]: the `extern` item `read` was declared with a signature this host does not provide for `must.read`; it provides `unsafe fn(u8.&raw, usize) -> isize`
        "#]],
    );
    // Declaring `read` as a safe `fn` is a signature error.
    check_run(
        r#"
unsafe extern(struct { lib = "must" }) static read: fn(u8.&raw, usize) -> isize;
static f = fn() -> isize {
    match alloc_array::<u8>(8) {
        ::Ok(p) => read(p, 8),
        ::Err => panic("oom"),
    }
};
"#,
        "f()",
        expect![[r#"
            error[Runtime]: the `extern` item `read` was declared with a signature this host does not provide for `must.read`; it provides `unsafe fn(u8.&raw, usize) -> isize`
        "#]],
    );
}

#[test]
fn the_host_read_refuses_a_count_declared_as_another_word() {
    // The host has one signature, as a wasm import has one type: `i64` is
    // not `isize`, even where both are 64 bits wide.
    check_run_with_input(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> i64;
static f = fn() -> i64 {
    match alloc_array::<u8>(8) {
        ::Ok(p) => unsafe { read(p, 8) },
        ::Err => panic("oom"),
    }
};
"#,
        "f()",
        "hi",
        expect![[r#"
            error[Runtime]: the `extern` item `read` was declared with a signature this host does not provide for `must.read`; it provides `unsafe fn(u8.&raw, usize) -> isize`
        "#]],
    );
}

#[test]
fn calling_an_extern_item_through_a_binding_traps_with_the_squiggle_text() {
    // The check-time diagnostic and the trap are the same sentence — the
    // house rule — so a program that reaches the host through a binding
    // cannot execute it unvouched. Note WHERE the trap is: taking the value
    // ran fine, and the CALL is what refused, because the call is the
    // operation and `g`'s type is what still knows a marker is owed.
    check_run_with_input(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> isize;
static f = fn() -> isize {
    let g = read;
    match alloc_array::<u8>(8) { ::Ok(p) => g(p, 8), ::Err => 0 }
};
"#,
        "f()",
        "hi",
        expect![[r#"
            error[Trap]: calling a value of `unsafe fn` type requires an `unsafe { ... }` block
        "#]],
    );
    // Vouched at the CALL, it runs — first-class-ness is priced, not
    // removed, and the binding itself never needed a marker.
    check_run_with_input(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> isize;
static f = fn() -> isize {
    let g = read;
    match alloc_array::<u8>(8) { ::Ok(p) => unsafe { g(p, 8) }, ::Err => 0 }
};
"#,
        "f()",
        "hi",
        expect![[r#"
            => 2
        "#]],
    );
}

#[test]
fn an_extern_static_with_an_initializer_traps_with_the_declaration_error() {
    check_run(
        r#"
unsafe extern(struct { lib = "must" }) static bad: unsafe fn(i64) -> i64 = fn(n: i64) -> i64 { n + 1 };
static f = fn() -> i64 { unsafe { bad(1) } };
"#,
        "f()",
        expect![[r#"
            error[Trap]: an `extern` item has no initializer: the declaration is the whole contract, and an `extern` item sets nothing to anything
        "#]],
    );
}

#[test]
fn extern_data_is_refused_where_it_is_mentioned() {
    // `extern` data is reserved (G22), so there is no value for the
    // interpreter to produce and no host to ask for one. The mention is
    // what refuses, naming the item and what is wrong with it — the
    // alternative is a `usize` no host function can be, carried into
    // arithmetic that then blames the compiler for a program's mistake.
    check_run(
        r#"
unsafe extern(struct { lib = "must" }) static x: usize;
static f = fn() -> usize { x + 1 };
"#,
        "f()",
        expect![[r#"
            error[Trap]: cannot use `x`: its type annotation has errors
        "#]],
    );
}

// ---- the host registry: `(provider, foreign name)` pairs ----------------

#[test]
fn a_foreign_name_picks_the_host_function_whatever_the_item_is_called() {
    // The link is the identity (E6), not the item's own name.
    check_run_with_input(
        r#"
unsafe extern(struct { lib = "must" }, "read") static host_read: unsafe fn(u8.&raw, usize) -> isize;
static f = fn() -> isize {
    match alloc_array::<u8>(8) {
        AllocResult::Ok(p) => {
            let n = unsafe { host_read(p, 8) };
            unsafe { dealloc_array(p, 8); };
            n
        }
        AllocResult::Err => 0,
    }
};
"#,
        "f()",
        "hey",
        expect![[r#"
            => 3
        "#]],
    );
}

#[test]
fn the_same_name_from_another_provider_is_another_function() {
    check_run(
        r#"
unsafe extern(struct { lib = "c" }) static read: unsafe fn(u8.&raw, usize) -> isize;
static f = fn() -> i64 {
    match alloc_array::<u8>(8) {
        AllocResult::Ok(p) => unsafe { read(p, 8) },
        AllocResult::Err => 0,
    }
};
"#,
        "f()",
        expect![[r#"
            error[Runtime]: no host implementation for `c.read` (the `extern` item `read`); the interpreter provides `must.read`, `wasi_snapshot_preview1.fd_read`, `wasi_snapshot_preview1.fd_write`, `wasi_snapshot_preview1.proc_exit`
        "#]],
    );
}

/// WASI's iovec, and the three calls a WASI platform module needs first.
const WASI_DECLS: &str = r#"
type Iovec = struct(ordered) { buf: u8.&raw, buf_len: usize };
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static fd_read:
    unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> u16;
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static fd_write:
    unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> u16;
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static proc_exit: fn(u32) -> !;
static alloc = fn::<T>(n: usize) -> T.&raw {
    match alloc_array::<T>(n) { ::Ok(p) => p, ::Err => panic("oom") }
};
"#;

#[test]
fn wasi_fd_write_writes_each_buffer_to_standard_output() {
    check_run(
        &format!(
            "{WASI_DECLS}{}",
            r#"
static f = fn() -> usize {
    let text = alloc::<u8>(3);
    let iov = alloc::<Iovec>(2);
    let count = alloc::<usize>(1);
    unsafe {
        text.* = 104;
        offset(text, 1).* = 105;
        offset(text, 2).* = 10;
        iov.* = Iovec(struct { buf = text, buf_len = 2 });
        offset(iov, 1).* = Iovec(struct { buf = offset(text, 2), buf_len = 1 });
    };
    let errno = unsafe { fd_write(1, iov, 2, count) };
    let written = unsafe { count.* };
    unsafe { dealloc_array(text, 3); dealloc_array(iov, 2); dealloc_array(count, 1); };
    if errno == 0 { written } else { 1000 }
};
"#
        ),
        "f()",
        expect![[r#"
            output: "hi\n"
            => 3
        "#]],
    );
}

#[test]
fn wasi_fd_read_fills_buffers_in_turn_and_stores_the_total() {
    check_run_with_input(
        &format!(
            "{WASI_DECLS}{}",
            r#"
static f = fn() -> usize {
    let buf = alloc::<u8>(4);
    let iov = alloc::<Iovec>(2);
    let count = alloc::<usize>(1);
    unsafe {
        iov.* = Iovec(struct { buf = buf, buf_len = 2 });
        offset(iov, 1).* = Iovec(struct { buf = offset(buf, 2), buf_len = 2 });
    };
    let errno = unsafe { fd_read(0, iov, 2, count) };
    let total = unsafe { count.* };
    let third = unsafe { offset(buf, 2).* };
    unsafe { dealloc_array(buf, 4); dealloc_array(iov, 2); dealloc_array(count, 1); };
    if errno != 0 { 1000 } else if third != 99 { 2000 } else { total }
};
"#
        ),
        "f()",
        "abc",
        expect![[r#"
            => 3
        "#]],
    );
}

#[test]
fn wasi_fd_read_answers_badf_for_a_descriptor_it_does_not_have() {
    check_run(
        &format!(
            "{WASI_DECLS}{}",
            r#"
static f = fn() -> u16 {
    let iov = alloc::<Iovec>(1);
    let count = alloc::<usize>(1);
    let errno = unsafe { fd_read(7, iov, 0, count) };
    unsafe { dealloc_array(iov, 1); dealloc_array(count, 1); };
    errno
};
"#
        ),
        "f()",
        expect![[r#"
            => 8
        "#]],
    );
}

#[test]
fn wasi_proc_exit_ends_the_run_with_its_status() {
    check_run(
        &format!(
            "{WASI_DECLS}{}",
            r#"
static f = fn() -> () {
    print("before");
    proc_exit(3);
    print("after");
};
"#
        ),
        "f()",
        expect![[r#"
            output: "before"
            exited with status 3
        "#]],
    );
}

#[test]
fn a_wasi_call_declared_with_the_wrong_iovec_is_refused() {
    check_run(
        r#"
type Iovec = struct(ordered) { buf: u8.&raw, buf_len: usize, extra: u32 };
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static fd_write:
    unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> u16;
static alloc = fn::<T>(n: usize) -> T.&raw {
    match alloc_array::<T>(n) { ::Ok(p) => p, ::Err => panic("oom") }
};
static f = fn() -> u16 {
    let iov = alloc::<Iovec>(1);
    let count = alloc::<usize>(1);
    unsafe { fd_write(1, iov, 0, count) }
};
"#,
        "f()",
        expect![[r#"
            error[Runtime]: the `extern` item `fd_write` was declared with a signature this host does not provide for `wasi_snapshot_preview1.fd_write`; it provides `unsafe fn(u32, Ciovec.&raw, usize, usize.&raw) -> u16` where `Ciovec` is `struct(ordered) { buf: u8.&raw, buf_len: usize }`
        "#]],
    );
}

#[test]
fn wasi_fd_write_takes_standard_error_and_refuses_other_descriptors() {
    // fd 2 goes to the process's standard error, never into the program's
    // output; any other descriptor is one the host does not have.
    check_run(
        &format!(
            "{WASI_DECLS}{}",
            r#"
static f = fn() -> usize {
    let text = alloc::<u8>(1);
    let iov = alloc::<Iovec>(1);
    let count = alloc::<usize>(1);
    unsafe {
        text.* = 10;
        iov.* = Iovec(struct { buf = text, buf_len = 1 });
    };
    let to_stderr = unsafe { fd_write(2, iov, 1, count) };
    let wrote = unsafe { count.* };
    let to_nowhere = unsafe { fd_write(7, iov, 1, count) };
    unsafe { dealloc_array(text, 1); dealloc_array(iov, 1); dealloc_array(count, 1); };
    if to_stderr != 0 { 1000 } else if to_nowhere == 8 { wrote * 100 + 8 } else { 2000 }
};
"#
        ),
        "f()",
        expect![[r#"
            => 108
        "#]],
    );
}

#[test]
fn a_wasi_value_must_be_declared_with_exactly_its_wasi_type() {
    // Each host function has one signature: WASI's descriptor and exit
    // status are `u32`, so neither a wider nor a narrower nor a signed
    // integer is accepted for them.
    check_run(
        r#"
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static proc_exit: fn(u64) -> !;
static f = fn() -> () { proc_exit(3) };
"#,
        "f()",
        expect![[r#"
            error[Runtime]: the `extern` item `proc_exit` was declared with a signature this host does not provide for `wasi_snapshot_preview1.proc_exit`; it provides `fn(u32) -> !`
        "#]],
    );
    check_run(
        r#"
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static proc_exit: fn(i32) -> !;
static f = fn() -> () { proc_exit(3) };
"#,
        "f()",
        expect![[r#"
            error[Runtime]: the `extern` item `proc_exit` was declared with a signature this host does not provide for `wasi_snapshot_preview1.proc_exit`; it provides `fn(u32) -> !`
        "#]],
    );
    check_run(
        r#"
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static proc_exit: fn(u8) -> !;
static f = fn() -> () { proc_exit(3) };
"#,
        "f()",
        expect![[r#"
            error[Runtime]: the `extern` item `proc_exit` was declared with a signature this host does not provide for `wasi_snapshot_preview1.proc_exit`; it provides `fn(u32) -> !`
        "#]],
    );
    check_run(
        r#"
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static proc_exit: fn(usize) -> !;
static f = fn() -> () { proc_exit(3) };
"#,
        "f()",
        expect![[r#"
            error[Runtime]: the `extern` item `proc_exit` was declared with a signature this host does not provide for `wasi_snapshot_preview1.proc_exit`; it provides `fn(u32) -> !`
        "#]],
    );
}

#[test]
fn a_safe_host_function_may_be_declared_unsafe() {
    // Declaring `proc_exit` `unsafe fn` only makes its callers vouch; the
    // reverse, `must.read` declared a safe `fn`, is refused.
    check_run(
        r#"
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static proc_exit: unsafe fn(u32) -> !;
static f = fn() -> () { unsafe { proc_exit(3) } };
"#,
        "f()",
        expect![[r#"
            exited with status 3
        "#]],
    );
}

#[test]
fn a_wasi_iovec_must_have_exactly_its_wasi_fields() {
    // A field of the wrong type, a missing field, a wrong-width length and
    // `u32` sizes are each refused, naming `fd_read`'s `Iovec`.
    check_run(
        r#"
type Iovec = struct(ordered) { buf: u16.&raw, buf_len: usize };
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static fd_read:
    unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> u16;
static f = fn() -> u16 {
    match alloc_array::<Iovec>(1) {
        ::Ok(iov) => match alloc_array::<usize>(1) {
            ::Ok(count) => unsafe { fd_read(0, iov, 0, count) },
            ::Err => panic("oom"),
        },
        ::Err => panic("oom"),
    }
};
"#,
        "f()",
        expect![[r#"
            error[Runtime]: the `extern` item `fd_read` was declared with a signature this host does not provide for `wasi_snapshot_preview1.fd_read`; it provides `unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> u16` where `Iovec` is `struct(ordered) { buf: u8.&raw, buf_len: usize }`
        "#]],
    );
    check_run(
        r#"
type Iovec = struct(ordered) { buf: u8.&raw };
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static fd_read:
    unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> u16;
static f = fn() -> u16 {
    match alloc_array::<Iovec>(1) {
        ::Ok(iov) => match alloc_array::<usize>(1) {
            ::Ok(count) => unsafe { fd_read(0, iov, 0, count) },
            ::Err => panic("oom"),
        },
        ::Err => panic("oom"),
    }
};
"#,
        "f()",
        expect![[r#"
            error[Runtime]: the `extern` item `fd_read` was declared with a signature this host does not provide for `wasi_snapshot_preview1.fd_read`; it provides `unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> u16` where `Iovec` is `struct(ordered) { buf: u8.&raw, buf_len: usize }`
        "#]],
    );
    check_run(
        r#"
type Iovec = struct(ordered) { buf: u8.&raw, buf_len: u64 };
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static fd_read:
    unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> u16;
static f = fn() -> u16 {
    match alloc_array::<Iovec>(1) {
        ::Ok(iov) => match alloc_array::<usize>(1) {
            ::Ok(count) => unsafe { fd_read(0, iov, 0, count) },
            ::Err => panic("oom"),
        },
        ::Err => panic("oom"),
    }
};
"#,
        "f()",
        expect![[r#"
            error[Runtime]: the `extern` item `fd_read` was declared with a signature this host does not provide for `wasi_snapshot_preview1.fd_read`; it provides `unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> u16` where `Iovec` is `struct(ordered) { buf: u8.&raw, buf_len: usize }`
        "#]],
    );
    // The same width as `usize` on wasm32, but not WASI's `size`.
    check_run(
        r#"
type Iovec = struct(ordered) { buf: u8.&raw, buf_len: u32 };
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static fd_read:
    unsafe fn(u32, Iovec.&raw, u32, u32.&raw) -> u16;
static f = fn() -> u16 {
    match alloc_array::<Iovec>(1) {
        ::Ok(iov) => match alloc_array::<u32>(1) {
            ::Ok(count) => unsafe { fd_read(0, iov, 0, count) },
            ::Err => panic("oom"),
        },
        ::Err => panic("oom"),
    }
};
"#,
        "f()",
        expect![[r#"
            error[Runtime]: the `extern` item `fd_read` was declared with a signature this host does not provide for `wasi_snapshot_preview1.fd_read`; it provides `unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> u16` where `Iovec` is `struct(ordered) { buf: u8.&raw, buf_len: usize }`
        "#]],
    );
}

#[test]
fn a_wasi_iovec_must_be_ordered_in_wasi_order() {
    // The host reads the iovec's bytes, so its declared order is part of
    // the signature (T25): a plain record has none, and a reordered one
    // puts `buf_len` where WASI reads `buf`.
    for iovec in [
        "struct { buf: u8.&raw, buf_len: usize }",
        "struct(ordered) { buf_len: usize, buf: u8.&raw }",
    ] {
        check_run(
            &format!(
                r#"
type Iovec = {iovec};
unsafe extern(struct {{ lib = "wasi_snapshot_preview1" }}) static fd_read:
    unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> u16;
static f = fn() -> u16 {{
    match alloc_array::<Iovec>(1) {{
        ::Ok(iov) => match alloc_array::<usize>(1) {{
            ::Ok(count) => unsafe {{ fd_read(0, iov, 0, count) }},
            ::Err => panic("oom"),
        }},
        ::Err => panic("oom"),
    }}
}};
"#
            ),
            "f()",
            expect![[r#"
                error[Runtime]: the `extern` item `fd_read` was declared with a signature this host does not provide for `wasi_snapshot_preview1.fd_read`; it provides `unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> u16` where `Iovec` is `struct(ordered) { buf: u8.&raw, buf_len: usize }`
            "#]],
        );
    }
}

#[test]
fn an_extern_item_whose_provider_names_no_record_traps_with_the_reason() {
    check_run(
        r#"
unsafe extern(struct { library = "must" }) static tick: fn() -> ();
static f = fn() -> i64 { print("Hello"); tick(); 0 };
"#,
        "f()",
        expect![[r#"
            output: "Hello"
            error[Trap]: a provider has no field `library`: it names a `lib`
        "#]],
    );
}

#[test]
fn evaluating_for_a_value_refuses_a_run_that_exits() {
    // `eval_root` (and the debug console's `call_value`) need a value;
    // `proc_exit` gives none, so the run is refused, not mistaken for `()`.
    let db = RootDatabase::default();
    let file = SourceFile::new(
        &db,
        "test.must".to_owned(),
        r#"
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static proc_exit: fn(u32) -> !;
static entrypoint = (proc_exit(3));
"#
        .to_owned(),
    );
    let entry_item = *hir::file_item_ids(&db, file)
        .iter()
        .find(|&&it| it.name(&db) == "entrypoint")
        .expect("entrypoint item exists");
    let mut out = Vec::new();
    let err = Machine::new(&db, RunMode::without_stdin(&mut out))
        .eval_root(&hir::item_loc(&db, entry_item))
        .expect_err("an exit has no value");
    assert_eq!(err.kind, crate::EvalErrorKind::Runtime);
    assert_eq!(
        err.message,
        "the program exited with status 3 where a value was needed"
    );
}

#[test]
fn a_provider_const_reaches_the_host() {
    check_run(
        r#"
const wasi = struct { lib = "wasi_snapshot_preview1" };
unsafe extern(wasi, "proc_exit") static exit: fn(u32) -> !;
static f = fn() -> isize { exit(3) };
"#,
        "f()",
        expect![[r#"
            exited with status 3
        "#]],
    );
}

#[test]
fn an_extern_item_whose_provider_names_an_abi_traps_with_the_declaration_error() {
    check_run(
        r#"
const wasi = struct { lib = "wasi_snapshot_preview1", abi = "stdcall" };
unsafe extern(wasi, "proc_exit") static exit: fn(u32) -> !;
static f = fn() -> i64 { exit(3) };
"#,
        "f()",
        expect![[r#"
            error[Trap]: `abi` is not supported yet: only the target's calling convention exists, so leave `abi` out of the provider
        "#]],
    );
}
