# Grammar and syntax

## Conclusions

- **G01** Expression-first, greedy across the brace. Everything in statement position parses
  as a full expression unless it is statement-only (`let`, `let mut`, assignment, empty `;`,
  an item) or ends in `;`. There is no block-like special case: `if c { } - 1` is one
  subtraction. A token sequence has one reading everywhere.
- **G03** A block-tail ends its own statement. A statement whose expression ends in `}` needs
  no `;`. The rule asks the token, not a list of node kinds, so any brace-ended form added
  later self-terminates. `;` stays legal; every non-brace-ended expression still needs one;
  value positions are untouched (`let x = if c { 1 } else { 2 };` keeps its `;`, because what
  closed was the value).
- **G02** `;` terminates, `,` separates (trailing comma tolerated), and a value ending in `}`
  needs no separator.
- **G24** Evaluation order is left-to-right source order everywhere, dot-calls included: a
  call's receiver evaluates before its arguments, and a by-value operand is read (or moved)
  where it is written. The one split is a call's `.&mut` operand (written, or a reborrow G14
  inserts): its place (root, index values, fields) is evaluated in source order, and its
  mint happens at the call, after every operand. So `dp[i].&mut.push(dp[i - 1][j])`,
  `push(v.&mut, v.len())` and `Pair::Both(v.&mut, v.len())` are accepted. Nothing is reserved
  at runtime (the `&mut` starts `Unique` at the call, M10); statically the place is frozen
  until the call: later operands may read it but not write, move or `&mut`-borrow it, and an
  exclusive borrow of it still used later is refused where the operand is written (M22). So
  the mint sees the place as it was where the operand is written, except for a `shared mut`
  cell (#186) changed through a shared borrow. Every other borrow, `.&` or nested inside an
  operand (a literal's field included), is minted where it is written.
- **G04** The cross-line continuation lint. G01's price: a statement that genuinely starts
  with `-`, `(` or `[` after a block-tail statement needs an explicit `;` above it. A warning
  fires on exactly that: a `}`-ended expression continued by a continuation token with a
  newline between them, only where a separator could have ended it (expression statement,
  block tail, match arm). On the same line there is no warning; the operator next to the `}`
  is the affirmation. The newline is looked for in trivia, so a block comment spanning lines
  also fires it. The split is offered as a fix only where the split reading is a program.
- **G06** Turbofish everywhere. `::<...>` applies const and type arguments in every
  position; `[...]` means `Index` on a value. Each sigil names one operation. Turbofish
  is always spelled, and type-vs-const is routed by form, never by position, so trees
  stay stable under declaration edits.
- **G07** Tuple access is `t::<0>` (ruled, not built): tuple access is const application.
  `t.0` is rejected on the float token-splitting hazard.
- **G08** Deref is postfix: `p.*`, chaining with `.field` and call parens without
  parentheses, which removes the wrong spelling: `p.*.hp = 0` is the only way to write it.
  Address-of is postfix too: `x.&raw`, with the type twin `T.&raw` — no prefix place
  adaptor (deref, address-of) exists in the grammar. A retired spelling is an ordinary parse
  error (see Discarded), with two exceptions that #220 removes: the prefix spellings
  `&raw x`, `&x`/`&mut x` and their type twins, which superset-parse into the postfix node
  with a migration diagnostic; and `without forget` (G21).
  Plain `x.&` / `x.&mut` and the type twins `T.&` / `T.&mut`, with no `raw`, are the SAFE
  borrows; the type form carries the region turbofish (`T.&::<@a>`), required everywhere,
  since no elision exists yet for a hand-written type, and the expression form carries none
  (G11).
- **G09** The region sigil is `@`: `@a`, wildcard `@_`, join `@a + @b`, binder slot
  `fn::<@a, T, const N>`, outlives clause `@a: @b`. Chosen because `@` is unclaimed; migrating
  it would be mechanical.
- **G10** Region binders come first, and a call spells no region. A written turbofish spells
  type and const arguments only; a written region, named or wildcard, is refused per argument,
  so the fix is one token. Arity messages count spellable slots only, and a written region
  suppresses the arity report, since no count is trustworthy until it is dropped.
  `fn::<T, @a>` is a syntax error: a turbofish spells the binder minus its regions, which only
  reads correctly when the elided part is a contiguous prefix.
- **G11** Regions are written only in type positions; an operation never carries one.
  `x.&::<@a>` is refused; the annotation says the same thing at the same site. The general
  form is `_.&::<@a>`, a hole referent under a written region, the only spelling that works
  for an fn-typed value. This is a spelling cut, not a semantic one.
- **G12** Record literals construct with `=`: `struct { x = 1 }`, spelled out
  `struct { a: usize = 10 }`. Colon means has-type, everywhere, so a field's annotation is a
  real type and fn, pointer and array field types are first class. Shorthand `struct { x }` is
  `struct { x = x }`.
- **G31** `shared mut` before a field's name marks it shared-mutable (M18). `shared` is a word
  only there, before `mut`, so a field may still be named `shared`. Only a `type`
  declaration's struct takes it: a construction defines values, and a record type is
  structural, so two spellings of one shape would differ by a flag.
- **G20** Block comments nest. Both comment spellings lex to one `COMMENT` kind. An unclosed
  `/*` swallows the rest of the file; every still-open `/*` gets its own diagnostic, and only
  the innermost gets a fix, because nothing in the file says where the others were meant to
  end.
- **G13** Fields and members are separate namespaces, and the SYNTAX decides which one a name
  reaches: a bare dot always reads the field, and call syntax resolves to a dot-callable
  member — inherent or trait-impl alike. A name carried by MORE THAN ONE carrier that takes
  the call from the receiver's shape as written (an inherent member, each trait-impl member,
  an fn-typed field, in any combination) is one call-site ambiguity error naming every
  candidate's exact spelling, with a related location per candidate — no fall-through: a
  trait impl may live in the trait's own chain, nowhere near the type, so silent shadowing
  either way would be action at a distance. Counting by shape lets `x.f()` and `x.&.f()`
  each resolve to a different carrier; a bound-directed call deliberately decides by name
  alone (P15). A builtin member (`str`'s `next_char`) is reached only when no user carrier
  takes the call from the shape: a user member shadows it rather than conflicting with it,
  since a builtin has no declaration for the error to point at. Three escapes exist:
  the field's `(v.name)(...)`; the full named-Self form `Trait::<Self = Type>::member(...)`
  for a trait member (short forms stay available when unambiguous); `Type::member(value)` for
  an inherent member. `Type::m` where `m` names a member a trait provides for `Type` (not
  `Type`'s own) is its own `QualifiedTraitMemberOnType` diagnostic, naming the trait spelling
  it should have used instead. There is no collision error at declaration — the getter idiom
  is legal.
- **G17** String escapes are `\n \t \r \\ \" \0`; anything else after a backslash, and a
  trailing lone backslash, is an error anchored at the escape inside the token. Strings stay
  multiline — a literal newline inside a string is still legal. The lexer and the decoder
  share one table (`syntax::unescape_char`), so they can never disagree about what is an
  escape. `\u{...}` and `\xNN` are answered "not supported yet" rather than "unknown", in
  both literal forms from that one table: the design holds room for them, so calling either
  unknown would send the reader hunting for a spelling that is already spoken for.
- **G16** Full keywords: `raw unsafe with impl for trait requires extern export only`
  (`const`, `struct`, `enum` are contextual expression-starters). `extern` and `export` also
  OPEN an item, after `static`/`const`/`type`/`trait`, and `unsafe` leads `extern` or `export`
  there as the vouch marker of an `extern` item (G22) or an `export` item (G33) — the one
  item-position spelling of a keyword that elsewhere only opens expressions (`unsafe { ... }`)
  or a type (`unsafe fn(...)`, G23).
  One `keywords!` table generates the set — `from_keyword`, `is_keyword`, and the table
  itself — so the highlighter (P10) and completions classify a keyword by asking, never by
  enumerating kinds.
- **G15** `return` is an expression of type `Never`, constrained through the same seam tail
  expressions use (an annotated return type blames the operand and cites the annotation; an
  inferred one is pinned by `return e` exactly as by a tail). It targets the nearest enclosing
  `fn` literal; `return` inside a `const { }` block is reserved: it should bail from the outer
  fn body, which needs cross-body machinery (a `fn` literal nested in the block is its own
  body); `return` at an item initializer's own top level is an error. A block with no tail,
  one of whose EXPRESSION statements diverges (any of them, not only the last), is itself `!`
  (not `()`), so `else { return 0; }` and `else { break; }` — with the semicolon everyone
  writes — type-check. A `let` initializer that diverges is not counted yet — `let x =
  return 1;` types the block off the binding, a step toward reachability analysis this rule
  isn't.
- **G14** No auto-deref, ever, and no auto-ref, with one bounded exception. Resolution never
  reaches through a deref, so an outer name disappearing can never silently re-resolve. The
  exception: the compiler may insert a safe borrow of `x.*` where `x` is already a borrow;
  never a borrow of `x` itself; never a raw borrow. The first clause licenses implicit
  reborrow and degradation (M07); the second separates reborrow from auto-ref; the third
  stops a call site minting `x.*.&raw` and laundering a region (M08).
- **G25** A bare pattern name never reinterprets as a variant: it binds fresh with a
  shadowing warning, and `::Circle` is the variant spelling. The sigil also works in
  expression position as reject-only sugar: it reads the position's expected type (T05) and
  nothing else, so it resolves wherever an expectation reaches and is refused elsewhere
  with the qualified spelling named. The qualified spelling stays canonical.
- **G27** `mut` before a binding name in a pattern (`::Char(mut c, _)`, `mut x =>`,
  `[a, mut b]`) marks that one binding assignable, exactly as `let mut` and a `mut` parameter
  do. It is about the binding, not the matched data's shape, so it changes neither dispatch
  nor coverage, and `mut _` is refused as a hole that can never be assigned. Nor does it
  change the binding's type: a `mut` binder has the type a plain one would (a variant has its
  enum's type, T04).
- **G28** The unit value is spelled `()`, like the unit type, so a value and its type read
  the same. `( )` with only trivia inside is the unit value, never an empty group; the unit
  value otherwise comes from an empty block, a bare `break` or `return`, and an `if` with no
  `else`. If tuples land, `()` is the empty tuple. **G07**
- **G29** One pattern grammar serves match arms, `let`s and parameters, nested to any depth:
  `mut? name`, `_`, records, newtypes, arrays (`[a, b]`, exactly the array's length),
  variant patterns and literals. A `let` or parameter pattern is a one-arm `match` that must
  be exhaustive; one that can fail to match is an error on the pattern naming what it misses
  and saying to use `match`. Like any broken pattern it traps with the same message before
  reading the value: before its `let` runs, or on entry to its `fn`. Through a borrow every
  binder at every depth binds a borrow of its part, as in a match arm (M13).
  A record field is `mut? name`, binding the field under its own name, or `name = pattern`,
  matching it against a pattern (`struct { a, b = c, d = ::Some(0) }`), construction's
  mirror image.
- **G21** `only` is the capability ceiling clause (T20). One production, one home:

  ```
  item        := ('static'|'const'|'type'|'trait') pattern (':' type)?
                 '=' rhs (with-group | only-clause)* ';'
  extern-item := 'unsafe' 'extern' '(' provider (',' string)? ')' 'static' pattern ':' type
                 (with-group | only-clause)* ';'
  only-clause := 'only' name-ref ('+' name-ref)*
  ```

  `with` attaches and `only` caps; they share the trailing slot in either order, parsed by one
  loop, on every item head — an `extern` item, which has no `= rhs` to trail, reads them too, so a
  ceiling written on one is a refusal rather than a parse cascade. Capability names are
  ordinary name refs composed with `+`, and `+` here names one ceiling per ladder, so two
  rungs of one ladder contradict rather than accumulate. A ceiling is written once per
  declaration per ladder; a generic parameter takes no capability clause.
  The retired `without forget` is recognized in both old homes and consumed, so each site
  is one diagnostic and the item after it parses (a G08 leftover).
- **G18** A character literal holds one Unicode scalar value; escapes are the string set
  with the quote swapped, so only the delimiter that would end the literal needs one. The
  scan is line-bounded, unlike a string's, so a half-typed quote costs one odd token on its
  own line instead of the rest of the file. Known and accepted: two odd quotes on one line
  pair up.
- **G19** Literal patterns (char, integer) bind nothing; dispatch is a chain of equality
  tests in source order, first match wins. A scalar match always needs a `_` arm, as policy,
  not arithmetic: a `u8` is listable in 256 arms and still needs it. A repeated literal arm is
  an unreachable-arm warning keyed on the value, not on its rendering. An integer literal
  pattern is scrutinee-typed: no suffix, no default, so the scrutinee is its defining use and
  out-of-range reuses the expression side's check. Every literal kind parses into the pattern
  node; validation names the kinds not supported yet. An integer pattern may carry a leading
  `-`, owned by the pattern node rather than an operator, and folded into the value where the
  width is known; nothing else takes a sign, so this is no pattern-expression grammar. The
  G03/G04 collision is answered by G04's lint: in arm position its `,` split is offered exactly
  when the next line reads `- <integer> =>`.
- **G23** `unsafe fn(...)` is a type, not a modifier (T19): the same modifier slot on a fn type
  that `const` rides on a fn literal, so both spellings are one `FN_TYPE` node. The type
  grammar claims the keyword outright, since no other type can begin with `unsafe`, so a bare
  `unsafe` in type position is a named mistake and the type after it still parses. A
  colon-declared member signature's own `unsafe` stays reserved, and so does the marker on a
  fn LITERAL: the value's type carries the fact, so that spelling could only sugar an
  annotation.
- **G22** An `extern` item is a declaration with no value:
  `unsafe extern(libc, "write") static write: unsafe fn(i32, u8.&raw, usize) -> isize;`.
  `extern` says the name comes from outside; `unsafe` VOUCHES that the written signature is
  what the other side provides, a claim nothing here can check. Both are required, in that
  order, before `static`. `extern` takes the provider and optionally the foreign name, which
  defaults to the item's name. The provider is a record literal with a `lib` (and an `abi`,
  reserved: none but the target's exists yet), or the name of a `const` whose value is one,
  written out, since hir reads it before anything evaluates (#321). The declaration is the
  whole contract, so the type is written in full and nothing else is: no initializer (a
  written one makes it an ordinary item), a fn type only, no `_`, an unwritten return type
  is `()`. Calling it costs what its fn type says (T19), not more because it is `extern`.
- **G32** A fixed layout is an argument of the type literal's keyword, before any binder:
  `type Iovec = struct(ordered) { buf: u8.&raw, len: usize };`,
  `type Errno = enum(ordered, u16) { Success, TooBig };` and `struct(ordered)::<T> { .. }`
  (T25). The rule is named and required, like the enum's tag type, so a later rule gets a
  name of its own. A layout fixes bytes, not linkage, so it is not spelled `extern`. Only a
  `type` declaration's literal takes one, not a record value or a structural record type. A
  tag on a struct, an enum without one, and a payload on an `ordered` enum's variant are
  refused.
- **G33** An `export` item is a value this side defines and the host calls by name:
  `unsafe export("_start") static start = fn () -> () { ... };`. The name is a required
  string literal, the other side's spelling, so it need not be a Must name. Unlike an
  `extern`'s, it has no default: it is the module's interface, and renaming the item must not
  change what the host finds (a renamed import fails when the module loads; a renamed export
  only when the host calls it). Only a `static` takes the marker, it comes before the keyword
  and after `unsafe`, and an item is `extern` or `export`, never both. The value is one
  function: not data, not generic. Export names are library-wide (M05): two items exporting
  one name are both an error. Which types the signature may hold is the backend's call (P05),
  unlike an `extern`'s, which T25 lists. The signature is the host's contract: an argument its
  type does not hold is the host's error, and nothing checks it. Declaring an export is a vouch,
  written `unsafe` as for an `extern` (G22), but for the name, not the signature: an exported
  name is global to the host, and on a native target to the linker, where it can replace a
  symbol other code relies on (`alloc`). The author vouches that nothing relying on the name
  breaks. A wasm export cannot replace anything, but the rule is the same on every target. The
  names a backend exports for its own host are that backend's, refused when it compiles (P06).
- **G30** An import is an item: `use file::name;`, `use dir::file::name;`, or a braced list
  `use file::{a, b as c};` (trailing comma tolerated, G02). Everything before the imported
  names is a file path (directories, then the file), each segment ending in `::`; the imported
  names follow, each optionally renamed with `as`. There is no glob: `use file::*` would bring
  in names nobody wrote down. What an import resolves to is a module rule (`modules.md`).

## Discarded

- **Migrating retired spellings** — a retired spelling superset-parsed into the
  live node with a migration diagnostic and a rewriting fix. Dropped while the language
  moves fast and has no users to migrate: a retired spelling is an ordinary parse error.
  Worth revisiting once there are users. **G08 G21**
- **`const { }` bounding `return` the way it bounds `break`** — reachable (a `const` block
  is a separate MIR body) but a different construct wearing the same spelling; the exit
  should leave the outer fn. **G15**
- **Rust's block-terminates-statement rule** — it buys the same self-termination as G03; the
  two differ only in what a following continuation token means. Refused because it is a second
  grammar: the same tokens read differently in statement and expression position. Must's price
  is the mirror image and lands on the rarer shape. **G01 G03**
- **Non-nesting block comments** — the use case is commenting out code, and code containing
  its own `/* */` is what a non-nesting scanner cannot survive. **Blaming a single `/*`** —
  outermost-only points arbitrarily far from the typo; innermost-only leaves outer levels
  silently open. **G20**
- **Prefix deref `*p`** — purely to make users write `(*p).x`. **Auto-deref as the escape
  from those parens** — a conversion policy with inference consequences, not a spelling.
  **G08 G14**
- **`*const T` / `*mut T`** — Rust's pointer-syntax regret: the ergonomic spelling went to the
  type users should reach for last, and `&T`/`&mut T` were later claimed for references.
  **`&x as *const _`-style address-of** — materialises an intermediate reference asserting
  validity and alignment, instant UB for packed fields and uninitialised memory. Must has no
  reference to materialise. **G08**
- **Go-style binders on the name** — items are `name = constructor` and binders belong to the
  constructor. **Positional type-vs-const parsing** — trees would move under declaration
  edits. **G06**
- **Brackets everywhere** — Go's cost without Go's mitigation: explicit binders make
  expression-position instantiation mandatory, which is exactly where brackets are ambiguous;
  it also hits three other mechanisms and buys about two characters per site. **Brackets in
  type position only** — two spellings for one concept, the wart turbofish-everywhere kills.
  **G06**
- **Written region arguments at a mention** (`f::<@p, @q>`) — a call spells no region, and
  the substitution they fed was retired with them. **`@_` on a call or a borrow operation** —
  an omitted turbofish already means it, and an operation has no slot for a kind message to
  presuppose. **Refusing the whole list when one region is written** — per-argument refusal
  keeps the rest usable. **G10 G11**
- **`x: 1` record construction** — colon is has-type. **G12**
- **A hard error on field/member collisions** — non-local under two impl homes, and it
  outlaws the getter idiom. **Fall-through to a same-named field** — silent action at a
  distance: a new trait impl could otherwise silently reroute an existing field call. **G13**
- **Dot-calling a module-level fn (UFCS-style)** — only members resolve through the dot,
  so a call site can never be silently re-routed to a distant module fn; the diagnostic
  says to call it directly instead. **G13**
- **`with`, `impl`, `for`, `trait` and `requires` as contextual keywords** — the attachment
  and trait-declaration grammars need them at positions where an identifier is also legal, so
  they are full keywords like `raw` and `unsafe`; an identifier with one of those names now
  dies in a parse cascade with no reserved-word hint. `export` (G33) is a full keyword for the
  same reason: `export(..)` begins an item where an expression could stand. **G16**
- **Silent reinterpretation of a bare pattern name as a variant** — footgun. **G25**
- **`static read = extern fn(...)`** — `=` followed by something that is not a value, so the
  reader had to un-learn what `=` means. Removed: `extern` marks items only, so `extern fn`
  in an initializer is an ordinary parse error. **G22**
- **Unvouched `extern` items allowed / an `extern` item unsafe to call because it is
  `extern`** — the conservative stopgap G22 shipped with: every `extern` item was declared
  `unsafe fn` regardless of its real call price, because the DECLARATION-side vouch had no
  spelling of its own and granting a safe-to-call `extern` item would have left that
  obligation with no home at all. The vouch marker (`unsafe extern(libc) static ...`) is that home,
  so the stopgap is retired: the TYPE alone now decides the call price, and an `extern` item
  declared `fn(...)` is free to call, direct or through a binding — a boundary owes two
  obligations, and each one now has its own spelling, so neither has to borrow the other's.
  **G22 T19**
- **Ranges** in patterns — they ask what order a
  scalar has and whether listing can exhaust a type, which is exhaustiveness work, not
  spelling. **G19**
- **A null literal** — abstract memory has no address zero to spell. **Pointer ordering** —
  meaningless there. **G08**
- **Region sigils that lost**: `'a` (a three-way contest for `'` with char literals and loop
  labels, and it forces the char question first); `` `a `` (hover markup is markdown, so every
  hover would escape it forever); `region a` (form disambiguation forces the keyword to repeat
  in argument position); bare `a` (no form left to spell "infer this region"; identical trees
  for different kinds); `%a`, `^a`, postfix `a'`. **G09**
- **`t[0]`** — one sigil, one operation; it may return as an ordinary `Index` impl.
  **`t.0`** — float token-splitting hazard. **G07**
- **`<T as Trait>::m`** — bare angles violate turbofish-everywhere, and it spends `as`
  while casts are undecided. **G06**

## Re-evaluate when

- **The field/member call ambiguity proves too noisy in practice** — strict-first chose a
  hard error over silent fall-through precisely because a new trait impl reaching a type from
  its own remote chain could otherwise reroute an existing field call; relaxing back to
  member-wins-plus-a-lint is the named fallback if the error annoys more than it protects.
  **G13**
- **A doc-comment convention lands** — `/**` and `///` carry no meaning today so that adopting
  one is free to pick its spelling. **G20**
- **Shift operators land** — turbofish needs token-splitting against `>>`. **Floats
  land** — the defensive float grammar stops being free. **G06 G07**
- **Tuples are built** — postfix turbofish on arbitrary expressions, construction,
  patterns, arity limits and the unit-tuple question. **G07**
- **Regions on type declarations land** — decide whether a type mention's own list
  (`Pair::<usize>`, as a type or in a construction call) elides them the way a call's does.
  Today that binder has no region slot, so a region written there is a wrong-kind argument
  and counts in the arity message rather than getting the call-site refusal. **G10**
- **Someone wants a pointer or borrow to a fn type** — unspellable postfix
  (`fn() -> usize.&raw`, `fn() -> usize.&` bind to the return type) and there is no type
  grouping (`(...)` is unit). Inherent to the design; the retired prefix spelling builds
  such a type, and its migration reports without offering the rewrite, since no
  postfix text means the same thing. **G08**
- **`only` as a global keyword becomes a problem** — it cannot be an identifier anywhere,
  though the language reads it in one slot; the contextual alternative is one line, at the
  cost of a clause head that lexes as an identifier. **G21**
- **A region in argument position gets painful** — nothing is unsayable, so this is
  ergonomics: ask why inference could not get there rather than putting the argument back on
  the operation. **Patterns grow type ascription** — a pattern is neither a type mention nor
  an operation, so G11 is silent there today. **G11**
- **The syntax layer gets a severity channel** — move G04's lint there. **G04**
- **Parked gaps**, none ruled: `&&`/`||`; comparison chaining (parses, then type-errors, where
  non-associativity would be clearer); loop labels; compound assignment;
  assignment-as-expression; record rest; match-arm record patterns; a line-continuation
  string escape.
