//! What the emitted module IS, as opposed to what it computes.
//!
//! Three claims P06 makes are structural, so they are pinned structurally
//! rather than argued in prose:
//!
//! 1. **No runtime.** The only thing the module needs from its host is the
//!    platform effect it declares — `must.print`. No allocator, no
//!    unwinder, no support library, no start function, no tables.
//! 2. **Monomorphization is real.** One generic body becomes one wasm
//!    function per instantiation, named deterministically, and a trait
//!    dictionary leaves no runtime trace at all.
//! 3. **Compilation is deterministic.** The same program compiles to the
//!    same bytes, twice in a row and in a fresh database.

mod harness;

use base_db::RootDatabase;

fn compile(source: &str, entry: &str) -> codegen_wasm::Artifact {
    harness::on_budget(|| {
        let db = RootDatabase::default();
        let loc = harness::prepare(&db, source, entry);
        codegen_wasm::compile(&db, &loc).expect("compiles")
    })
}

const TRAITS: &str = r#"
trait Write = requires {
    push: fn(Self, str) -> Self;
};
trait Display = requires {
    fmt: fn::<W: Write>(Self, W) -> W;
} with {
    impl str {
        fmt = fn::<W: Write>(x: str, w: W) -> W { w.push(x) };
    }
    impl usize {
        fmt = fn::<W: Write>(x: usize, w: W) -> W { w.push("n") };
    }
};
type Sink = struct { pushes: usize } with {
    impl Write {
        push = fn (w: Self, s: str) -> Self { print(s); Sink(struct { pushes = w.pushes + 1 }) };
    }
};
static show = fn::<T: Display>(x: T) -> usize {
    let s = Sink(struct { pushes = 0 });
    let s = x.fmt(s);
    s.pushes
};
static main = fn () -> usize {
    let n: usize = 1;
    show::<str>("a") + show::<usize>(n)
};
"#;

#[test]
fn the_module_imports_nothing_but_the_platform_effect() {
    let artifact = compile(TRAITS, "main()");
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, &artifact.wasm[..]).expect("validates");
    let imports: Vec<(String, String)> = module
        .imports()
        .map(|import| (import.module().to_owned(), import.name().to_owned()))
        .collect();
    assert_eq!(
        imports,
        vec![("must".to_owned(), "print".to_owned())],
        "a program with no runtime imports exactly its effects — nothing else"
    );
}

#[test]
fn the_module_exports_only_its_entry_point_and_its_reporting_surface() {
    let artifact = compile(TRAITS, "main()");
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, &artifact.wasm[..]).expect("validates");
    let mut exports: Vec<String> = module.exports().map(|e| e.name().to_owned()).collect();
    exports.sort();
    assert_eq!(
        exports,
        vec![
            "main".to_owned(),
            "memory".to_owned(),
            "panic_message_len".to_owned(),
            "panic_message_offset".to_owned(),
            "trap_code".to_owned(),
        ]
    );
}

#[test]
fn a_generic_body_becomes_one_function_per_instantiation() {
    let artifact = compile(TRAITS, "main()");
    let names = String::from_utf8_lossy(&artifact.wasm).into_owned();
    // The `name` custom section carries the mangled instance names, so the
    // specialization is visible in the artifact itself.
    assert!(
        names.contains("show$b0::<str"),
        "`show::<str>` must be its own function"
    );
    assert!(
        names.contains("show$b0::<usize"),
        "`show::<usize>` must be its own function"
    );
    // Both implementations of `fmt` were reached through a dictionary
    // parameter, and both exist as ordinary functions of their own — the
    // dictionary entry is part of the instance key, which is what "static
    // dispatch made literal" means.
    assert!(
        names.contains("Display::str::fmt$b0"),
        "the `str` impl compiles to its own function"
    );
    assert!(
        names.contains("Display::usize::fmt$b0"),
        "and so does the `usize` impl"
    );
    assert!(
        names.contains("p1=str::fmt$b0"),
        "the instance key records WHICH dictionary was passed"
    );
}

#[test]
fn a_dictionary_parameter_has_no_runtime_representation() {
    // `show::<T: Display>(x: T)` takes ONE written parameter and one
    // hidden dictionary parameter. `show::<str>` must therefore have
    // exactly the two slots a `str` occupies — the dictionary is gone.
    let artifact = compile(
        r#"
trait Display = requires {
    fmt: fn(Self) -> str;
} with {
    impl str {
        fmt = fn (x: str) -> str { x };
    }
};
static show = fn::<T: Display>(x: T) -> str { x.fmt() };
static main = fn () -> str { show::<str>("a") };
"#,
        "show::<str>(\"a\")",
    );
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, &artifact.wasm[..]).expect("validates");
    let mut store = wasmi::Store::new(&engine, ());
    let mut linker = wasmi::Linker::<()>::new(&engine);
    linker
        .func_wrap("must", "print", |_: i32, _: i32| {})
        .expect("define print");
    let instance = linker
        .instantiate_and_start(&mut store, &module)
        .expect("instantiate");
    // The entry returns a `str`: two slots, and no dictionary anywhere.
    let main = instance.get_func(&store, "main").expect("exported");
    assert_eq!(main.ty(&store).params().len(), 0);
    assert_eq!(main.ty(&store).results().len(), 2);
}

