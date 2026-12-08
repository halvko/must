//! `must run file.must -e 'expr'`: evaluate an expression in a file's
//! scope with run-mode semantics, the file loaded with its library. The
//! same MIR and machine the editor's const eval uses — only the driver
//! differs.
//!
//! Programs run even when they don't typecheck: execution proceeds until it
//! reaches a trap, then crashes with the diagnostic the editor would show,
//! located.

use std::io::{IsTerminal, Write};

use base_db::{RootDatabase, SourceFile};
use eval::{EvalErrorKind, Finished, Machine, NoteAnchor, RunMode, Value};
use line_index::WideEncoding;
use syntax::TextSize;
use syntax::ast::AstNode;

use crate::project::Sources;

/// The entry expression is wrapped in a synthetic item appended to the file:
/// running *is* evaluating that item's root body, just at `const_depth` 0.
const ENTRY_NAME: &str = "__must_entry";

/// Read, evaluate, print. Returns the process exit code.
pub fn run(path: &str, expr: &str) -> i32 {
    let program = match load(path, expr) {
        Ok(program) => Ok(program),
        Err(LoadError::Source(message)) => {
            eprintln!("{message}");
            return 2;
        }
        Err(LoadError::Prepare(err)) => Err(String::from(err)),
    };
    let stdout = std::io::stdout();
    // Real, locked, line-buffered stdin — `read_line`'s source in `run`
    // mode (the CLI's `must run program.must < input.txt` contract).
    // Wrapped so a program that blocks on an interactive terminal gets a
    // one-time heads-up before it does; piped/redirected input (the
    // ordinary case) passes through untouched and silent.
    let stdin = std::io::stdin();
    let input = TtyHintReader::new(stdin.lock());
    match program.and_then(|program| evaluate_program(&program, stdout.lock(), input)) {
        Ok(Ended::Value(value)) => {
            println!("{value}");
            0
        }
        Ok(Ended::Unit) => 0,
        Ok(Ended::Exit(status)) => {
            let _ = std::io::stdout().flush();
            // A POSIX parent sees only the low 8 bits, so a wider status
            // (256 would read as 0) fails as 1 instead.
            u8::try_from(status).map_or(1, i32::from)
        }
        Err(rendered) => {
            // Program output is still sitting in stdout's line buffer:
            // `print` writes exactly its argument, so a program that
            // crashed mid-line never wrote the newline that would have
            // flushed it. stderr is unbuffered, so without this the crash
            // report overtakes the output that led up to it.
            let _ = std::io::stdout().flush();
            eprintln!("{rendered}");
            1
        }
    }
}

/// Wraps a [`std::io::BufRead`] and, the first time a byte is drawn from it,
/// prints a one-time note to `hint_out` if `is_tty` says the source is an
/// interactive terminal. Piped or redirected input (`is_tty: false`) is
/// never touched — the `must run program.must < input.txt` contract
/// stays completely silent.
///
/// Sits underneath `RunMode::input`, so one flag covers BOTH stdin entry
/// points: the `read_line` builtin, whose `BufRead::read_line` reaches this
/// through the default `fill_buf`/`consume` loop, and the `read(buf, len)`
/// host primitive, which calls `Read::read` directly. Whichever fires first
/// prints the hint; the other finds `hinted` already set and stays quiet.
///
/// The hint carries no prefix word (P09): `error:`, `warning:` and the rest
/// each say something is wrong with the program, and a note about the
/// process waiting is not one of those. Nothing is flushed here: on the
/// `read_line` path `RunMode::read_line` flushes its output first (P03),
/// which is what keeps an unterminated prompt ahead of this note, while the
/// `read(buf, len)` primitive flushes nothing yet — there a prompt written
/// without a newline can still trail the note (recorded under P09).
struct TtyHintReader<R, H> {
    inner: R,
    is_tty: bool,
    hinted: bool,
    hint_out: H,
}

impl<R: IsTerminal> TtyHintReader<R, std::io::Stderr> {
    /// The CLI's real construction: the flag is the wrapped reader's own
    /// `is_terminal()`, and the hint goes to stderr — the channel this
    /// process reports on out of band from program output.
    fn new(inner: R) -> Self {
        let is_tty = inner.is_terminal();
        Self::with_hint_out(inner, is_tty, std::io::stderr())
    }
}

