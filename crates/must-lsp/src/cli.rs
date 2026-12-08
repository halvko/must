//! Top-level argument dispatch for the `must` binary.
//!
//! Deliberately hand-rolled over `std`: the surface is five subcommands and
//! two flags, and a CLI dependency would buy nothing a `match` doesn't.
//! Parsing is separated from acting so it can be tested without spawning a
//! process — [`parse`] is total, and every rejection names `--help`.

/// What a top-level argument list asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Command<'a> {
    /// `lsp`: speak the Language Server Protocol over stdio.
    Lsp,
    /// `run` and its own arguments (the file, `-e`).
    Run(&'a [String]),
    /// `check` and the files to check.
    Check(&'a [String]),
    /// `compile` and its own arguments (the file, `-o`, `-e`).
    Compile(&'a [String]),
    /// `dap`: speak the Debug Adapter Protocol over stdio.
    Dap,
    /// Print `text` and exit with `code` — `--help`/`--version` (0, stdout)
    /// and usage errors (2, stderr).
    Message { text: String, code: i32 },
}

pub const HELP: &str = "\
must — the language server and toolchain for Must

USAGE:
    must run <file.must> [-e <expr>]      Evaluate an expression in a file's scope
    must check <file.must>...             Check files, printing diagnostics as text
    must compile <file.must> -o <out.wasm>
                                          Compile to a self-contained WebAssembly module
    must lsp                              Speak the Language Server Protocol over stdio
    must dap                              Speak the Debug Adapter Protocol over stdio

OPTIONS:
    -h, --help                            Print this help and exit
    -V, --version                         Print the version and exit

RUN OPTIONS:
    -e, --entry <expr>                    Expression to evaluate; defaults to `main()`.
                                          It is evaluated in the file's item scope, so it
                                          can name any static in the file.

COMPILE OPTIONS:
    -o, --output <file.wasm>              Where to write the module (required)
    -e, --entry <expr>                    Entry expression, exported as `main`. Without
                                          `-e`, a project with `export(\"name\")` items (a
                                          WASI `_start`, say) is compiled from them alone,
                                          else the entry is `main()`. The module exports
                                          each `export` item under its name.

                                          The module imports `must.print` (offset, length
                                          into its exported memory) when something prints,
                                          one import per `extern` item it calls, and
                                          exports `memory` and its reporting globals:
                                          `trap_code` (the index of the reason a trap
                                          fired) and `panic_message_offset`/
                                          `panic_message_len` (a panic's message, into the
                                          same memory). Nothing else is needed to run it:
                                          there is no runtime library.

ENVIRONMENT:
    MUST_LSP_LOG                          Log filter for the server's stderr log; unset
                                          means silent. Examples: `info`, `must_lsp=debug`.

EXIT STATUS:
    0  success
    1  the program failed, or a checked file had errors
    2  bad usage, or a file could not be read
";

/// What a bare `must` prints.
const NO_SUBCOMMAND: &str = "\
error: no subcommand given

SUBCOMMANDS:
    run      Evaluate an expression in a file's scope
    check    Check files, printing diagnostics as text
    compile  Compile to a self-contained WebAssembly module
    lsp      Speak the Language Server Protocol over stdio (for editors)
    dap      Speak the Debug Adapter Protocol over stdio (for editors)

try `must --help` for their arguments and options
";

/// Classify `args` (the arguments after the program name). Total: every
/// input yields either something to do or a message to print.
pub fn parse(args: &[String]) -> Command<'_> {
    let Some(first) = args.first().map(String::as_str) else {
        // A bare `must` prints the subcommands rather than waiting for LSP
        // on stdin.
        return Command::Message {
            text: NO_SUBCOMMAND.to_owned(),
            code: 2,
        };
    };
    match first {
        "lsp" => Command::Lsp,
        "run" => Command::Run(&args[1..]),
        "check" => Command::Check(&args[1..]),
        "compile" => Command::Compile(&args[1..]),
        "dap" => Command::Dap,
        "-h" | "--help" | "help" => Command::Message {
            text: HELP.to_owned(),
            code: 0,
        },
        "-V" | "--version" => Command::Message {
            text: format!("must {}\n", env!("CARGO_PKG_VERSION")),
            code: 0,
        },
        // An unknown argument says so; it never starts something.
        other => {
            let what = if other.starts_with('-') {
                "unknown option"
            } else {
                "unknown subcommand"
            };
            Command::Message {
                text: format!("error: {what} `{other}`\ntry `must --help`\n"),
                code: 2,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_owned(args: &[&str]) -> Command<'static> {
        // Leak so the borrow can outlive the call in these tiny tests.
        let owned: &'static [String] = Box::leak(
            args.iter()
                .map(|a| (*a).to_owned())
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        );
        parse(owned)
    }

    #[test]
    fn no_arguments_is_a_usage_error_listing_the_subcommands() {
        let Command::Message { text, code } = parse_owned(&[]) else {
            panic!("a bare `must` prints a message instead of serving");
        };
        assert_eq!(code, 2);
        assert!(text.starts_with("error: no subcommand given\n"), "{text}");
        for subcommand in ["run", "check", "compile", "lsp", "dap"] {
            assert!(
                text.contains(&format!("\n    {subcommand} ")),
                "the overview must list `{subcommand}`:\n{text}"
            );
        }
        assert!(text.contains("try `must --help`"), "{text}");
    }

    #[test]
    fn help_exits_zero_and_documents_every_subcommand() {
        let Command::Message { text, code } = parse_owned(&["--help"]) else {
            panic!("--help prints a message");
        };
        assert_eq!(code, 0);
        for expected in [
            "must run <file.must>",
            "must check <file.must>...",
            "must compile <file.must> -o <out.wasm>",
            "must dap",
            "must lsp",
            "MUST_LSP_LOG",
            "-e, --entry",
            "-o, --output",
        ] {
            assert!(
                text.contains(expected),
                "help must mention {expected}:\n{text}"
            );
        }
        assert_eq!(parse_owned(&["-h"]), parse_owned(&["--help"]));
    }

    #[test]
    fn version_exits_zero() {
        let Command::Message { text, code } = parse_owned(&["--version"]) else {
            panic!("--version prints a message");
        };
        assert_eq!(code, 0);
        assert!(text.starts_with("must "), "{text}");
    }

    #[test]
    fn unknown_subcommand_exits_two_and_points_at_help() {
        let Command::Message { text, code } = parse_owned(&["frobnicate"]) else {
            panic!("an unknown subcommand is a usage error");
        };
        assert_eq!(code, 2);
        assert_eq!(
            text,
            r#"error: unknown subcommand `frobnicate`
try `must --help`
"#
        );
    }

    #[test]
    fn unknown_flag_exits_two_and_points_at_help() {
        let Command::Message { text, code } = parse_owned(&["--serve-harder"]) else {
            panic!("an unknown flag is a usage error");
        };
        assert_eq!(code, 2);
        assert_eq!(
            text,
            r#"error: unknown option `--serve-harder`
try `must --help`
"#
        );
    }

    #[test]
    fn subcommands_pass_their_own_arguments_through() {
        assert!(matches!(
            parse_owned(&["run", "a.must", "-e", "main()"]),
            Command::Run(rest) if rest.len() == 3
        ));
        assert!(matches!(
            parse_owned(&["check", "a.must", "b.must"]),
            Command::Check(rest) if rest.len() == 2
        ));
        assert_eq!(parse_owned(&["dap"]), Command::Dap);
        assert_eq!(parse_owned(&["lsp"]), Command::Lsp);
        assert!(matches!(
            parse_owned(&["compile", "a.must", "-o", "a.wasm"]),
            Command::Compile(rest) if rest.len() == 3
        ));
    }
}