#[test]
fn compilation_is_deterministic() {
    let first = compile(TRAITS, "main()");
    let second = compile(TRAITS, "main()");
    assert_eq!(
        first.wasm, second.wasm,
        "the same program must compile to the same bytes: instance discovery, \
         mangling, string interning and the trap table are all order-stable"
    );
    assert_eq!(first.instances, second.instances);
}

#[test]
fn the_trap_table_travels_with_the_module() {
    // A host without this crate can still say which trap fired: the table
    // is in a custom section.
    let artifact = compile(
        r#"static main = fn () -> usize { panic("explicit") };"#,
        "main()",
    );
    let text = String::from_utf8_lossy(&artifact.wasm).into_owned();
    assert!(text.contains("must.traps"), "the custom section is present");
    assert!(text.contains("explicit"), "with the trap's own message");
}

#[test]
fn polymorphic_recursion_is_refused_by_name() {
    // `go::<T>` calls itself at `Option::<T>`, so every call needs an
    // instance the previous one did not: monomorphization has nothing to
    // bottom out on. It must be a located refusal like any other, never a
    // blown stack.
    let message = harness::refusal(
        r#"
type Option = enum::<T> { Some(T), None };
static go = const fn::<T>(n: usize, t: T) -> usize {
    if n == 0 { 0 } else { go::<Option::<T>>(n - 1, Option::Some(t)) }
};
static main = fn () -> usize { go::<usize>(3, 1) };
"#,
        "main()",
    );
    assert!(
        message.starts_with("instantiation depth exceeded at `go::<…>`"),
        "the refusal names the runaway instantiation: {message}"
    );
    assert!(
        message.contains("polymorphic recursion"),
        "and says what the shape is: {message}"
    );
}

#[test]
fn a_long_chain_of_distinct_non_generic_functions_is_not_polymorphic_recursion() {
    // The depth guard above counts RE-entries on the current path — an
    // item that already sits earlier on it — not the path's raw length:
    // 200 distinct, non-generic functions calling one another in a chain
    // is ordinary code (each registers exactly once, so nothing on the
    // path ever repeats) and must compile, not be mistaken for the
    // unbounded-instantiation shape above.
    let mut source = String::from("static f0 = fn (x: usize) -> usize { x };\n");
    for n in 1..200 {
        source.push_str(&format!(
            "static f{n} = fn (x: usize) -> usize {{ f{}(x) + 1 }};\n",
            n - 1
        ));
    }
    source.push_str("static main = fn () -> usize { f199(0) };\n");
    compile(&source, "main()");
}

#[test]
fn mutual_polymorphic_recursion_is_refused_by_name() {
    // `a::<T>` calls `b::<T>`, which calls `a::<Option::<T>>`: a 2-item
    // cycle where neither item alone ever recurs with a fresh
    // instantiation, only the pair together. Counting RE-entries of
    // either item catches it after roughly 128 frames, the same order of
    // magnitude as the single-item case. A cycle long enough to reach the
    // path cap before its 128th re-entry is refused by that cap instead —
    // see `a_generic_cycle_at_the_caps_is_refused_by_name`.
    let message = harness::refusal(
        r#"
type Option = enum::<T> { Some(T), None };
static a = const fn::<T>(n: usize, t: T) -> usize {
    if n == 0 { 0 } else { b::<T>(n - 1, t) }
};
static b = const fn::<T>(n: usize, t: T) -> usize {
    if n == 0 { 0 } else { a::<Option::<T>>(n - 1, Option::Some(t)) }
};
static main = fn () -> usize { a::<usize>(3, 1) };
"#,
        "main()",
    );
    assert!(
        message.contains("polymorphic recursion"),
        "and says what the shape is: {message}"
    );
}

#[test]
fn a_very_deep_chain_of_distinct_functions_is_refused_as_too_deep() {
    // No item here ever recurs, so the re-entry-based guard above sees
    // nothing to count; this shape needs its own absolute cap on the
    // path's raw length instead, worded as a depth limit rather than a
    // polymorphic-recursion diagnosis (nothing here is polymorphic).
    let mut source = String::from("static f0 = fn (x: usize) -> usize { x };\n");
    for n in 1..250 {
        source.push_str(&format!(
            "static f{n} = fn (x: usize) -> usize {{ f{}(x) + 1 }};\n",
            n - 1
        ));
    }
    source.push_str("static main = fn () -> usize { f249(0) };\n");
    // Half the budget, for the reason the generic-cycle test below
    // gives: a depth cap is only honest if the stack it was calibrated
    // against still holds the walk it permits.
    let message = harness::refusal_on_stack(codegen_wasm::STACK_BUDGET / 2, &source, "main()");
    assert!(
        message.contains("call chain deeper than"),
        "names the shape as a depth limit, not polymorphic recursion: {message}"
    );
    // `Refusal::message` appends " is not supported by the wasm backend
    // yet", so what the cap names has to be a noun phrase that survives
    // the suffix.
    assert!(
        message.ends_with("a call graph this deep is not supported by the wasm backend yet"),
        "the composed message reads as one sentence: {message}"
    );
}