impl<R, H: Write> TtyHintReader<R, H> {
    /// The test seam: the sink stands in for stderr and `is_tty` is passed
    /// in rather than derived, so an in-memory reader exercises hinting and
    /// silence alike. `run`'s own wiring — `is_terminal()` on the locked
    /// stdin it wraps — has no in-process seam and is not unit-tested:
    /// faking a terminal for it would take a new dependency.
    fn with_hint_out(inner: R, is_tty: bool, hint_out: H) -> Self {
        Self {
            inner,
            is_tty,
            hinted: false,
            hint_out,
        }
    }

    fn maybe_hint(&mut self) {
        if self.is_tty && !self.hinted {
            self.hinted = true;
            let _ = writeln!(self.hint_out, "reading from stdin — end input with Ctrl-D");
        }
    }
}

impl<R: std::io::Read, H: Write> std::io::Read for TtyHintReader<R, H> {
    /// No retry loop here: a short read from `inner` comes back as a short
    /// read from this wrapper, exactly as `RunMode::read`'s host-primitive
    /// contract requires (a short read is real and is not end of input — a
    /// future change must not "fix" that by looping here).
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.maybe_hint();
        self.inner.read(buf)
    }
}

impl<R: std::io::BufRead, H: Write> std::io::BufRead for TtyHintReader<R, H> {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        self.maybe_hint();
        self.inner.fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        self.inner.consume(amt)
    }
}

/// An entry expression injected into a file, ready to execute.
pub struct Prepared {
    pub file: SourceFile,
    pub entry: hir::ItemLoc,
    pub original_len: usize,
}

/// Why `prepare` failed to produce something to run. `run` and the
/// debugger treat both alike — print the message and stop — but `compile`
/// maps them to different exit codes: a syntax error in the user's own
/// file is the same class `check` reports (its own exit code, since the
/// file doesn't check clean), while a bad `-e` expression is a usage
/// problem (exit 2) — the file itself may be perfectly fine.
pub enum PrepareError {
    /// The file itself has a syntax error that reaches (or swallows) the
    /// injection point — the entry expression was never at fault.
    FileSyntax(String),
    /// The entry expression is missing, unparsable, or otherwise malformed.
    Entry(String),
}

impl PrepareError {
    pub fn message(&self) -> &str {
        match self {
            PrepareError::FileSyntax(m) | PrepareError::Entry(m) => m,
        }
    }
}

impl std::fmt::Display for PrepareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

/// `run` and the debugger only ever print the message, so a bare `String`
/// error still works at every existing call site.
impl From<PrepareError> for String {
    fn from(err: PrepareError) -> String {
        err.message().to_owned()
    }
}

/// A program loaded from disk, ready to run: the file named, its library,
/// and the entry expression injected into the file.
pub struct Program {
    pub db: RootDatabase,
    pub sources: Sources,
    pub prepared: Prepared,
}

/// Why [`load`] produced nothing to run.
pub enum LoadError {
    /// A file could not be read, or its `must.toml` is refused, so there is
    /// no program to look at; rendered.
    Source(String),
    Prepare(PrepareError),
}

/// Load the file at `path`, with its library when a `must.toml` sits at or
/// above it, and inject `expr` as its entry item.
pub fn load(path: &str, expr: &str) -> Result<Program, LoadError> {
    let (mut db, sources, file) = load_library(path).map_err(LoadError::Source)?;
    let prepared = inject(&mut db, file, path, expr).map_err(LoadError::Prepare)?;
    Ok(Program {
        db,
        sources,
        prepared,
    })
}

/// Load the file at `path`, with its library when a `must.toml` sits at or
/// above it, as read: no entry item yet. The error comes back rendered: a
/// file that cannot be read, or a `must.toml` that is refused.
pub fn load_library(path: &str) -> Result<(RootDatabase, Sources, SourceFile), String> {
    let mut db = RootDatabase::default();
    let mut sources = Sources::default();
    let file = sources.load(&mut db, path)?;
    Ok((db, sources, file))
}

/// Inject `expr` as the entry item of `file`, as [`load_library`] loaded
/// it, and validate the injection.
pub fn inject(
    db: &mut RootDatabase,
    file: SourceFile,
    path: &str,
    expr: &str,
) -> Result<Prepared, PrepareError> {
    let injection = Injection::new(file.text(db), expr);
    base_db::set_file_text(db, file, injection.full.clone());
    injection.validate(db, file, path)
}

