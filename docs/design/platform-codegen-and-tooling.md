# Platform, codegen and tooling

## Conclusions

- **P01** Three layers, and the platform owns `main`. Layer 0 is bare: no platform, no
  effects; purity is checkable by a symbol scan. Layer 1 is platform hooks: effects are
  platform imports, so a host that does not provide a hook has statically denied the
  capability, and a program declares its own hooks with `extern` items (P05). Layer 2 is
  batteries: day-to-day users write what they write today and never learn the word "platform";
  embedders replace layer 2, not the language. Const check's "no effects in const contexts" is
  the same judgment at a different boundary.
- **P02** The embeddability checklist, an acceptance test for any memory, FFI or platform
  ruling: no process-global mutable state, many instances per process; the host supplies the
  allocator at instantiation through one small uniform interface; deterministic teardown;
  errors cross a registered boundary and never unwind host frames; no raw pointers cross the
  boundary; no ambient authority. Items 1 and 3 rule out tracing GC and pervasive refcounting;
  item 4 is why traps map to a panic hook.
- **P05** `extern` items: the declaration is the whole contract (G22). Its identity is the
  pair it names, (provider's `lib`, foreign name): the wasm import's (module, field), a native
  library and symbol, a key in the interpreter's host registry. Two declarations of one pair
  are one foreign function and must have the same type, which the compiler checks across the
  program (today one project); each
  declaration says the truth in full, so no config names symbols. A platform serving several
  targets declares each target's externs in its own platform module, never several providers
  on one item, since their signatures differ (WASI `fd_read` is not libc `read`). The
  annotation is the one machine signature the host must provide. Calling an `unsafe fn`-typed `extern`
  item requires `unsafe` wherever the call is, for the same reason a raw deref does — what it
  does is written in a language this compiler never sees; a `fn`-typed `extern` item costs
  nothing at the call, vouched for on the declaration instead. Taking one is free either way;
  a call through a binding is gated by the value's type exactly like a direct one, since the
  price rides the type, never the declaration (T19). The compiler validates no `extern`
  signature, since a compiler that did would have to know every host, which is the coupling
  `extern` exists to avoid; each host judges the full declaration at the call and refuses by
  name — the call price included, exactly like a parameter or return type, so a `fn`-typed
  vouch for a host primitive that only makes sense as `unsafe fn` is refused the same way any
  other mismatched signature is. The constant carries the declared signature rather than a
  host re-deriving it from argument values, because no argument value can carry a pointee
  type: a value-inspecting host would fill a boolean array with bytes and mint values the type
  system says cannot exist. Names the compiler already imports are reserved, and the reserved
  set is the module's own import list, so a new builtin import reserves itself. Claiming a
  reserved pair is rejected, not "unsupported": two imports of one (module, field) is a module
  an engine resolves twice, a silent-wrong-answer class. The interpreter provides `must.read`
  and the WASI preview 1 subset platforms start with (`fd_read`, `fd_write`, `proc_exit`), each
  with exactly one signature in Must types (WASI's own for WASI's; a safe one may also be
  declared `unsafe fn`); an
  unknown pair is refused at the call, naming the pair and what the interpreter provides, so a
  program may declare what it never reaches.
- **P06** The wasm backend. A compiled module's entire host dependency is the `print` builtin's
  import when something prints, plus one per `extern` pair the program itself calls (P05): no allocator, no GC, no unwinder, no
  scheduler, no support library, no wasm start section, no runtime initialization; statics are
  const-evaluated at compile time and baked in. The encoder is hand-rolled with no runtime
  dependencies. Monomorphization happens at codegen, licensed by X11, and a differential
  harness makes the law executable: every supported example and targeted programs run under
  the interpreter and a real engine, asserting identical output, termination kind, trap reason
  and decoded value. Dictionaries resolve away completely; overflow checks are emitted at
  every width; records and enums get an internal, unspecified layout. Unsupported constructs
  refuse by name, pointing at the source; the backend must never miscompile silently.
  A safe borrow is the referent's byte address: a local whose place is borrowed lives in its
  function's frame on a shadow stack in linear memory (a `stack_pointer` global past the
  static data, grown on demand), and every other local stays in wasm locals. A borrowed
  `static` is its baked value placed once in the static data, so every borrow of it is one
  address. A `static` holding a `shared mut` field (M18) is placed there too and read from
  that place, never baked into the code, since writes into the field change it. Wasm memory
  has no read-only part, so this needs nothing else. A frame holds a value in its slot layout,
  8 bytes per slot (not the natural-alignment, packed-field byte layout ruled in
  halvko/must#16), so T25's addresses do not hold on this backend (#307).
  There is no runtime aliasing check: the backend compiles safe borrows only
  because every loan refusal plants a trap (`mir_checked`, M14), so a change that stops
  planting one revisits P06. A borrow in an `extern` signature, parameter or result, is the same
  address; the declaration's `unsafe` vouches for its contract as for the rest of the
  signature: an address passed in is not kept past the call, and one returned is a live
  referent for the region its type names. A raw pointer is the same address, and `.&raw` makes
  a local live in its frame exactly as a borrow does; `add`/`offset` step by the pointee's size
  in bytes (8 per slot), `copy` is `memory.copy` (skipped at length 0), `dangling()` is an
  address past 4GiB, and `==` compares addresses (M03 leaves the rest unspecified). Nothing the
  interpreter detects as UB is checked. An address in a signature that crosses the boundary,
  an `extern`'s or an `export`'s, raw or borrow, is refused unless it points to 64-bit integers
  or arrays of them: the foreign side would read
  narrower values' slots as bytes, and record fields in definition order rather than this
  backend's name-sorted order (X14). A scalar in an `export` signature crosses at the
  target's width: an integer of 32 bits or fewer, `bool`, `char` and an address as `i32`, and
  any other integer as `i64` (`usize` and `isize` too, until they follow the target, #305), so
  a stock WASI engine accepts the module. A `str`, record, array, enum or function value in an
  `export` signature is refused: nothing foreign reads this backend's slots. An `extern`
  signature carries by value what T25 lists (integers, `bool`, pointers, `ordered`
  enums), at the same widths; this backend refuses an `ordered` enum (#307).
  An `export` whose value is an `extern` item is refused too (#327). Each `export` item
  (G33) is compiled with its signature at those widths and exported under its name; the
  module's own calls to it use the same signature. Without `-e`, a project with `export` items is
  compiled from them alone (a WASI command's `_start`), and one with none takes `main()`
  when `main` names a value in the file's scope. `-e` adds an entry, exported as `main`,
  beside the exports. The entry is found in the named file but the exports in the whole
  library, which compiles to one module (M05). No item can export a name the module exports
  itself (`memory`, the trap globals, the entry's `main`).
  Monomorphization's own limits are refusals too: a body that recurs at an ever-new
  instantiation of itself is named after a fixed number of re-entries counted across the whole
  cycle (polymorphic recursion), and a call chain too deep to walk safely — even one with
  nothing recursive in it — is refused by depth alone. Both are refused by name before the
  walk can exhaust the stack budget `compile` documents (8 MiB), which its callers are
  contracted to provide.
- Findings from the wasm backend that bind later work. MIR's erasure forces the backend to
  re-derive type arguments by unification, which is inference done twice and incomplete in
  principle (X10); the pre-mono LIR is where the fix belongs. MIR field order is name-sorted
  (X14). Function values being compile-time constants is the only reason dictionaries fully
  resolve; closures will force a table, indirect calls and a real calling convention. `str`
  decided a platform ABI by accident: an offset/length pair plus one generated support
  function, the first exception to "no runtime". Static identity (C01) is not implementable
  in a register-only model.
- **P08** Codegen direction: an SSA-based LIR below MIR, still pre-monomorphization, where
  inlining and optimization happen before the backend, so backends receive less garbage and
  specific optimizations can be guaranteed rather than hoped for. Direction, not commitment;
  compatible with everything sealed. What this layer may assume waits on the aliasing model,
  once ruled — X12.
- **P09** The command surface. `run` exits 0, 1 for a trap/panic/runtime error/UB, or 2
  for a usage or file-IO failure; `check` likewise. `compile` exits 0 once a module is
  written, 1 on a refusal (an unsupported construct, named and located), 2 on a usage or
  file-IO failure, and `check`'s own exit code when the file does not check clean (nothing
  is written in that case). Warnings never affect the exit code. A diagnostic line carries a
  fixed prefix word per kind — `error:`, `warning:`, `panicked:`, `runtime error:`,
  `undefined behavior:`, `usage:` — each naming something wrong with the program or the
  invocation, and a line that reports nothing wrong carries none, so a prefixed line always
  means something is wrong. Unprefixed accordingly: `run`'s one-time note to stderr on a real
  terminal, `reading from stdin — end input with Ctrl-D`, written before the first stdin read
  blocks. Piped or redirected stdin never sees it. On the `read_line` path the note follows
  that read's own flush (P03), so it cannot overtake a program's own unterminated prompt; the
  `read(buf, len)` primitive flushes nothing first, so there a prompt can still trail the
  note. The frame limit is 10,000, and the message quotes the number.
- **P11** The debugger runs in-process on the const-eval interpreter (X08): same MIR, same
  machine, same UB findings.
- **P12** `match` completions. Two things keyed off the scrutinee: an
  arm-list template that writes the rest of the statement (every variant,
  payload bindings and arm bodies as tab stops in definition order), and
  scrutinee ranking that re-orders the expression set so enum-typed values
  lead, ordered by definition-scope distance (scope-chain hop count, not a
  hand-written tier list, so closures inherit the rule), then enum-typed
  items, then `fn`s (local or item) whose call produces one. The order
  guesses how likely each candidate is as a scrutinee: local over global,
  easy to match on over hard, useful over pointless. A variant
  (`Shape::Circle`) is a pointless scrutinee, so it keeps its ordinary
  rank, below every local.
  Nothing is suppressed. The template lives on an explicit invoke plus a
  quick fix on the non-exhaustive-match diagnostic, not on a trigger
  character. Snippets are indented absolutely: Zed's snippet path shifts the
  body by the indents query's suggestion for its first line minus that
  line's own indentation, which is zero for an absolute arm list that opens
  on its own line. A generated stub (a match arm, a missing impl member)
  gives its binders plain, usable names, never `_`-prefixed ones: the
  unused-binding warning and its rename fix cover them.
- **P03** `print` emits exactly what it is given: `str` only, no newline, no formatting, no
  interpolation. The CLI runner writes to `stdout.lock()` — Rust's own line buffering, no
  per-call flush — and flushes it explicitly before a crash report and before a blocking
  stdin read, so a program's output precedes both the report it led to and the prompt it is
  waiting on; the DAP console forwards each write to the client as its own event, since
  waiting for a newline that may never come would withhold output indefinitely.
- **P04** stdin is a library. Buffering, line boundaries, CRLF stripping, blank-line versus
  end-of-input, compacting a partial line, and handing a line out without copying are ordinary
  Must code over one byte-moving `extern` item (P05) plus the blesses (T17) and the heap builtins —
  see `examples/stdin_lib.must`; the `read_line` builtin is the convenience, not the
  mechanism. Short reads are real and are not end of input; an I/O error rides the return
  value so a lifting wrapper's error arm is reachable; the destination range is judged before
  the read, so a trap never eats input. `read_line()` still returns the compiler-provided
  enum `ReadLineResult = enum { Line(str), End }`, minted the way `AllocResult` is
  and shadowable by a file's own declaration of the name. The line rule — strip the
  terminator (`\n`, and a preceding `\r`, so CRLF reads as LF), a blank line is `Line("")`, a
  final unterminated line is still a `Line`, `End` is genuine end of input — is the machine's
  own, applied to whatever bytes a host hands back, so every host obeys it rather than
  restating it. A failed read crashes the program; the enum carries no error arm. A host with
  no stdin hands out `End` rather than blocking or inventing input — the debug adapter and
  the editor's run lens both do. Refused in const contexts by the same judgment as `print`.
  The wasm backend refuses `read_line` by name (P06).
- **P10** Semantic tokens are served full-file from the server and bound to the parser: one
  keyword table generates the set, the highlighter enumerates no kinds, and a drift guard
  walks the whole syntax-kind enum. The legend grows by appending, so existing indices never
  move.
- **P15** A bound is a completion source. BOUND-directed dot-candidate enumeration has one
  home, and the completion view asks resolution's selection rule rather than restating it, so
  what `w.` offers follows what `w.push(x)` resolves to. A name carried by two bounds is
  decided by name alone: receiver shape never narrows a bound-directed ambiguity, even when
  only one candidate is shape-viable. A CONCRETE receiver's dot follows G13's per-shape rule
  instead: it offers the inherent members, the members of every trait implemented for the
  receiver's type (from either side of the impl, labeled by the requirement's name) and the
  builtin members. On either receiver each row writes a call that resolves to its member.
  Where the dot-call would be ambiguous under that receiver's rule, the member is still
  offered, labeled by its path and ranked as any member, and writes the G13 path-call escape
  with the receiver as the first argument (`Ord::ord(x.&, $1)`), so every reachable member
  stays one accept away. The path uses the name the file knows the trait or type by, an
  import's alias included, and the ambiguity error spells its escapes the same way; a member
  whose trait or type the file can't name is not offered. One recorded divergence from what
  a call there would resolve to: a nested body is still offered its enclosing bounds.
- **P16** Completion writes the borrow the compiler will not (G14). On an owned receiver the
  dot also offers members and requirements taking `Self.&` / `Self.&mut`, and accepting one
  rewrites the dot as `.&.` / `.&mut.`, so the user lands on the licensed borrow-receiver call
  rather than the no-auto-ref refusal. The edit starts at the dot, and clients filter on the
  text from the edit's start, so its filter text is `.name`. A dot item whose call the checker
  would refuse is still offered and sorted last, and its place in the list is the only sign of
  the refusal: the row shows the member's type, which reads the same whether the receiver can
  provide its `Self.&mut` or not. There is no marker label, because one would push that type
  out of VS Code's list row. Accepting the item puts the borrow error on the call, which names
  what blocks it. Refused means the call needs `Self.&mut` and the receiver can't provide one,
  because of its type's borrow layers or the place it is read from (an immutable root, a
  `static`, a shared or raw step). Examples: `.&mut.add()` on an immutable root, `add()` on
  `Counter.&`, `*.add()` on `Counter.&mut.&`, and `s.*.c.add()` with `c: Counter.&mut` and
  `s: S.&`.
- **P17** Completion writes turbofishes the grammar requires, whole or up to `::<`. After a
  type's `.`, or a partial head such as `&` (a trigger character) or `&m`, a borrow pointer
  completes whole (`&::<@a>`, `&mut::<@a>`; a region is required everywhere), one candidate
  per head and declared region, plus `&raw`, which takes no region. An expression's `.&`
  offers the same heads with no turbofish, since an operation never carries a region (G11). A
  construction field's `x: p.` with no value after it is decided by `p`, as in checking: a
  type gets the heads, and a value is the retired value spelling, which completes its fields.
  Once the turbofish has begun (`&mut:`), candidates are a complete `::<@a>`, and a join
  member (`@˽ + @b`, `@a + @˽`) a bare region the join lacks.
  In a signature a fresh region is offered too, declared in the binder of the item's fn
  literal or the member's fn type (after its last region, or a new `fn::<@a>`); no other fn
  type has a binder. A parameter ranks first a region no other parameter names, a return type
  one a parameter names. Where a region is inferred, `@_` leads. A generic type named as a
  type (`Buf`, an arity error alone) inserts `Buf::<` and stops: a `>` a completion writes is
  not one the editor pairs. Generic `fn` mentions get no turbofish, since inference normally
  supplies it.
- **P18** Completion writes the place chain the expected type asks for (G14). A dot's chains
  are `*` per borrow layer of the receiver, then optionally a field, then `*` per borrow layer
  of that field or a borrow of it; a borrow of the receiver itself is one too. A field read
  (`p.*.x`) is always offered; any other chain only where it reaches the position's expected
  type, that is, the position takes it as a value: the type itself, one that widens to it, or
  a `&mut` degraded to the `&` it expects (M07); a `fn` whose result fits does not reach it.
  Such a chain leads the list: `n.*.*`, `n.&`, `other.*.x.&` where `usize.&` is expected,
  `p.*.r.*`. A borrow takes the expected mutability. This is what Rust's auto-ref and
  auto-deref would have inserted, written out, because must's compiler inserts only the
  reborrow of an existing borrow (G14). A chain that reaches the expected type and that
  the checker would refuse is offered and sorted last, as in P16, judged through every borrow
  the written place goes through: a borrow the place can't give (a `&mut` through a shared
  layer or a non-`mut` root, either flavor straight through a raw pointer), a value that
  can't be copied out of its borrow (M07), a borrow that can't live as long as the
  signature region the position asks for, or a region below the value's own borrow that
  isn't the same as the position's (M09).
- **P13** The examples smoke target checks and runs every example against recorded snapshots
  under a timeout, so a hang fails naming the file, and a coverage guard fails if an example
  ships untested.
- **P14** Roadmap: AoC puzzles, then a small embedded OS, then self-hosting. The embedded stage
  makes bare-asm entrypoints, layer-0 purity, linker placement and volatile access scheduled
  requirements.

## Discarded

- **Tracing GC and pervasive refcounting** — fail the embeddability checklist before pause
  times or throughput come up, and independently fail no-runtime. **A runtime of any kind** —
  this is what killed algebraic effect handlers, ambient-context calling conventions, and
  unwinding. **P01 P02**
- **Unwinding through host frames** — errors cross a registered boundary; traps map to a panic
  hook. **P02**
- **A hidden context parameter on every call** — non-allocating functions pay an ABI slot.
  **P01**
- **A byte-addressed interpreter memory** — commits to layout now and removes the structured
  value representation that debugger rendering, value display and structural equality depend
  on. Nothing in the typed model has to be undone for a codegen-era byte model. **A flat
  linear memory** — address reuse makes use-after-free silently read new data, and the
  interpreter stops being a UB detector. **Handle/path fakes with no allocation table** —
  cannot represent heap allocations. **P11**
- **`{` as a completion trigger character** — fired the template at the least wanted moment;
  replaced by the quick fix on the non-exhaustive-match diagnostic. **P12**
- **`print` as an ordinary `extern` item** — `str`'s (offset, length) pair is a platform ABI
  this backend decided by accident, and no user-written signature can spell it today.
  **P03 P05**
- **A `Mode`-level terminal hook** — eval's `Mode` stays terminal-ignorant across all of its
  constructions; the hint belongs to the CLI's own wrapper under `RunMode::input`. **A `note:`
  prefix on the hint** — `= note:` already means a sub-line of a failure report. **P09**

## Re-evaluate when

- **P07** The module is wasm32 while `usize` stays 64-bit; a borrow's address is 32 bits
  carried in an `i64` slot. Sound while safe code cannot turn a pointer into an integer. The
  ruling is already made (halvko/must#16): pointer width is platform-specific and `usize`
  follows it. Implement it before a pointer can become an integer in compiled code.
- **Closures land** — the backend needs a table, indirect calls and a real calling
  convention, and "dictionaries resolve away completely" ends. **P06**
- **Name-only bound ambiguity bites in practice** — shape narrowing (picking the one bound
  whose signature the receiver can actually take) is the named relaxation, on the condition
  that the refusal keeps naming both traits and their spellings. **P15**
- **An LIR is built** — the wasm backend's re-derived type arguments get fixed there, and
  guaranteed optimizations live there instead of being hoped for. **P08**
- **An `extern` item can take a borrow** (halvko/must#286) — today its signature cannot
  bind a region, so a borrow in an `extern` signature is reachable only from a unit test.
  **P06**
- **FFI is designed** — it owns the `extern` surface (`extern` data is reserved there), symbol
  mangling, export units, and whether Must can claim no-alias equivalents on a native backend.
  **P05**
- **The `str` platform ABI gets a second customer** — decide it on purpose before anything
  else depends on it. **P06**
- **`RunMode::read` flushes before it blocks too** — the stdin hint's ordering guarantee
  holds only on the `read_line` path today, so the note can precede a newline-less prompt
  written before a `read(buf, len)` call. **P09 P03**
- **The match-arm template's no-braces shape misplaces in Zed** — that
  shape opens mid-line (`match s {`), where Zed measures the shift from the
  `match` line's own indentation against the text's column-0 `{`, so an
  absolute body moves right by that indentation; a relative one would land,
  as it would in clients that prefix continuation lines with the line's
  indentation. Read off Zed's `Buffer::edit` and `suggest_autoindents`, not
  seen live: check in Zed, then let the two shapes differ in `match_template`.
  **P12**
- **Completion layers designed, not built**: values that yield an enum one
  step deep (hierarchy and perf unresolved), and importable enums, moot
  until modules exist. Streaming is unavailable; the protocol's only
  mechanism is marking a list incomplete so the client re-queries. **P12**
- **Two open debug-adapter bugs**, not decisions: with loops and unfueled run mode an infinite
  loop hangs the session with no interrupt path; and breakpoint arrivals are deduped by
  frame/line/column, so a breakpoint in a loop body fires once per frame. **P11**
- **A checked build profile** — a codegen-era option with a measured cost:
  generational-reference checking at 2–10.84% overhead; Must's typed abstract memory is that
  idea with an infinite-width generation. **P11**