#[test]
fn a_generic_cycle_at_the_caps_is_refused_by_name() {
    // The heaviest shape the walk can be handed, at the deepest point the
    // caps let it reach: a mutual cycle of 92 generic items, every step
    // re-instantiating the next at a fresh type. A cycle this long fills
    // the path's 220-frame ceiling before it has collected its 128th
    // re-entry, so it is the path cap that fires; either way the walk
    // runs as deep as it is ever allowed to. It must come back with a
    // refusal that names the shape — and on HALF the stack budget
    // `compile` documents, which is the margin `MAX_PATH_DEPTH`'s doc
    // claims for exactly this shape.
    const K: usize = 92;
    let mut source = String::from("type Option = enum::<T> { Some(T), None };\n");
    for n in 0..K {
        let body = if n + 1 == K {
            "f0::<Option::<T>>(n - 1, Option::Some(t))".to_owned()
        } else {
            format!("f{}::<T>(n - 1, t)", n + 1)
        };
        source.push_str(&format!(
            "static f{n} = const fn::<T>(n: usize, t: T) -> usize \
             {{ if n == 0 {{ 0 }} else {{ {body} }} }};\n"
        ));
    }
    source.push_str("static main = fn () -> usize { f0::<usize>(3, 1) };\n");
    let message = harness::refusal_on_stack(codegen_wasm::STACK_BUDGET / 2, &source, "main()");
    assert!(
        message.contains("polymorphic recursion") || message.contains("call chain deeper than"),
        "one of the two monomorphization caps names it: {message}"
    );
    assert!(
        message.ends_with("is not supported by the wasm backend yet"),
        "and reads as one sentence: {message}"
    );
}

#[test]
fn a_declared_extern_item_becomes_a_real_wasm_import_and_is_called_through() {
    // The `extern`-item mechanism, end to end at the module level: the
    // declaration's link is the import (module = provider, field = the
    // item's own name here), it lands in the import section, and the call
    // goes through it, whether its type is `unsafe fn` or safe. (`read`
    // itself takes a raw pointer, which this backend refuses in an `extern`
    // signature by name.)
    for source in [
        r#"
unsafe extern(struct { lib = "must" }) static host_tick: unsafe fn(i64) -> i64;
static main = fn () -> i64 { unsafe { host_tick(7) } };
"#,
        r#"
unsafe extern(struct { lib = "must" }) static host_tick: fn(i64) -> i64;
static main = fn () -> i64 { host_tick(7) };
"#,
    ] {
        let artifact = compile(source, "main()");
        let engine = wasmi::Engine::default();
        let module = wasmi::Module::new(&engine, &artifact.wasm[..]).expect("validates");
        let imports: Vec<(String, String)> = module
            .imports()
            .map(|import| (import.module().to_owned(), import.name().to_owned()))
            .collect();
        assert_eq!(
            imports,
            vec![("must".to_owned(), "host_tick".to_owned())],
            "a declared `extern` item is in the import section, under its link, and \
             `print` is not, since nothing prints: {source}"
        );

        // And it really is wired: a host that doubles gets 7 and the module
        // returns 14.
        let mut store = wasmi::Store::new(&engine, ());
        let mut linker = wasmi::Linker::new(&engine);
        linker
            .func_wrap("must", "print", |_: i32, _: i32| {})
            .expect("print");
        linker
            .func_wrap("must", "host_tick", |n: i64| n * 2)
            .expect("host_tick");
        let instance = linker
            .instantiate_and_start(&mut store, &module)
            .expect("instantiates");
        let entry = instance
            .get_typed_func::<(), i64>(&store, "main")
            .expect("entry");
        assert_eq!(entry.call(&mut store, ()).expect("runs"), 14, "{source}");
    }
}

#[test]
fn an_extern_item_is_imported_from_its_provider_under_its_foreign_name() {
    // E6: the pair is the identity. Two declarations of one pair are one
    // import; the item names are this side's business.
    let source = r#"
unsafe extern(struct { lib = "env" }, "tick-tock") static tick: fn(i64) -> i64;
unsafe extern(struct { lib = "env" }, "tick-tock") static tock: fn(i64) -> i64;
static main = fn () -> i64 { tick(1) + tock(2) };
"#;
    let artifact = compile(source, "main()");
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, &artifact.wasm[..]).expect("validates");
    let imports: Vec<(String, String)> = module
        .imports()
        .map(|import| (import.module().to_owned(), import.name().to_owned()))
        .collect();
    assert_eq!(imports, vec![("env".to_owned(), "tick-tock".to_owned())],);
}