/// Inject `expr` as the entry item of `text` and validate the injection.
/// Errors come back fully rendered for the user.
pub fn prepare(
    db: &RootDatabase,
    text: &str,
    path: &str,
    expr: &str,
) -> Result<Prepared, PrepareError> {
    let injection = Injection::new(text, expr);
    let file = SourceFile::new(db, path.to_owned(), injection.full.clone());
    injection.validate(db, file, path)
}

/// A file's text with an entry item appended.
struct Injection {
    full: String,
    entry_name: String,
    original_len: usize,
    expr_start: usize,
    entry_end: usize,
}

impl Injection {
    fn new(text: &str, expr: &str) -> Injection {
        let original_len = text.len();
        // Lengthened so the file never spells it: the entry never collides
        // with (and is never reported as a duplicate of) a user item.
        let mut entry_name = ENTRY_NAME.to_owned();
        while text.contains(&entry_name) {
            entry_name.push('_');
        }
        let entry_prefix = format!("static {entry_name} = (");
        let entry_item = format!("{entry_prefix}{expr});");
        let full = format!("{text}\n{entry_item}\n");
        // The appended item's own span, down to where its expression
        // starts. Broken user code can cascade a parse error onto the
        // generated prefix or to the end of the file; only errors inside
        // the expression itself are the entry's.
        let entry_start = original_len + 1;
        Injection {
            full,
            entry_name,
            original_len,
            expr_start: entry_start + entry_prefix.len(),
            entry_end: entry_start + entry_item.len(),
        }
    }

    /// The entry item in `file`, whose text is [`Injection::full`], or why
    /// there is none to run: the entry expression does not parse, or the
    /// file's own syntax error swallowed it.
    fn validate(
        &self,
        db: &RootDatabase,
        file: SourceFile,
        path: &str,
    ) -> Result<Prepared, PrepareError> {
        let Injection {
            entry_name,
            original_len,
            expr_start,
            entry_end,
            ..
        } = self;
        let (original_len, expr_start, entry_end) = (*original_len, *expr_start, *entry_end);
        // Finding no item named `entry_name` means the end of the user's file
        // ate the injected item (an unterminated string swallows everything
        // after it), and the honest report is the file's own syntax error, not
        // a complaint about the entry expression.
        let entry = hir::file_item_ids(db, file)
            .iter()
            .copied()
            .find(|item| *item.name(db) == *entry_name);
        let Some(entry) = entry else {
            let parse = base_db::parse(db, file);
            if let Some(err) = parse
                .errors()
                .iter()
                .rev()
                .find(|err| usize::from(err.range.start()) <= original_len)
            {
                let line_col = base_db::line_index(db, file).line_col(err.range.start());
                return Err(PrepareError::FileSyntax(format!(
                    "error: cannot evaluate the entry expression: \
                     the file has a syntax error that swallows the end of the file\n  \
                     --> {path}:{}:{}: {}",
                    line_col.line + 1,
                    line_col.col + 1,
                    err.message
                )));
            }
            return Err(PrepareError::Entry(
                "error: invalid entry expression".to_owned(),
            ));
        };

        // The program may be arbitrarily broken — that's the point — but the
        // *entry expression* must at least parse, or running it means nothing.
        if let Some(err) = base_db::parse(db, file).errors().iter().find(|err| {
            usize::from(err.range.start()) >= expr_start
                && usize::from(err.range.end()) <= entry_end
        }) {
            return Err(PrepareError::Entry(format!(
                "error: invalid entry expression: {}",
                err.message
            )));
        }

        Ok(Prepared {
            file,
            entry: hir::item_loc(db, entry),
            original_len,
        })
    }
}

/// Whether `offset` in `at` is in the entry item appended to `file`, past
/// the `original_len` bytes the user wrote.
fn in_entry(file: SourceFile, original_len: usize, at: SourceFile, offset: TextSize) -> bool {
    at == file && usize::from(offset) > original_len
}

impl Prepared {
    /// Whether `offset` in `at` is in the injected entry item rather than in
    /// text the user wrote.
    pub fn in_entry(&self, at: SourceFile, offset: TextSize) -> bool {
        in_entry(self.file, self.original_len, at, offset)
    }
}

