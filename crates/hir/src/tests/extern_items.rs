//! `extern` items: declared types, safety and const contexts.

use super::*;

// ---- `extern static` — `extern` items ----------------------------------

#[test]
fn an_extern_items_declared_type_carries_its_price() {
    // The `extern` item's type carries its price: `unsafe fn(...)`. Still a
    // first-class function value — annotatable, bindable, passable — but
    // one whose CALLS need the marker wherever they happen, which is what
    // the declaration alone could never say once the value escaped.
    //
    // The declaration writes NO expression — its root is synthesized and
    // owns no syntax node (nothing here is that expression), so the type is
    // read where a reader can see it: at a mention.
    check_infer(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> i64;
static held = fn() -> () { let f = read; };
"#,
        expect![[r#"
            101..129 'fn() -> () { let ...': fn()
            112..129 '{ let f = read; }': ()
            118..119 'f': unsafe fn(u8.&raw, usize) -> i64
            122..126 'read': unsafe fn(u8.&raw, usize) -> i64
        "#]],
    );
}

#[test]
fn an_extern_items_unwritten_return_type_is_unit() {
    // G22's rule: there is no body for anything
    // to infer from and no call site may decide it, so the one thing a
    // missing return can mean here is "nothing comes back". (Every other fn
    // type's elided return is still inference's business.)
    check_infer(
        r#"
unsafe extern(struct { lib = "must" }) static tick: unsafe fn(i64);
static held = fn() -> () { let f = tick; };"#,
        expect![[r#"
            83..111 'fn() -> () { let ...': fn()
            94..111 '{ let f = tick; }': ()
            100..101 'f': unsafe fn(i64)
            104..108 'tick': unsafe fn(i64)
        "#]],
    );
}

#[test]
fn calling_an_extern_item_outside_unsafe_is_rejected() {
    check_diagnostics(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> i64;
static f = fn(p: u8.&raw) -> i64 { read(p, 1) };
"#,
        expect![[r#"
            122..132: calling the `extern` item `read` requires an `unsafe { ... }` block; nothing on this side of the boundary can check what it does
        "#]],
    );
}

#[test]
fn calling_an_extern_item_in_a_const_context_is_rejected() {
    // Not `NonConstFnCall`: "marking it `const fn` would allow this" is
    // advice that cannot be taken — an `extern` item is a DECLARATION, and there
    // is no const spelling of one to reach for. The honest refusal names
    // the missing host. Even an extern item with a safe type has none.
    check_diagnostics(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> i64;
unsafe extern(struct { lib = "must" }) static now: fn() -> i64;
static f = const fn(p: u8.&raw) -> i64 { unsafe { read(p, 1) } };
static g = const fn() -> i64 { now() };
"#,
        expect![[r#"
            201..205: cannot call the `extern` item `read` in a const context; there is no host at compile time (this `const fn` is always a const context at 162..167)
            248..251: cannot call the `extern` item `now` in a const context; there is no host at compile time (this `const fn` is always a const context at 228..233)
        "#]],
    );
}

#[test]
fn taking_an_extern_item_as_a_value_is_free_and_its_call_is_gated() {
    // The old stopgap priced the MENTION (`let f = unsafe { read };`)
    // because the call site could not name what it was calling. Unsafety in
    // the TYPE removes the need: `f` is an `unsafe fn`, so the call is
    // where the marker is demanded — which is both the honest place and the
    // one a reader of the call can act on. Binding, passing and returning
    // an `extern` item are now ordinary things to do.
    check_diagnostics(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> isize;
static bound = fn() -> () { let f = read; };
static loose = fn(p: u8.&raw) -> isize { let f = read; f(p, 1) };
static vouched = fn(p: u8.&raw) -> isize { let f = read; unsafe { f(p, 1) } };
static called = fn(p: u8.&raw) -> isize { unsafe { read(p, 1) } };
"#,
        expect![[r#"
            189..196: calling a value of `unsafe fn` type requires an `unsafe { ... }` block
        "#]],
    );
}

#[test]
fn one_signature_two_spellings_is_one_type() {
    // The declaration names its parameters (a contract a reader must be
    // able to read); a fn TYPE elsewhere usually does not. The names stop
    // at the syntax layer, so the two spellings must be the same type —
    // otherwise a signature would depend on whether someone wrote `buf`.
    check_diagnostics(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> isize;
static held: unsafe fn(u8.&raw, usize) -> isize = read;
"#,
        expect![[""]],
    );
}

#[test]
fn an_extern_static_with_an_initializer_is_an_ordinary_item() {
    // The syntax error stands (see `syntax`'s own test); what must not
    // happen is the item becoming `extern` ANYWAY, which would turn a
    // written value into a run-time refusal naming a boundary the program
    // never crossed. The VALUE wins: an `extern` item exists only where the
    // declaration is whole, so the const context refuses this call with the
    // ORDINARY message (advice that can be taken — mark it `const fn`)
    // rather than the `extern` one (advice that cannot).
    check_diagnostics(
        r#"
unsafe extern(struct { lib = "must" }) static bad: unsafe fn(i64) -> i64 = fn(n: i64) -> i64 { n };
static f = fn() -> i64 { unsafe { bad(1) } };
static g = const fn() -> i64 { unsafe { bad(1) } };"#,
        expect![[r#"
            74..99: an `extern` item has no initializer: the declaration is the whole contract, and an `extern` item sets nothing to anything
            187..190: cannot call `bad` in a const context; marking it `const fn` would allow this (`bad` is defined here at 47..50) (this `const fn` is always a const context at 158..163)
        "#]],
    );
}

#[test]
fn an_extern_items_contract_admits_no_holes() {
    // `_` names a type the BODY determines, and an `extern` item has no body: the
    // annotation is the whole contract, so a hole in it is unwritten for
    // good. Refused where it is written (once per hole), and typed as an
    // error here — otherwise the mention would read a free variable and the
    // use site would be told to annotate a definition that already is.
    check_diagnostics(
        r#"
unsafe extern(struct { lib = "must" }) static f: unsafe fn(_) -> i64;
static g = fn() -> i64 { unsafe { f(1) } };"#,
        expect![[r#"
            60..61: an `extern` item's type must be written in full: the declaration is the whole contract, and there is no body for `_` to be inferred from
        "#]],
    );
}

#[test]
fn extern_data_publishes_no_type_at_all() {
    // `extern` DATA is reserved (G22), and reserved all the way down. The
    // item's value is a host FUNCTION and nothing else, so a contract that
    // is not a function type is no contract: recorded as an error in the
    // item tree, so the root and every mention agree by construction.
    // Publishing the written `usize` to mentions instead would hand the
    // backend a value it cannot produce — one diagnostic on the file, and a
    // program that runs to an internal error.
    check_infer(
        r#"
unsafe extern(struct { lib = "must" }) static x: usize;
static g = fn() -> usize { let y = x; y };"#,
        expect![[r#"
            68..98 'fn() -> usize { l...': fn() -> usize
            82..98 '{ let y = x; y }': {error}
            88..89 'y': {error}
            92..93 'x': {error}
            95..96 'y': {error}
        "#]],
    );
}

#[test]
fn a_use_of_extern_data_is_told_the_truth() {
    // The reservation is refused where it is written, and the use site says
    // what is wrong with the name it is using. "Add a type annotation" would
    // be advice that cannot be taken on an item that IS an annotation.
    check_diagnostics(
        r#"
unsafe extern(struct { lib = "must" }) static x: usize;
static g = fn() -> usize { x };"#,
        expect![[r#"
            50..55: `extern` data is not supported yet — an `extern` item must have a function type
        "#]],
    );
}

#[test]
fn a_safe_typed_extern_item_is_called_with_no_marker_at_all() {
    // A `fn`-typed extern item needs no `unsafe` at the call, direct or bound.
    check_diagnostics(
        r#"
unsafe extern(struct { lib = "must" }) static now: fn() -> i64;
static direct = fn() -> i64 { now() };
static bound = fn() -> i64 { let f = now; f() };"#,
        expect![[""]],
    );
}

// ---- the link: `(provider, foreign name)` -------------------------------

#[test]
fn two_declarations_of_one_foreign_function_must_agree_on_its_type() {
    // One of them is wrong about the other side, and nothing here can tell
    // which, so both carry the error (E6).
    check_diagnostics(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> isize;
unsafe extern(struct { lib = "must" }, "read") static read_i64: unsafe fn(u8.&raw, usize) -> i64;
"#,
        expect![[r#"
            47..51: `must.read` is also declared with the type `unsafe fn(u8.&raw, usize) -> i64`: every declaration of one foreign function must have the same type (also declared here at 143..151)
            143..151: `must.read` is also declared with the type `unsafe fn(u8.&raw, usize) -> isize`: every declaration of one foreign function must have the same type (also declared here at 47..51)
        "#]],
    );
}

#[test]
fn equal_declarations_of_one_foreign_function_are_fine() {
    check_diagnostics(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> isize;
unsafe extern(struct { lib = "must" }, "read") static also_read: unsafe fn(u8.&raw, usize) -> isize;
"#,
        expect![""],
    );
}

#[test]
fn one_name_from_two_providers_is_two_foreign_functions() {
    check_diagnostics(
        r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> isize;
unsafe extern(struct { lib = "c" }, "read") static c_read: unsafe fn(i32, u8.&raw, usize) -> isize;
"#,
        expect![""],
    );
}

// ---- the provider: a record, or a const holding one ---------------------

/// Each `extern` item's link as `name: lib.foreign`, or its problem.
fn check_links(text: &str, expect: Expect) {
    let db = RootDatabase::default();
    let file = SourceFile::new(&db, "test.must".to_owned(), text.to_owned());
    let mut rendered = String::new();
    for &item in crate::file_item_ids(&db, file) {
        if !crate::is_extern(&db, item) {
            continue;
        }
        let name = item.name(&db);
        let line = match crate::links::extern_link_resolution(&db, item) {
            Some(Ok(link)) => format!("{name}: {link}"),
            Some(Err(problem)) => format!("{name}: {}", problem.message),
            None => continue,
        };
        rendered.push_str(&line);
        rendered.push('\n');
    }
    expect.assert_eq(&rendered);
}

#[test]
fn a_provider_is_a_record_or_a_const_holding_one() {
    check_links(
        r#"
const libc = struct { lib = "c" };
const win32 = struct { lib = "kernel32" };
const c = libc;
unsafe extern(libc) static write: unsafe fn(i32, u8.&raw, usize) -> isize;
unsafe extern(libc, "read") static c_read: unsafe fn(i32, u8.&raw, usize) -> isize;
unsafe extern(win32, "WriteFile") static write_file: unsafe fn(u8.&raw) -> i32;
unsafe extern(c, "close") static close: unsafe fn(i32) -> i32;
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static fd_close: fn(u32) -> u16;
unsafe extern(struct { lib = "kernel32" }, "Sleep") static sleep: fn(u32) -> ();
"#,
        expect![[r#"
            write: c.write
            c_read: c.read
            write_file: kernel32.WriteFile
            close: c.close
            fd_close: wasi_snapshot_preview1.fd_close
            sleep: kernel32.Sleep
        "#]],
    );
}

#[test]
fn a_provider_that_names_no_record_is_an_error() {
    check_diagnostics(
        r#"
static not_const = struct { lib = "c" };
const computed = { struct { lib = "c" } };
const loop_a = loop_b;
const loop_b = loop_a;
unsafe extern(struct { lib = "c", name = "w" }) static a: fn() -> ();
unsafe extern(struct { lib = "c", lib = "d" }) static a2: fn() -> ();
unsafe extern(struct { lib = 1 }) static b: fn() -> ();
unsafe extern(struct { lib = "" }) static c: fn() -> ();
unsafe extern(struct { abi = "stdcall" }) static d: fn() -> ();
unsafe extern(nowhere) static e: fn() -> ();
unsafe extern(not_const) static f: fn() -> ();
unsafe extern(computed) static g: fn() -> ();
unsafe extern(loop_a) static h: fn() -> ();
type Lib = struct { lib: str };
unsafe extern(Lib) static i: fn() -> ();
"#,
        expect![[r#"
            100..106: not enough information to infer the type of `loop_b`; add a type annotation to its definition (defined here at 114..120)
            123..129: not enough information to infer the type of `loop_a`; add a type annotation to its definition (defined here at 91..97)
            165..175: a provider has no field `name`: it names a `lib`
            235..238: duplicate field `lib`
            294..301: a provider's `lib` is a string literal
            350..358: a provider's `lib` cannot be empty
            407..422: `abi` is not supported yet: only the target's calling convention exists, so leave `abi` out of the provider
            462..469: unresolved name `nowhere`
            507..516: `not_const` is not a const: an `extern` item's provider must be known at compile time, so it is a record or a const holding one
            554..562: `computed` must be written as a record literal, `struct { lib = "c" }`, to be an `extern` item's provider
            600..606: `loop_a` must be written as a record literal, `struct { lib = "c" }`, to be an `extern` item's provider
            676..679: `Lib` is not a const: an `extern` item's provider must be known at compile time, so it is a record or a const holding one
        "#]],
    );
}

#[test]
fn a_bad_record_in_a_provider_const_is_reported_at_the_extern_item() {
    // The const itself is a fine value; it just isn't a provider.
    check_diagnostics(
        r#"
const libc = struct { library = "c" };
unsafe extern(libc) static write: fn() -> ();
"#,
        expect![[r#"
            54..58: a provider has no field `library`: it names a `lib` (in the provider's value here at 23..36)
        "#]],
    );
}

#[test]
fn an_abi_is_removed_with_its_comma() {
    for (source, fixed) in [
        (
            r#"unsafe extern(struct { lib = "k", abi = "stdcall" }) static s: fn() -> ();"#,
            r#"unsafe extern(struct { lib = "k" }) static s: fn() -> ();"#,
        ),
        (
            r#"unsafe extern(struct { abi = "stdcall", lib = "k" }) static s: fn() -> ();"#,
            r#"unsafe extern(struct { lib = "k" }) static s: fn() -> ();"#,
        ),
    ] {
        assert_eq!(super::apply_fix(source, "Remove `abi`"), fixed);
    }
}

#[test]
fn an_abi_is_refused_until_a_second_calling_convention_exists() {
    check_diagnostics(
        r#"
unsafe extern(struct { lib = "kernel32", abi = "stdcall" }) static Sleep: fn(u32) -> ();
"#,
        expect![[r#"
            42..57: `abi` is not supported yet: only the target's calling convention exists, so leave `abi` out of the provider
        "#]],
    );
}

#[test]
fn a_provider_name_declared_twice_is_ambiguous_not_unresolved() {
    check_diagnostics(
        r#"
const libc = struct { lib = "c" };
const libc = struct { lib = "c" };
unsafe extern(libc) static write: fn() -> ();
"#,
        expect![[r#"
            7..11: `libc` is defined multiple times (also defined here at 42..46)
            42..46: `libc` is defined multiple times (also defined here at 7..11)
            85..89: `libc` is defined multiple times
        "#]],
    );
}

#[test]
fn a_provider_that_is_not_a_plain_name_names_no_link() {
    // Validation reports the form; hir neither links it nor adds an error.
    check_links(
        r#"
const libc = struct { lib = "c" };
unsafe extern(libc::<u8>) static a: fn() -> ();
unsafe extern(libc, 3) static b: fn() -> ();
"#,
        expect![[r#"
            a: an `extern` item's provider is a record literal, `struct { lib = "c" }`, or the name of a const holding one
            b: an `extern` item's foreign name is a string literal: `extern(provider, "name")`
        "#]],
    );
}