#[test]
fn an_extern_item_takes_values_of_32_bits_or_fewer_as_i32() {
    // A foreign callee takes the target's own widths, and WASI's 32-bit
    // values are `i32`: an engine refuses an import declared with `i64`
    // in their place (#312). Narrow values wrap on the way out and come
    // back extended by their own signedness; 64-bit values stay `i64`.
    let source = r#"
unsafe extern(struct { lib = "env" }, "mix") static mix: fn(u32, i8, u64, bool) -> i32;
unsafe extern(struct { lib = "env" }, "high") static high: fn() -> u32;
unsafe extern(struct { lib = "env" }, "byte") static byte: fn() -> u8;
unsafe extern(struct { lib = "env" }, "signed_byte") static signed_byte: fn() -> i8;
static main = fn () -> i64 {
    let a: i64 = mix(4000000000, -2, 5, true).into::<i64>();
    let b: i64 = high().into::<i64>();
    let c: i64 = byte().into::<i64>();
    let d: i64 = signed_byte().into::<i64>();
    a + b + c * 1000 + d * 1000000
};
"#;
    let artifact = compile(source, "main()");
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, &artifact.wasm[..]).expect("validates");
    let mut store = wasmi::Store::new(&engine, ());
    let mut linker = wasmi::Linker::new(&engine);
    linker
        .func_wrap("must", "print", |_: i32, _: i32| {})
        .expect("print");
    // A typed host function: instantiation fails unless the import's
    // declared types are exactly these.
    linker
        .func_wrap("env", "mix", |a: i32, b: i32, c: i64, d: i32| -> i32 {
            assert_eq!(a as u32, 4_000_000_000, "a `u32` crosses as its bits");
            assert_eq!(b, -2, "an `i8` crosses sign-extended");
            assert_eq!(c, 5);
            assert_eq!(d, 1, "`true` crosses as 1");
            -7
        })
        .expect("mix");
    linker
        .func_wrap("env", "high", || -> i32 { u32::MAX as i32 })
        .expect("high");
    // A C ABI returns a narrow integer in an `i32`, extended from its own
    // width: `u8` 255 zero-extended, `i8` -1 sign-extended.
    linker
        .func_wrap("env", "byte", || -> i32 { 255 })
        .expect("byte");
    linker
        .func_wrap("env", "signed_byte", || -> i32 { -1 })
        .expect("signed_byte");
    let instance = linker
        .instantiate_and_start(&mut store, &module)
        .expect("instantiates against i32 imports");
    let entry = instance
        .get_typed_func::<(), i64>(&store, "main")
        .expect("entry");
    assert_eq!(
        entry.call(&mut store, ()).expect("runs"),
        -7 + i64::from(u32::MAX) + 255_000 - 1_000_000,
        "an `i32` and an `i8` result are sign-extended, a `u32` and a `u8` one zero-extended"
    );
}

#[test]
fn a_provider_const_names_the_import_module() {
    let source = r#"
const env = struct { lib = "env" };
unsafe extern(env, "tick-tock") static tick: fn(i64) -> i64;
static main = fn () -> i64 { tick(1) };
"#;
    let artifact = compile(source, "main()");
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, &artifact.wasm[..]).expect("validates");
    assert!(
        module
            .imports()
            .any(|import| import.module() == "env" && import.name() == "tick-tock")
    );
}

/// What `compile` says about `source`'s `main()`: `Ok` or the refusal.
fn compile_outcome(source: &str) -> Result<(), String> {
    harness::on_budget(|| {
        let db = RootDatabase::default();
        let loc = harness::prepare(&db, source, "main()");
        match codegen_wasm::compile(&db, &loc) {
            Ok(_) => Ok(()),
            Err(codegen_wasm::CompileError::Unsupported(refusal)) => Err(refusal.message()),
            Err(other) => panic!("not a refusal: {}", other.message()),
        }
    })
}

#[test]
fn an_extern_item_whose_signature_has_no_wasm_shape_is_refused_by_name() {
    // The `read` primitive itself, on this backend: the host would write
    // bytes into memory this backend lays out in 8-byte slots. The refusal
    // names the ITEM — which boundary is unavailable is the useful half.
    let source = r#"
unsafe extern(struct { lib = "must" }) static read: unsafe fn(u8.&raw, usize) -> i64;
static main = fn () -> i64 {
    let mut b: u8 = 0;
    unsafe { read(b.&raw, 1) }
};
"#;
    assert_eq!(
        compile_outcome(source),
        Err(
            "an address of type `u8.&raw` (its pointee is not in the byte layout the foreign \
             side reads: values take 8-byte slots and record fields are ordered by name) in \
             the `extern` item `read`'s signature is not supported by the wasm backend yet"
                .to_owned()
        )
    );
}