/// Map an eval origin to a 1-based (line, column) in its own file, columns
/// in UTF-16 code units — the DAP's units. `None` for unmappable positions
/// and for those in the entry item appended to `file` after its first
/// `original_len` bytes.
pub fn source_position(
    db: &RootDatabase,
    file: SourceFile,
    original_len: usize,
    origin: &(hir::ItemLoc, hir::ExprId),
) -> Option<(u32, u32)> {
    let (loc, expr) = origin;
    let range = expr_range(db, loc.to_id(db), *expr)?;
    if in_entry(file, original_len, loc.file, range.start()) {
        return None;
    }
    let line_index = base_db::line_index(db, loc.file);
    let line_col = line_index.line_col(range.start());
    let wide = line_index
        .to_wide(WideEncoding::Utf16, line_col)
        .expect("a valid byte offset must convert to a UTF-16 position");
    Some((wide.line + 1, wide.col + 1))
}

/// Evaluate `expr` in `text`'s file scope, the file loaded by itself,
/// writing `print` output to `out` and feeding `read_line` from `input`.
/// See [`evaluate_program`].
pub fn evaluate(
    text: String,
    path: &str,
    expr: &str,
    out: impl Write,
    input: impl std::io::BufRead,
) -> Result<Ended, String> {
    let db = RootDatabase::default();
    let prepared = prepare(&db, &text, path, expr)?;
    let mut sources = Sources::default();
    sources.insert(prepared.file, path.to_owned(), text);
    let program = Program {
        db,
        sources,
        prepared,
    };
    evaluate_program(&program, out, input)
}

/// How a run that did not fail ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// The entry produced `()`.
    Unit,
    /// The entry produced a value, rendered for display.
    Value(String),
    /// The program called `proc_exit` with this status.
    Exit(u32),
}

/// Run `program`'s entry, writing `print` output to `out` and feeding
/// `read_line` from `input`. Errors come back rendered with a
/// `path:line:col` location when one is known.
pub fn evaluate_program(
    program: &Program,
    out: impl Write,
    input: impl std::io::BufRead,
) -> Result<Ended, String> {
    let db = &program.db;
    let mut machine = Machine::new(db, RunMode { out, input });
    match machine.run_root(&program.prepared.entry) {
        Ok(Finished::Done(Value::Unit)) => Ok(Ended::Unit),
        Ok(Finished::Done(value)) => Ok(Ended::Value(value.display())),
        Ok(Finished::Exited(status)) => Ok(Ended::Exit(status)),
        Err(err) => {
            let prefix = match err.kind {
                // A deferred diagnostic was executed.
                EvalErrorKind::Trap => "error",
                EvalErrorKind::Panic => "panicked",
                EvalErrorKind::Runtime => "runtime error",
                EvalErrorKind::NotConst => "error",
                // Interpreter-detected UB: a deterministic stop, prefixed
                // as what it is (a quality of the interpreter, not a
                // semantic guarantee).
                EvalErrorKind::UndefinedBehavior => "undefined behavior",
                // Unreachable in an instantiated execution; rendered
                // honestly if it ever escapes.
                EvalErrorKind::Uninstantiated => "error",
            };
            let mut rendered = format!("{prefix}: {}", err.message);
            if let Some(location) = locate(program, err.origin, NoteAnchor::Expr) {
                rendered.push_str(&format!("\n  --> {location}"));
            }
            // Secondary provenance ("allocated here" on a double free):
            // one located line per note.
            for note in &err.notes {
                rendered.push_str(&format!("\n  note: {}", note.message));
                if let Some(location) = locate(program, note.origin.clone(), note.anchor) {
                    rendered.push_str(&format!("\n  --> {location}"));
                }
            }
            Err(rendered)
        }
    }
}

/// `path:line:col` of an eval origin, in whichever of the program's files
/// it is.
fn locate(
    program: &Program,
    origin: Option<(hir::ItemLoc, hir::ExprId)>,
    anchor: NoteAnchor,
) -> Option<String> {
    let db = &program.db;
    let (loc, expr) = origin?;
    let item = loc.to_id(db);
    let range = match anchor {
        NoteAnchor::Expr => expr_range(db, item, expr)?,
        NoteAnchor::Exit => hir::body::exit_range(db, item, expr)?,
    };
    // The synthetic entry line isn't part of the user's file; a location
    // there would point past its end.
    if program.prepared.in_entry(loc.file, range.start()) {
        return Some("entry expression".to_owned());
    }
    let line_col = base_db::line_index(db, loc.file).line_col(range.start());
    let path = program.sources.display(loc.file)?;
    Some(format!("{path}:{}:{}", line_col.line + 1, line_col.col + 1))
}

