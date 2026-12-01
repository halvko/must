//! `must compile` at the process level: a real `.wasm` file comes out,
//! a real engine runs it, and the refusals are the ones a user sees.
//!
//! The in-process differential harness (`crates/codegen-wasm/tests`) is
//! where semantics are proven; this file proves the *command* — that the
//! bytes reach disk, that the module a user gets is loadable by an engine
//! that knows nothing about this project, and that the failure paths say
//! what they should and write nothing.

use std::io::Write;
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_must");

fn fixture(name: &str, text: &str) -> std::path::PathBuf {
    let path =
        std::env::temp_dir().join(format!("must-compile-{}-{name}.must", std::process::id()));
    let mut file = std::fs::File::create(&path).expect("create fixture");
    file.write_all(text.as_bytes()).expect("write fixture");
    path
}

fn out_path(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("must-compile-{}-{name}.wasm", std::process::id()))
}

fn run(args: &[&str]) -> (String, i32) {
    let output = Command::new(BIN)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn must");
    let mut merged = String::from_utf8(output.stdout).expect("stdout is UTF-8");
    merged.push_str(&String::from_utf8(output.stderr).expect("stderr is UTF-8"));
    (merged, output.status.code().expect("exited normally"))
}

/// Load and run a `.wasm` file the way any host would: wire the one
/// import, call the one export, capture what it printed.
fn execute(path: &std::path::Path) -> String {
    let bytes = std::fs::read(path).expect("read the compiled module");
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, &bytes[..]).expect("the module validates");
    let mut store = wasmi::Store::new(&engine, Vec::<u8>::new());
    let mut linker = wasmi::Linker::new(&engine);
    linker
        .func_wrap(
            "must",
            "print",
            |mut caller: wasmi::Caller<'_, Vec<u8>>, offset: i32, len: i32| {
                let memory = caller
                    .get_export("memory")
                    .and_then(wasmi::Extern::into_memory)
                    .expect("the module exports its memory");
                let mut buf = vec![0u8; len as usize];
                memory
                    .read(&caller, offset as usize, &mut buf)
                    .expect("read");
                caller.data_mut().extend_from_slice(&buf);
            },
        )
        .expect("define `print`");
    let instance = linker
        .instantiate_and_start(&mut store, &module)
        .expect("instantiate");
    let main = instance
        .get_func(&store, "main")
        .expect("the module exports `main`");
    let mut results = vec![wasmi::Val::I64(0); main.ty(&store).results().len()];
    main.call(&mut store, &[], &mut results)
        .expect("runs clean");
    String::from_utf8(store.data().clone()).expect("output is UTF-8")
}