#[test]
fn an_extern_record_passed_by_value_is_refused_by_name() {
    // A one-field wrapper would otherwise cross as an `i64` slot where its
    // bare field crosses as an `i32`: no foreign callee has that import.
    let source = r#"
type Fd = struct { fd: u32 };
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static fd_close: unsafe fn(Fd) -> u16;
static main = fn () -> () {
    unsafe { fd_close(Fd(struct { fd = 3 })); }
};
"#;
    assert_eq!(
        compile_outcome(source),
        Err(
            "a value of type `Fd` passed by value (a foreign signature takes scalars and \
             addresses: this backend lays `str`, records, arrays, enums and function values \
             out in slots the foreign side does not read) in the `extern` item `fd_close`'s signature is not supported \
             by the wasm backend yet"
                .to_owned()
        )
    );
}

#[test]
fn an_extern_value_with_no_foreign_shape_is_refused_whatever_its_slot_count() {
    // `()` and `!` are the only values that cross as nothing: an empty
    // record and a function value have no slots here either, but a foreign
    // callee would expect an argument.
    let refused = [
        (
            r#"
unsafe extern(struct { lib = "env" }) static f: unsafe fn(fn(i64) -> i64) -> ();
static twice = fn (x: i64) -> i64 { x * 2 };
static main = fn () -> () {
    unsafe { f(twice); }
};
"#,
            "`fn(i64) -> i64`",
        ),
        (
            r#"
unsafe extern(struct { lib = "env" }) static f: unsafe fn(struct {}) -> ();
static main = fn () -> () {
    unsafe { f(struct {}); }
};
"#,
            "`struct {}`",
        ),
        (
            r#"
unsafe extern(struct { lib = "env" }) static f: unsafe fn(str) -> ();
static main = fn () -> () {
    unsafe { f("hi"); }
};
"#,
            "`str`",
        ),
    ];
    for (source, ty) in refused {
        let outcome = compile_outcome(source);
        assert!(
            matches!(&outcome, Err(message)
                if message.starts_with(&format!("a value of type {ty} passed by value"))),
            "{outcome:?} for {source}"
        );
    }
}

#[test]
fn an_extern_address_is_judged_by_its_pointee() {
    // A result is refused like a raw parameter, and so is a record pointee
    // (its slots are name-sorted) even of 64-bit fields; 64-bit integers and
    // arrays of them cross.
    // (Borrows: `layout.rs`'s unit tests.)
    let refused = [
        (
            r#"
unsafe extern(struct { lib = "must" }) static f: unsafe fn() -> u8.&raw;
static main = fn () -> () {
    unsafe { f(); }
};
"#,
            "`u8.&raw`",
        ),
        (
            r#"
type Vec = struct { len: u64, cap: u64 };
unsafe extern(struct { lib = "must" }) static f: unsafe fn(Vec.&raw) -> ();
static main = fn () -> () {
    let mut v = Vec(struct { len = 3, cap = 8 });
    unsafe { f(v.&raw); }
};
"#,
            "`Vec.&raw`",
        ),
    ];
    for (source, names) in refused {
        let outcome = compile_outcome(source);
        assert!(
            matches!(&outcome, Err(message) if message.contains(names)
                && message.contains("in the `extern` item `f`'s signature")),
            "{source}\n{outcome:?}"
        );
    }
    let crosses = r#"
unsafe extern(struct { lib = "must" }) static f: unsafe fn([u64; 2].&raw) -> usize.&raw;
static main = fn () -> () {
    let mut a: [u64; 2] = [1, 2];
    unsafe { f(a.&raw); }
};
"#;
    assert_eq!(compile_outcome(crosses), Ok(()), "{crosses}");
}

#[test]
fn a_bound_extern_item_compiles_but_a_stored_one_is_refused_by_name() {
    // `let f = read;` is ORDINARY source since unsafety moved into the
    // type — it used to need an `unsafe` marker — so what the backend does
    // with a function value became a question people can reach by writing
    // something perfectly legal. Both halves pinned, because the honest
    // statement is a pair and not a slogan:
    //
    // a binding compiles (the static-value tracker follows it to the one
    // `extern` item it can only be, and the call is a direct call), and a value
    // the tracker CANNOT follow — stored in a record, or merged from
    // branches that disagree — is refused BY NAME rather than miscompiled.
    let db = RootDatabase::default();
    let bound = r#"
unsafe extern(struct { lib = "must" }) static tick: unsafe fn(i64) -> i64;
static main = fn () -> i64 { let f = tick; unsafe { f(1) } };"#;
    let loc = harness::prepare(&db, bound, "main()");
    codegen_wasm::compile(&db, &loc).expect("a bound `extern` item is still a direct call");

    let db = RootDatabase::default();
    let stored = r#"
unsafe extern(struct { lib = "must" }) static tick: unsafe fn(i64) -> i64;
static main = fn () -> i64 { let h = struct { go = tick }; unsafe { h.go(1) } };"#;
    let loc = harness::prepare(&db, stored, "main()");
    let Err(codegen_wasm::CompileError::Unsupported(refusal)) = codegen_wasm::compile(&db, &loc)
    else {
        panic!("the backend must refuse a call through a value it cannot follow");
    };
    assert_eq!(
        refusal.message(),
        "a call through a function value that is not statically known \
         (function values stored in data, or merged from several branches) \
         is not supported by the wasm backend yet"
    );
}