/// Where `expr` was written. An `extern` item's value was not written, so
/// it is located at the item's name.
fn expr_range(
    db: &RootDatabase,
    item: hir::ItemId<'_>,
    expr: hir::ExprId,
) -> Option<syntax::TextRange> {
    let (body, source_map) = hir::body_with_source_map(db, item);
    if let Some(node) = source_map.node_for_expr(expr) {
        return Some(node.text_range());
    }
    if body.root != Some(expr) {
        return None;
    }
    match hir::item_tree::item_source(db, item)? {
        syntax::ast::Item::StaticItem(it) => Some(it.name()?.syntax().text_range()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    /// Runs `expr` against `text`, rendering print output, then the result
    /// or the error. No stdin: a `read_line` call sees immediate
    /// end-of-input — see [`check_with_input`] for the injectable-input
    /// twin.
    fn check(text: &str, expr: &str, expect: expect_test::Expect) {
        check_with_input(text, expr, "", expect);
    }

    /// [`check`], but `input` is fed to `read_line` as though it were piped
    /// stdin.
    fn check_with_input(text: &str, expr: &str, input: &str, expect: expect_test::Expect) {
        let mut out = Vec::new();
        let result = super::evaluate(
            text.to_owned(),
            "test.must",
            expr,
            &mut out,
            std::io::Cursor::new(input.to_owned()),
        );
        let mut rendered = String::from_utf8(out).unwrap();
        match result {
            Ok(super::Ended::Value(value)) => rendered.push_str(&format!("=> {value}\n")),
            Ok(super::Ended::Unit) => {}
            Ok(super::Ended::Exit(status)) => {
                rendered.push_str(&format!("exited with status {status}\n"))
            }
            Err(err) => rendered.push_str(&format!("{err}\n")),
        }
        expect.assert_eq(&rendered);
    }

    #[test]
    fn read_line_drains_injected_input_and_reports_end() {
        // Two lines with a trailing `\n` on the second: the loop reads
        // both as `Line`, then hits genuine end-of-input on the third
        // call — the documented idiom, run through the `evaluate` entry
        // point the CLI actually calls.
        check_with_input(
            r#"
static main = fn {
    loop {
        match read_line() {
            ::Line(s) => { print(s); print("|"); },
            ::End => break,
        };
    };
};
"#,
            "main()",
            "a\nb\n",
            expect_test::expect!["a|b|"],
        );
    }

    #[test]
    fn non_unit_results_are_displayed() {
        check(
            r#"
static fib = fn (n: usize) -> usize {
    if n < 2 { n } else { fib(n - 1) + fib(n - 2) }
}
"#,
            "fib(10)",
            expect_test::expect![[r#"
                => 55
            "#]],
        );
    }

    #[test]
    fn a_trapping_extern_item_is_located_at_its_name() {
        check(
            r#"
extern static example: fn() -> ();
static main = fn { example() }
"#,
            "main()",
            expect_test::expect![[r#"
                error: declaring an `extern` item is a VOUCH: write `unsafe` before `extern`
                  --> test.must:2:15
            "#]],
        );
    }

    #[test]
    fn proc_exit_ends_the_run_with_its_status() {
        check(
            r#"
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static proc_exit: fn(u32) -> !;
static main = fn { print("bye"); proc_exit(4); print("never") }
"#,
            "main()",
            expect_test::expect![[r#"
                byeexited with status 4
            "#]],
        );
    }

    #[test]
    fn broken_programs_run_until_the_trap() {
        check(
            r#"
static main = fn {
    print("before\n");
    let v: usize = "s";
    print("after\n");
};
"#,
            "main()",
            expect_test::expect![[r#"
                before
                error: type mismatch: expected `usize`, found `str`
                  --> test.must:4:20
            "#]],
        );
    }

    #[test]
    fn panics_are_located() {
        check(
            r#"
static checked_div = fn (a: usize, b: usize) -> usize {
    if b == 0 { panic("divide by zero") } else { a / b }
}
"#,
            "checked_div(1, 0)",
            expect_test::expect![[r#"
                panicked: divide by zero
                  --> test.must:3:17
            "#]],
        );
    }

    #[test]
    fn unterminated_string_is_blamed_not_the_entry_expression() {
        // The unterminated string swallows the injected entry item; the
        // report must point at the file's own syntax error.
        check(
            "static s = \"oops;\nstatic main = fn { print(s); };",
            "main()",
            expect_test::expect![[r#"
                error: cannot evaluate the entry expression: the file has a syntax error that swallows the end of the file
                  --> test.must:1:12: unterminated string
            "#]],
        );
    }

    #[test]
    fn errors_in_the_entry_expression_do_not_get_a_synthetic_location() {
        check(
            "static main = fn {};",
            r#"panic("from the entry")"#,
            expect_test::expect![[r#"
                panicked: from the entry
                  --> entry expression
            "#]],
        );
    }

    #[test]
    fn unannotated_main_with_tail_expression_runs() {
        // Dogfooding regression: the injected entry is a cross-item use of
        // `main`; interprocedural inference determines main's signature
        // from its body, so no annotation is demanded.
        check(
            r#"
static is_even: fn(usize) -> bool = fn(n: usize) -> bool {
    if n == 0 { true } else { is_odd(n - 1) }
}
static is_odd = fn(n: usize) -> bool {
    if n == 0 { false } else { is_even(n - 1) }
}
static main = fn {
    is_even(11)
}
"#,
            "main()",
            expect_test::expect![[r#"
                => false
            "#]],
        );
    }

    #[test]
    fn entry_expression_must_parse() {
        check(
            "static main = fn {};",
            "main(",
            expect_test::expect![[r#"
            error: invalid entry expression: expected `)`
        "#]],
        );
    }
    #[test]
    fn user_static_with_the_entry_name_does_not_hijack() {
        check(
            r#"
static __must_entry = 7;
"#,
            "true",
            expect_test::expect![[r#"
                => true
            "#]],
        );
    }

    #[test]
    fn user_code_parse_cascades_are_not_entry_errors() {
        check(
            r#"
static main = fn { print(
"#,
            "true",
            expect_test::expect![[r#"
                => true
            "#]],
        );
    }

    #[test]
    fn entry_number_literals_have_no_defining_use() {
        // Never-default: a bare `1 + 2` entry pins its literals nowhere, so
        // the evaluation reports the no-defining-use diagnostic rather than
        // guessing a type — the honest REPL answer.
        check(
            "",
            "1 + 2",
            expect_test::expect![[r#"
                error: cannot infer the type of this number: it has no defining use — add a type annotation
                  --> entry expression
            "#]],
        );
    }

    #[test]
    fn heap_double_free_is_located_with_its_allocation_site() {
        // Detected UB with secondary provenance: the crash locates the
        // second free, the note locates the allocation's birth.
        check(
            r#"
static main = fn () -> () {
    let p = match alloc_array::<usize>(2) {
        AllocResult::Ok(p) => p,
        AllocResult::Err => panic("oom"),
    };
    unsafe { dealloc_array(p, 2); };
    unsafe { dealloc_array(p, 2); };
}
"#,
            "main()",
            expect_test::expect![[r#"
                undefined behavior: double free — this allocation was already freed
                  --> test.must:8:14
                  note: allocated here
                  --> test.must:3:19
            "#]],
        );
    }

    #[test]
    fn a_dangling_pointer_to_block_storage_is_located_at_the_closing_brace() {
        // The note lands where the checker's refusal of the safe twin
        // squiggles: the block's `}`, not its opening line.
        check(
            r#"
static f = fn() -> usize {
    let p = {
        let x: usize = 2;
        let y: usize = 3;
        x.&raw
    };
    unsafe { p.* }
};
"#,
            "f()",
            expect_test::expect![[r#"
                undefined behavior: dangling pointer — the local it pointed to no longer exists (its block has ended)
                  --> test.must:8:14
                  note: its storage ended here, when its block was left
                  --> test.must:7:5
            "#]],
        );
    }

    #[test]
    fn a_dangling_pointer_to_storage_ended_by_a_break_is_located_at_the_break() {
        check(
            r#"
static f = fn() -> usize {
    let z: usize = 0;
    let mut p = z.&raw;
    loop {
        let x: usize = 2;
        p = x.&raw;
        break;
    };
    unsafe { p.* }
};
"#,
            "f()",
            expect_test::expect![[r#"
                undefined behavior: dangling pointer — the local it pointed to no longer exists (its block has ended)
                  --> test.must:10:14
                  note: its storage ended here, when its block was left
                  --> test.must:8:9
            "#]],
        );
    }

    #[test]
    fn a_dangling_pointer_to_a_match_binder_is_located_at_the_arm_expression() {
        // A braceless arm ends at its expression's last token, so the
        // note lands there rather than on the block around the `match`.
        check(
            r#"
type Opt = enum { Some(usize), None };
static f = fn(o: Opt) -> usize {
    let a: usize = 1;
    let p: usize.&raw = match o {
        ::Some(x) => x.&raw,
        ::None => a.&raw,
    };
    unsafe { p.* }
};
"#,
            "f(Opt::Some(2))",
            expect_test::expect![[r#"
                undefined behavior: dangling pointer — the local it pointed to no longer exists (its arm has ended)
                  --> test.must:9:14
                  note: its storage ended here, when its arm was left
                  --> test.must:6:22
            "#]],
        );
    }

    /// A `Write` that logs a tagged event instead of keeping the bytes
    /// (eval's `FlushLog`, with a tag): two of them sharing one log make
    /// the ORDER of writes across two independent sinks observable.
    struct TaggedWrite {
        tag: &'static str,
        log: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
    }

    impl std::io::Write for TaggedWrite {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.log.borrow_mut().push(format!(
                "{} write {:?}",
                self.tag,
                String::from_utf8_lossy(buf)
            ));
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.log.borrow_mut().push(format!("{} flush", self.tag));
            Ok(())
        }
    }

    /// Whichever entry point draws the first byte — the `read_line` builtin
    /// (`BufRead::read_line`, reaching `fill_buf`) or the `read` host
    /// primitive (`Read::read` directly) — prints the hint exactly once;
    /// the other sees `hinted` already set and stays quiet.
    #[test]
    fn tty_hint_fires_once_across_both_entry_points() {
        use std::io::{BufRead, Read};

        let mut hint_out = Vec::new();
        let mut reader = super::TtyHintReader::with_hint_out(
            std::io::Cursor::new(b"a\nb\n".to_vec()),
            true,
            &mut hint_out,
        );
        let mut line = String::new();
        reader.read_line(&mut line).expect("read_line");
        assert_eq!(line, "a\n");
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte).expect("read");

        assert_eq!(
            String::from_utf8(hint_out).unwrap(),
            "reading from stdin — end input with Ctrl-D\n"
        );
    }

    /// `is_tty: false` — the piped/redirected case, and the CLI's default —
    /// never hints, no matter which entry point draws first or how many
    /// times either draws.
    #[test]
    fn tty_hint_never_fires_when_not_a_tty() {
        use std::io::{BufRead, Read};

        let mut hint_out = Vec::new();
        let mut reader = super::TtyHintReader::with_hint_out(
            std::io::Cursor::new(b"a\nb\n".to_vec()),
            false,
            &mut hint_out,
        );
        let mut line = String::new();
        reader.read_line(&mut line).expect("read_line");
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte).expect("read");

        assert!(hint_out.is_empty());
    }

    /// The ordering the hint depends on, through the real call path: a
    /// program's unterminated prompt is flushed by `read_line` (P03) before
    /// the wrapper's note reaches stderr, so the prompt never appears to
    /// lag behind a note about the read it is waiting on.
    #[test]
    fn the_prompt_is_flushed_before_the_hint_is_written() {
        let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let input = super::TtyHintReader::with_hint_out(
            std::io::Cursor::new(b"ada\n".to_vec()),
            true,
            TaggedWrite {
                tag: "hint",
                log: log.clone(),
            },
        );
        super::evaluate(
            r#"
static main = fn {
    print("name? ");
    match read_line() {
        ::Line(s) => print(s),
        ::End => print("!"),
    };
};
"#
            .to_owned(),
            "test.must",
            "main()",
            TaggedWrite {
                tag: "out",
                log: log.clone(),
            },
            input,
        )
        .expect("the program runs clean");

        assert_eq!(
            *log.borrow(),
            vec![
                "out write \"name? \"",
                "out flush",
                "hint write \"reading from stdin — end input with Ctrl-D\\n\"",
                "out write \"ada\"",
            ]
        );
    }
}
