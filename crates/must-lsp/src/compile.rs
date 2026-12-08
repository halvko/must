//! `must compile file.must -o file.wasm`: the WebAssembly backend at
//! the command line.
//!
//! The compiled module is a *platform instance* in P01's sense — it
//! imports its effects (`must.print`) and exports `main`, and it carries
//! no runtime whatsoever. What it runs is the same MIR `must run`
//! interprets, so the two agree by construction (and by the differential
//! harness in `crates/codegen-wasm/tests`).
//!
//! Two refusals are possible, and both are loud:
//!
//! * the FILE's library (every module of it, not only those the program
//!   reaches) does not check clean — a backend has no business compiling
//!   code the checker rejects, so the diagnostics are printed and nothing
//!   is written, exiting with `check`'s own exit code. This is narrower
//!   than it sounds: it covers the library's items, not the `-e` entry
//!   expression injected on top of them. That expression runs the way
//!   `must run` runs it — as run-mode code, not a checked const
//!   context — because injecting it AS a const context (a `static`
//!   initializer) would reject the ordinary case of calling a non-`const
//!   fn` at all, and `-e` defaults to exactly that: `main()`. A bad entry
//!   expression instead surfaces as a wasm-backend refusal (a call through
//!   a function value that isn't statically known, say) or a trap in the
//!   compiled module;
//! * the program uses a construct this backend does not compile yet, or a
//!   call-graph shape it caps — the refusal names the construct and points
//!   at the source, or names the runaway chain (a capped shape has no
//!   single site). It never miscompiles silently.
//!
//! A file whose own syntax is broken badly enough to swallow the injected
//! entry item (an unterminated string, say) is caught earlier, by
//! `runner::prepare` itself rather than by a diagnostics pass — but it is
//! still the FILE'S fault, so it gets the same exit code as the first
//! bullet, not the usage-error code a malformed `-e` expression gets.

use crate::runner::PrepareError;

/// Read, compile, write. Returns the process exit code.
///
/// The work runs on a thread of `codegen_wasm::STACK_BUDGET` because
/// `codegen_wasm::compile` walks the call graph recursively and its depth
/// caps are calibrated against exactly that budget: on the process's own
/// main stack (whatever `ulimit -s` happens to be) a call graph the
/// backend would refuse by name could overflow first, and a stack
/// overflow is an abort, not a diagnostic. The backend cannot take the
/// thread itself — `salsa::Database` is not `Sync` — so providing it is
/// the caller's half of the contract; `pool.rs` honours a contract of the
/// same shape for eval's const-forcing cap.
///
/// `entry` is the `-e` expression. Without one, a project with `export`
/// items is compiled from them alone (a WASI program's `_start`), and
/// otherwise the entry is `main()` when `main` names a value in the named
/// file's scope. With `-e`, the `export` items are exported beside it.
pub fn compile(path: &str, output: &str, entry: Option<&str>) -> i32 {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("must-compile".to_owned())
            .stack_size(codegen_wasm::STACK_BUDGET)
            .spawn_scoped(scope, || compile_on_budget(path, output, entry))
            .expect("spawning the compile thread")
            .join()
            .unwrap_or_else(|payload| std::panic::resume_unwind(payload))
    })
}

fn compile_on_budget(path: &str, output: &str, entry: Option<&str>) -> i32 {
    let (mut db, sources, file) = match crate::runner::load_library(path) {
        Ok(loaded) => loaded,
        Err(message) => {
            eprintln!("{message}");
            return 2;
        }
    };
    let original_len = file.text(&db).len();
    let exports = hir::library_exports(&db, hir::library::library_of(&db, file));
    // `main` as the file sees it: its own, imported, or ambiguous.
    let main = hir::file_scope(&db, file).resolve("main");
    let expr = match (entry, exports.is_empty()) {
        (Some(entry), _) => Some(entry),
        // A `main` that is not callable gets the checker's error.
        (None, true) => matches!(
            main,
            Some(hir::Resolution::Item(_) | hir::Resolution::Ambiguous(_))
        )
        .then_some("main()"),
        (None, false) => {
            // Only a `main` that takes no arguments could have been the
            // entry, and an exported one is built anyway.
            let skipped = match main {
                Some(hir::Resolution::Item(loc)) => matches!(
                    hir::ty::signature(&db, loc.to_id(&db)),
                    hir::Ty::Fn(sig) if sig.params.is_empty()
                ),
                _ => false,
            } && !exports.iter().any(|(name, _)| name == "main");
            if skipped {
                eprintln!(
                    "note: `main` is not the entry: the project has `export` items; pass \
                     `-e main()` to add it"
                );
            }
            None
        }
    };
    let prepared = match expr.map(|expr| crate::runner::inject(&mut db, file, path, expr)) {
        None => None,
        Some(Ok(prepared)) => Some(prepared),
        // A file-syntax failure is the same class `check` reports on the
        // same file (exit 1); a bad entry expression is a usage error (the
        // file itself may check clean).
        Some(Err(err @ PrepareError::FileSyntax(_))) => {
            eprintln!("{err}");
            return 1;
        }
        Some(Err(err @ PrepareError::Entry(_))) => {
            eprintln!("{err}");
            return 2;
        }
    };
    let db = &db;
    let in_entry = |at, offset| (prepared.as_ref()).is_some_and(|p| p.in_entry(at, offset));

    // Every error in the library refuses the compile, the named file's
    // first. Diagnostics inside the synthetic `-e` wrapper are dropped (see
    // the module doc), so an ordinary call cannot raise a const-context error.
    let analysis = ide::Analysis::new(db.clone());
    let mut errors = 0;
    for library_file in crate::check::library_files(db, file) {
        let diagnostics: Vec<_> = (analysis.diagnostics(library_file).into_iter())
            .filter(|d| !in_entry(library_file, d.range.start()))
            .collect();
        let rendered = crate::check::render(&analysis, &sources, library_file, &diagnostics);
        print!("{}", rendered.text);
        errors += rendered.errors;
    }
    if errors > 0 {
        eprintln!("error: the project of `{path}` has errors; nothing was compiled");
        return 1;
    }

    let compiled = match &prepared {
        Some(prepared) => codegen_wasm::compile(db, &prepared.entry),
        None => codegen_wasm::compile_exports(db, file),
    };
    let artifact = match compiled {
        Ok(artifact) => artifact,
        Err(err) => {
            eprintln!("error: {}", err.message());
            if let Some(origin) = err.origin() {
                let at = origin.0.file;
                let position = crate::runner::source_position(db, file, original_len, &origin);
                match (position, sources.display(at).zip(sources.text(at))) {
                    (None, _) => eprintln!("  --> the entry expression"),
                    // In a file no tool loaded (the prelude): nowhere to point.
                    (Some(_), None) => {}
                    (Some((line, column)), Some((path, text))) => {
                        eprintln!("  --> {path}:{line}:{column}");
                        if let Some(source_line) = text.lines().nth(line as usize - 1) {
                            eprintln!("   |");
                            eprintln!("{line:>3}| {}", source_line.trim_end());
                        }
                    }
                }
            }
            return 1;
        }
    };

    if let Err(err) = std::fs::write(output, &artifact.wasm) {
        eprintln!("error: cannot write `{output}`: {err}");
        return 2;
    }
    0
}