#[test]
fn an_extern_item_may_not_claim_a_name_the_compiler_already_imports() {
    // Two imports of one `(module, field)` is a module with two answers to
    // the same question — an engine resolves BOTH, so the program runs with
    // whichever the host happened to bind, silently. That is a wrong-answer
    // class, not a missing feature, so it is rejected rather than "not
    // supported yet". The reserved set is the module's own import list at
    // this point, so a future sibling of `print` reserves itself with no
    // second place to write it down — provided it is declared above the
    // call that collects the program's imports. The builtin is imported
    // only by a program that prints, so this one prints.
    let (message, named) = harness::on_budget(|| {
        let db = RootDatabase::default();
        let source = r#"
unsafe extern(struct { lib = "must" }, "print") static host_print: unsafe fn(i64, i64) -> ();
static main = fn () -> () { print("hi"); unsafe { host_print(0, 0) }; };"#;
        let loc = harness::prepare(&db, source, "main()");
        let Err(err) = codegen_wasm::compile(&db, &loc) else {
            panic!("the backend must reject an `extern` item that collides with `must.print`");
        };
        let (item, _) = err.origin().expect("the rejection carries a caret");
        (err.message(), item.display_name().to_owned())
    });
    assert_eq!(
        message,
        "the `extern` item `host_print` may not be `must.print`: this backend already \
         imports `must.print` for the builtin of that name"
    );
    assert_eq!(
        named, "host_print",
        "the rejection must point at the declaration it asks the user to rename, \
         not at the call that reached it"
    );
}

/// Linearity is CHECK-TIME ONLY. The `forget` capability decides which
/// programs the checker accepts and nothing else: there is no drop glue to
/// emit, no flag to track, no cleanup block to branch to. The claim is
/// structural, so it is pinned structurally — the same program with and
/// without the ceiling must compile to the same bytes, down to the last
/// one.
#[test]
fn a_linear_type_changes_nothing_about_the_emitted_module() {
    const PROGRAM: &str = r#"
type Res = struct { id: usize, size: usize }PLACEHOLDER with {
    impl Self {
        drop = fn(r: Self) -> usize {
            let Res(struct { id, size }) = r;
            id + size
        };
    }
};
static main = fn () -> usize {
    let r = Res(struct { id = 3, size = 4 });
    r.drop()
};
"#;
    let linear = compile(&PROGRAM.replace("PLACEHOLDER", " only move"), "main()");
    let plain = compile(&PROGRAM.replace("PLACEHOLDER", ""), "main()");
    assert_eq!(
        linear.wasm, plain.wasm,
        "a checked-linear type must have no codegen consequence at all"
    );
    assert_eq!(linear.instances, plain.instances);
}

/// `unsafe fn` is CHECK-TIME ONLY, by the same argument and pinned the same
/// way. The flag decides which programs the checker accepts — where an
/// `unsafe { ... }` block is required, and which coercion is legal — and
/// codegen never learns a function type carried it: there is no second
/// calling convention, no wrapper, no tag on a function value. Same program
/// with and without the marker, same bytes.
#[test]
fn an_unsafe_fn_type_changes_nothing_about_the_emitted_module() {
    const PROGRAM: &str = r#"
static twice = fn (x: usize) -> usize { x + x };
static apply = fn (g: PLACEHOLDERfn(usize) -> usize, x: usize) -> usize {
    unsafe { g(x) }
};
static main = fn () -> usize { apply(twice, 21) };
"#;
    let priced = compile(&PROGRAM.replace("PLACEHOLDER", "unsafe "), "main()");
    let plain = compile(&PROGRAM.replace("PLACEHOLDER", ""), "main()");
    assert_eq!(
        priced.wasm, plain.wasm,
        "unsafety in a function type must have no codegen consequence at all"
    );
    assert_eq!(priced.instances, plain.instances);
}

/// A borrowing function nothing calls costs the module nothing: no frame,
/// no stack pointer, the same bytes as the program without it.
#[test]
fn an_unreached_borrow_costs_the_module_nothing() {
    const PROGRAM: &str = r#"
static add = fn (a: usize, b: usize) -> usize { a + b };
static main = fn () -> usize { add(2, 3) };
"#;
    const NEVER: &str = r#"
static never = fn (n: usize) -> usize { let r = n.&; r.* };
"#;
    let with_borrow = format!("{PROGRAM}{NEVER}");
    let plain = compile(PROGRAM, "main()");
    let borrowing = compile(&with_borrow, "main()");
    assert_eq!(
        plain.wasm, borrowing.wasm,
        "a borrow nothing reaches must not change the module"
    );
}

