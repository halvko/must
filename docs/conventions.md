# Conventions

Small rules for code in this repository, phrased so a reviewer can check a
diff against them one by one. Design decisions and their reasoning are not
here; they live in `docs/design/`.

## Comments

- A comment says what the code does, or why it has the shape it has. It
  records no provenance: no owner rulings, no dates, no "per the brief", no
  references to agents, reviews or rounds. Where a decision came from is a
  design-doc matter (`docs/design/*.md` keeps conclusions, discarded
  alternatives and re-evaluate lines).
- A comment is short: one or two lines is normal, five is the ceiling,
  module docs included. It does not retell the argument for a design; that
  lives in `docs/design/` and is cited by label (`M12`). It does not repeat
  what the code or a message string next to it already says.
- A comment carries no time. It describes the code as it is, not as a
  change ("no longer", "not any more", "now", "still": the commit message's
  job), and it does not say how long that will hold ("for now", "yet",
  "interim", "permanent", "until", "today"). Something meant to change,
  such as a known limitation in code or a test that pins it, is a
  `// TODO(#N): <what is wrong>` naming the issue that tracks it or the PR
  that fixes it; everything else reads as standing. CI
  (`.github/scripts/todo-check.py`) checks each one against its issue or PR.
- A comment describes the item it sits on. It does not compare the item to
  a sibling ("the twin of", "narrower than"): a comparison is a claim about
  both items and stops being true when either one changes.
- A test's doc comment says what the test checks, and stops there.
- A comment that says this code does the same as some other place is a
  sign the code should be that other place. Share the code and drop the
  comment.

## Code

- `to_owned()` turns a `&str` into a `String`; `to_string()` is for
  formatting a value as text.
- Code and comments talk about place expressions and value expressions,
  not lvalues and rvalues.

## Tests

- A crate whose tests live in `src/tests/` keeps one file per topic
  there, and the module root (`tests/mod.rs` or `tests.rs`) holds only
  the helpers and fixtures two or more topics share; a fixture one topic
  uses lives in that topic's file. A new test goes in the file for what
  it checks, beside the tests it relates to. When it checks a feature
  through a cross-cutting mechanism (joins, poison, recovery), the
  feature's file wins; a mechanism's file holds only the tests no feature
  file owns. When no file fits, the test starts one and the module root
  declares it.
- A multi-line test program is a raw string, `r#"..."#`, opening on its
  own line with the program at column zero and indented by brace depth. No
  `"...\n\` line continuations: they hide every `"` behind a backslash and
  silently flatten the indentation the compiler sees.
- Any other test string with `\n` escapes (an expected hover, say) is a
  raw string too. A diff that touches one converts it.
- The program and its expectation stay together in the test (expect-test).
  A program lives in a `.must` file only when it ships in `examples/` and
  the test includes that file to check the shipped copy.

## Diagnostics

- An error diagnostic is also a trap at the code it blames, with the same
  message: a program that reports an error runs until it reaches the
  broken code. A new check is not done until `mir`'s `every_error_traps`
  test passes with its program in the corpus.
- A diagnostic whose message names the edit that fixes it ("write
  `.*`", "add `..`") carries that edit as its quick fix, and a test
  applies it. The fix is owed even where the edited program then
  reports the next error. It may be left out where no one edit is
  clearly the fix, for example when the user picks between edits, the
  edit has a part the user fills in (`Enum::…`), it must also change a
  declaration elsewhere (a trait requirement the binder must match), or
  an `unsafe` wrap would also cover another unsafe operation.

## Fast path

- Work that only a diagnostic needs is done where the diagnostic is
  produced, not on the path correct code takes. Carrying a value the
  fast path already has is fine; a lookup, an allocation or a side
  table kept for the error path's sake is not. Existing violations are
  swept in halvko/must#45.