#[test]
fn a_compiled_program_runs_on_a_plain_engine() {
    // The default entry `main()` calls a non-`const fn`; the entry's static
    // initializer must not be checked as a const context.
    let source = fixture(
        "hello",
        r#"
static greeting = "hello from wasm\n";
static twice = fn (n: usize) -> usize { n + n };
static main = fn () -> () {
    print(greeting);
    if twice(21) == 42 { print("42\n") } else { print("bad\n") };
}
"#,
    );
    let wasm = out_path("hello");
    let (message, code) = run(&[
        "compile",
        source.to_str().unwrap(),
        "-o",
        wasm.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "compilation should succeed: {message}");
    assert_eq!(execute(&wasm), "hello from wasm\n42\n");
    let _ = std::fs::remove_file(&source);
    let _ = std::fs::remove_file(&wasm);
}

#[test]
fn the_entry_expression_can_be_chosen() {
    let source = fixture(
        "entry",
        r#"
static shout = fn (n: usize) -> () { print("called\n"); };
static main = fn () -> () { print("main\n"); }
"#,
    );
    let wasm = out_path("entry");
    let (message, code) = run(&[
        "compile",
        source.to_str().unwrap(),
        "-o",
        wasm.to_str().unwrap(),
        "-e",
        "shout(1)",
    ]);
    assert_eq!(code, 0, "{message}");
    assert_eq!(execute(&wasm), "called\n");
    let _ = std::fs::remove_file(&source);
    let _ = std::fs::remove_file(&wasm);
}

#[test]
fn an_unsupported_construct_is_refused_by_name_and_located() {
    let source = fixture(
        "unsupported",
        r#"
static main = fn () -> () {
    print("x");
    match alloc_array::<usize>(1) {
        AllocResult::Ok(p) => unsafe { dealloc_array(p, 1); },
        AllocResult::Err => {},
    }
}
"#,
    );
    let wasm = out_path("unsupported");
    let _ = std::fs::remove_file(&wasm);
    let (message, code) = run(&[
        "compile",
        source.to_str().unwrap(),
        "-o",
        wasm.to_str().unwrap(),
    ]);
    assert_eq!(code, 1, "a refusal exits 1: {message}");
    assert!(
        message.contains("is not supported by the wasm backend yet"),
        "the refusal must name itself:\n{message}"
    );
    assert!(
        message.contains("alloc_array"),
        "the refusal must name the construct:\n{message}"
    );
    assert!(
        message.contains(".must:4:"),
        "the refusal must point at the source:\n{message}"
    );
    assert!(
        !wasm.exists(),
        "a refused compilation must not write a module"
    );
    let _ = std::fs::remove_file(&source);
}

#[test]
fn a_program_with_errors_is_not_compiled() {
    let source = fixture("broken", r#"static main = fn { let v: usize = "s"; };"#);
    let wasm = out_path("broken");
    let _ = std::fs::remove_file(&wasm);
    let (message, code) = run(&[
        "compile",
        source.to_str().unwrap(),
        "-o",
        wasm.to_str().unwrap(),
    ]);
    assert_eq!(code, 1, "{message}");
    assert!(
        message.contains("type mismatch: expected `usize`, found `str`"),
        "the checker's diagnostics are shown:\n{message}"
    );
    assert!(
        message.contains("nothing was compiled"),
        "and it says nothing was written:\n{message}"
    );
    assert!(!wasm.exists());
    let _ = std::fs::remove_file(&source);
}

#[test]
fn an_ill_typed_entry_expression_compiles_to_a_module_that_traps() {
    // The entry expression is not check-gated (see the module doc): a
    // wrong-arity call lowers the way any ill-typed body does — totally,
    // with a trap standing in for the diagnostic — so `compile` still
    // writes a module, and that module traps the instant it runs, the way
    // `must run` would fail on the same expression. Not a silent
    // miscompile: loud, just at a different time than a file-body error.
    let source = fixture(
        "entry-ill-typed",
        r#"
static takes_two = fn (a: usize, b: usize) -> usize { a + b };
static main = fn () -> () {}
"#,
    );
    let wasm = out_path("entry-ill-typed");
    let (message, code) = run(&[
        "compile",
        source.to_str().unwrap(),
        "-o",
        wasm.to_str().unwrap(),
        "-e",
        "takes_two(1)",
    ]);
    assert_eq!(code, 0, "compiling still succeeds: {message}");
    assert!(wasm.exists());

    let bytes = std::fs::read(&wasm).expect("read the compiled module");
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, &bytes[..]).expect("the module validates");
    let mut store = wasmi::Store::new(&engine, ());
    let mut linker = wasmi::Linker::new(&engine);
    linker
        .func_wrap(
            "must",
            "print",
            |_: wasmi::Caller<'_, ()>, _: i32, _: i32| {},
        )
        .expect("define `print`");
    let instance = linker
        .instantiate_and_start(&mut store, &module)
        .expect("instantiate");
    let main = instance.get_func(&store, "main").expect("exports `main`");
    let mut results = vec![wasmi::Val::I64(0); main.ty(&store).results().len()];
    let outcome = main.call(&mut store, &[], &mut results);
    assert!(
        outcome.is_err(),
        "the wrong-arity entry must trap, not compute a wrong answer"
    );

    let _ = std::fs::remove_file(&source);
    let _ = std::fs::remove_file(&wasm);
}

#[test]
fn missing_arguments_are_usage_errors() {
    let (message, code) = run(&["compile"]);
    assert_eq!(code, 2, "{message}");
    assert!(message.contains("usage: must compile"), "{message}");

    let source = fixture("noout", "static main = fn () -> () {}");
    let (message, code) = run(&["compile", source.to_str().unwrap()]);
    assert_eq!(code, 2, "an output path is required: {message}");
    assert!(message.contains("usage: must compile"), "{message}");
    let _ = std::fs::remove_file(&source);

    let (message, code) = run(&["compile", "/nonexistent/nope.must", "-o", "/tmp/x.wasm"]);
    assert_eq!(code, 2, "{message}");
    assert!(message.contains("cannot read"), "{message}");
}

#[test]
fn a_file_syntax_error_that_swallows_the_entry_exits_like_check() {
    // An unterminated string eats everything after it, including the
    // injected entry item — the honest report is the file's own syntax
    // error, and `compile` must fail the same way `check` does on this
    // same file: it is the file's fault, not a bad `-e` usage.
    let source = fixture(
        "unterminated",
        "static s = \"oops;\nstatic main = fn { print(s); };",
    );
    let wasm = out_path("unterminated");
    let _ = std::fs::remove_file(&wasm);
    let (message, code) = run(&[
        "compile",
        source.to_str().unwrap(),
        "-o",
        wasm.to_str().unwrap(),
    ]);
    let (check_message, check_code) = run(&["check", source.to_str().unwrap()]);
    assert_eq!(
        code, check_code,
        "compile must fail the same way check does on this file:\n{message}\ncheck said:\n{check_message}"
    );
    assert_eq!(code, 1, "{message}");
    assert!(
        message.contains("syntax error that swallows the end of the file"),
        "{message}"
    );
    assert!(!wasm.exists());
    let _ = std::fs::remove_file(&source);
}

#[test]
fn a_malformed_entry_expression_is_a_usage_error() {
    // Unlike a broken file, a broken `-e` expression is the caller's own
    // mistake — the file itself may check clean — so it keeps the usage
    // exit code rather than borrowing `check`'s.
    let source = fixture("valid-file", "static main = fn () -> () {}");
    let wasm = out_path("malformed-entry");
    let _ = std::fs::remove_file(&wasm);
    let (message, code) = run(&[
        "compile",
        source.to_str().unwrap(),
        "-o",
        wasm.to_str().unwrap(),
        "-e",
        "1 +",
    ]);
    assert_eq!(code, 2, "{message}");
    assert!(message.contains("invalid entry expression"), "{message}");
    assert!(!wasm.exists());
    let _ = std::fs::remove_file(&source);
}

#[test]
fn a_library_compiles_only_when_all_of_it_checks() {
    let dir = std::env::temp_dir().join(format!("must-compile-{}-library", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("days")).expect("create fixture directory");
    std::fs::write(dir.join("must.toml"), "").expect("write fixture");
    std::fs::write(
        dir.join("util.must"),
        r#"
static greet = fn () -> () { print("hello from util\n"); };
type Counter = struct { n: usize };
"#,
    )
    .expect("write fixture");
    std::fs::write(
        dir.join("days/day1.must"),
        r#"
use util::{greet, Counter};
static main = fn () -> () {
    greet();
    let n: usize = 1;
    n.shout();
    let c = Counter(struct { n = 1 });
    c.tally();
};
"#,
    )
    .expect("write fixture");
    // Day1 reaches this impl by a dot-call, with no import.
    let shout = |body: &str| {
        let text = format!(
            r#"
trait Shout = requires {{ shout: fn(Self) -> (); }} with {{
    impl usize {{ shout = fn(n: usize) -> () {{ {body} }}; }}
}};
"#
        );
        std::fs::write(dir.join("shout.must"), text).expect("write fixture");
    };
    shout(r#"print("shout\n");"#);
    // And this one on a type day1 imports, from a file it doesn't.
    let tally = |body: &str| {
        let text = format!(
            r#"
use util::Counter;
trait Tally = requires {{ tally: fn(Self) -> (); }} with {{
    impl Counter {{ tally = fn(c: Counter) -> () {{ {body} }}; }}
}};
"#
        );
        std::fs::write(dir.join("tally.must"), text).expect("write fixture");
    };
    tally(r#"print("tally\n");"#);
    let day2 = |body: &str| {
        let text = format!(
            r#"
static main = fn () -> () {{ {body} }};
"#
        );
        std::fs::write(dir.join("days/day2.must"), text).expect("write fixture");
    };
    day2("");
    let wasm = dir.join("day1.wasm");
    let compile = |wasm: &std::path::Path| {
        run(&[
            "compile",
            dir.join("days/day1.must").to_str().unwrap(),
            "-o",
            wasm.to_str().unwrap(),
        ])
    };
    let (message, code) = compile(&wasm);
    assert_eq!(code, 0, "compilation should succeed: {message}");
    assert_eq!(
        execute(&wasm),
        r#"hello from util
shout
tally
"#
    );

    // Any error in the library refuses: one in a file day1 reaches only
    // by a dot-call, or in a day it doesn't reach at all.
    shout(r#"let m: usize = "s";"#);
    let refused = dir.join("refused.wasm");
    let (message, code) = compile(&refused);
    assert_eq!(code, 1, "{message}");
    assert!(message.contains("shout.must:3:"), "{message}");
    assert!(message.contains("nothing was compiled"), "{message}");
    assert!(!refused.exists());
    shout(r#"print("shout\n");"#);
    day2(r#"let m: usize = "s";"#);
    let (message, code) = compile(&refused);
    assert_eq!(code, 1, "{message}");
    assert!(message.contains("day2.must:2:"), "{message}");
    assert!(!refused.exists());
    day2("");

    // And one in a module day1 imports.
    std::fs::write(
        dir.join("util.must"),
        r#"
static greet = fn () -> () { let n: usize = "s"; };
type Counter = struct { n: usize };
"#,
    )
    .expect("write fixture");
    let (message, code) = compile(&refused);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(code, 1, "{message}");
    assert!(message.contains("util.must:2:45"), "{message}");
    assert!(message.contains("nothing was compiled"), "{message}");
    assert!(!refused.exists());
}