#[test]
fn a_shadow_stack_the_engine_will_not_grow_traps_as_a_stack_overflow() {
    // The interpreter gives up on a frame count; compiled code gives up
    // when the engine refuses `memory.grow`. The two limits are different
    // numbers (the harness's known gaps), so this does not compare the
    // two sides: it caps memory at two pages and pins that compiled code
    // reports a stack overflow instead of writing out of bounds.
    let source = r#"
static first = fn::<@a>(r: [u64; 64].&::<@a>) -> u64 { r.*[63] };
static deep = fn(n: u64) -> u64 {
    let big: [u64; 64] = [n; 64];
    let mine = first(big.&);
    if n == 0 { mine } else { mine + deep(n - 1) }
};
"#;
    let artifact = compile(source, "deep(1000)");
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, &artifact.wasm[..]).expect("validates");
    let limits = wasmi::StoreLimitsBuilder::new()
        .memory_size(2 * 65536)
        .build();
    let mut store = wasmi::Store::new(&engine, limits);
    store.limiter(|limits| limits);
    let mut linker = wasmi::Linker::new(&engine);
    linker
        .func_wrap("must", "print", |_: i32, _: i32| {})
        .expect("print");
    let instance = linker
        .instantiate_and_start(&mut store, &module)
        .expect("instantiates");
    let entry = instance
        .get_typed_func::<(), i64>(&store, codegen_wasm::ENTRY_EXPORT)
        .expect("entry");
    entry
        .call(&mut store, ())
        .expect_err("1000 frames of 64 slots do not fit in two pages");
    let code = instance
        .get_global(&store, "trap_code")
        .expect("the module exports `trap_code`")
        .get(&store)
        .i32()
        .expect("`trap_code` is an i32");
    let info = &artifact.traps[usize::try_from(code).expect("the module recorded a trap")];
    assert_eq!(info.kind, codegen_wasm::TrapKind::StackOverflow);
    assert_eq!(info.message, "stack overflow");
}

/// `source` compiled from its `export` items alone, as `must compile` does
/// without `-e`.
fn compile_exports(source: &str) -> Result<codegen_wasm::Artifact, String> {
    harness::on_budget(|| {
        let db = RootDatabase::default();
        let loc = harness::prepare(&db, source, "()");
        codegen_wasm::compile_exports(&db, loc.file).map_err(|err| err.message())
    })
}

fn exported_funcs(wasm: &[u8]) -> Vec<String> {
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, wasm).expect("validates");
    module
        .exports()
        .filter(|export| matches!(export.ty(), wasmi::ExternType::Func(_)))
        .map(|export| export.name().to_owned())
        .collect()
}

/// A WASI command: `_start` calls `proc_exit` with 42 and prints nothing.
const WASI_COMMAND: &str = r#"
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static proc_exit: fn(u32) -> !;
unsafe export("_start") static start = fn () -> () { proc_exit(42) };
"#;

#[test]
fn a_program_with_only_exports_exports_just_those() {
    let artifact = compile_exports(WASI_COMMAND).expect("compiles");
    assert_eq!(exported_funcs(&artifact.wasm), vec!["_start".to_owned()]);
}

#[test]
fn a_wasi_command_imports_only_wasi() {
    // `must.print` is imported only when something prints.
    let artifact = compile_exports(WASI_COMMAND).expect("compiles");
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, &artifact.wasm[..]).expect("validates");
    let imports: Vec<(String, String)> = module
        .imports()
        .map(|import| (import.module().to_owned(), import.name().to_owned()))
        .collect();
    assert_eq!(
        imports,
        vec![("wasi_snapshot_preview1".to_owned(), "proc_exit".to_owned())]
    );
}

#[test]
fn a_wasi_command_runs_in_a_host_that_links_only_wasi() {
    let artifact = compile_exports(WASI_COMMAND).expect("compiles");
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, &artifact.wasm[..]).expect("validates");
    let mut store = wasmi::Store::new(&engine, None::<i32>);
    let mut linker = wasmi::Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |mut caller: wasmi::Caller<'_, Option<i32>>, code: i32| {
                *caller.data_mut() = Some(code);
            },
        )
        .expect("proc_exit");
    let instance = linker
        .instantiate_and_start(&mut store, &module)
        .expect("instantiates");
    let start = instance
        .get_typed_func::<(), ()>(&store, "_start")
        .expect("`_start` takes and returns nothing");
    // `proc_exit` never returns; this host does, so the module traps after.
    let _ = start.call(&mut store, ());
    assert_eq!(*store.data(), Some(42));
}

#[test]
fn an_export_takes_and_returns_values_at_the_targets_widths() {
    let source = r#"
unsafe export("mix") static mix = fn (a: u32, b: i8, c: u64) -> i32 {
    if a != 4000000000 { return 1; }
    if b != -2 { return 2; }
    if c != 5 { return 3; };
    -7
};
"#;
    let artifact = compile_exports(source).expect("compiles");
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, &artifact.wasm[..]).expect("validates");
    let mut store = wasmi::Store::new(&engine, ());
    let instance = wasmi::Linker::new(&engine)
        .instantiate_and_start(&mut store, &module)
        .expect("instantiates");
    let mix = instance
        .get_typed_func::<(i32, i32, i64), i32>(&store, "mix")
        .expect("narrow values cross as i32");
    assert_eq!(
        mix.call(&mut store, (4_000_000_000_u32 as i32, -2, 5))
            .expect("runs"),
        -7
    );
}

#[test]
fn an_exported_function_is_compiled_with_the_targets_widths_and_called_with_them() {
    // No wrapper: the export is the function itself, so the module's own
    // call to it passes and gets back the same `i32` slots the host does.
    let source = r#"
unsafe export("half") static half = fn (x: u8, s: i8) -> i16 {
    (x / 2).into::<i16>() + s.into::<i16>()
};
static main = fn () -> i64 { half(200, -5).into::<i64>() };
"#;
    let artifact = compile(source, "main()");
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, &artifact.wasm[..]).expect("validates");
    let mut store = wasmi::Store::new(&engine, ());
    let instance = wasmi::Linker::new(&engine)
        .instantiate_and_start(&mut store, &module)
        .expect("instantiates");
    let half = instance
        .get_typed_func::<(i32, i32), i32>(&store, "half")
        .expect("narrow values cross as i32");
    assert_eq!(half.call(&mut store, (200, -5)).expect("runs"), 95);
    let main = instance
        .get_typed_func::<(), i64>(&store, "main")
        .expect("main");
    assert_eq!(main.call(&mut store, ()).expect("runs"), 95);
}

#[test]
fn an_entry_and_the_programs_exports_are_exported_together() {
    let source = r#"
unsafe export("double") static double = fn (x: i64) -> i64 { x * 2 };
static main = fn () -> i64 { double(21) };
"#;
    let artifact = compile(source, "main()");
    let mut names = exported_funcs(&artifact.wasm);
    names.sort();
    assert_eq!(names, vec!["double".to_owned(), "main".to_owned()]);
}

#[test]
fn a_name_the_module_exports_itself_is_refused() {
    let source = r#"
unsafe export("memory") static memory = fn () -> () {};
"#;
    assert_eq!(
        compile_exports(source).err(),
        Some(
            "`memory` may not be exported as `memory`: the compiled module exports \
             `memory` itself"
                .to_owned()
        )
    );
}

#[test]
fn an_export_taking_an_address_the_host_would_read_in_another_layout_is_refused() {
    let source = r#"
unsafe export("sum") static sum = fn (buf: u8.&raw, n: u32) -> u32 { n };
"#;
    assert_eq!(
        compile_exports(source).err(),
        Some(
            "an address of type `u8.&raw` (its pointee is not in the byte layout the foreign \
             side reads: values take 8-byte slots and record fields are ordered by name) in the \
             `export` item `sum`'s signature is not supported by the wasm backend yet"
                .to_owned()
        )
    );
}

#[test]
fn an_export_passing_a_value_with_no_foreign_shape_is_refused() {
    for (source, ty) in [
        (
            r#"unsafe export("f") static f = fn (x: struct { b: bool }) -> () {};"#,
            "struct { b: bool }",
        ),
        (
            r#"unsafe export("f") static f = fn () -> str { "x" };"#,
            "str",
        ),
    ] {
        let message = compile_exports(source).err().unwrap_or_default();
        assert!(
            message.starts_with(&format!("a value of type `{ty}` passed by value")),
            "{message:?} for {source}"
        );
        assert!(
            message.ends_with(
                "in the `export` item `f`'s signature is not supported by the wasm backend yet"
            ),
            "{message:?}"
        );
    }
}

#[test]
fn an_export_of_an_extern_item_is_refused_by_name() {
    let source = r#"
const wasi = struct { lib = "wasi_snapshot_preview1" };
unsafe extern(wasi) static proc_exit: fn(u32) -> !;
unsafe export("exit") static exit = proc_exit;
"#;
    assert_eq!(
        compile_exports(source).err(),
        Some(
            "the `export` item `exit`, whose value is an `extern` item (export a function \
             that calls it) is not supported by the wasm backend yet"
                .to_owned()
        )
    );
}

#[test]
fn a_program_with_no_entry_may_export_main() {
    let source = r#"
unsafe export("main") static run = fn () -> i64 { 42 };
"#;
    let artifact = compile_exports(source).expect("nothing else takes `main`");
    assert_eq!(exported_funcs(&artifact.wasm), vec!["main".to_owned()]);
}

#[test]
fn an_export_may_not_take_the_entrys_name() {
    let source = r#"
unsafe export("main") static run = fn () -> i64 { 42 };
static main = fn () -> i64 { 1 };
"#;
    assert_eq!(
        harness::on_budget(|| {
            let db = RootDatabase::default();
            let loc = harness::prepare(&db, source, "main()");
            codegen_wasm::compile(&db, &loc)
                .err()
                .map(|err| err.message())
        }),
        Some(
            "`run` may not be exported as `main`: the compiled module exports `main` itself"
                .to_owned()
        )
    );
}
