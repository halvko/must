# Memory and borrows

## Conclusions

- **M01** Typed abstract memory. A pointer is `{ allocation, path }` with `Field`/`Index` path
  elements: element-granular offsets, never bytes. Allocation ids are never reused, so
  provenance exists by construction, and every UB mapping follows: use-after-free is a deref
  of a dead allocation, out-of-bounds an index past the length, a dangling local a frame pop.
  Only address-taken locals reach the allocation table. Copying a value containing a pointer
  copies the bits, so interior pointers survive a whole-value overwrite and do not follow
  copies of the container. Pointers display opaquely, never as a number. This is why byte
  layout could be deferred: v1 never observes it. Integer addresses exist only through
  exposure (M25).
- **M02** Validity is checked at deref, not at offset creation; stricter creation-time rules
  can be added later, the reverse cannot. Stepping saturates, so a one-past-the-end pointer is
  fine to hold.
- **M03** The operations, all element-counted: allocate, free, `add(p, usize)`,
  `offset(p, isize)`, `copy` (memmove semantics), `dangling`, and `p.cast::<U>()`, the same
  address as a `U.&raw`; an access through it is defined where a `U` is at that address (the
  same type, an array's element 0, or a `U` that T25 places there: a field of an
  `ordered` value, an element of a fixed-layout array), and what any other cast points
  at is unspecified (#317). `unsafe` is required for a raw deref, pointer arithmetic, freeing and
  copying; taking a raw borrow, casting, comparing pointers, `dangling` and allocating are safe.
  Each has an ordinary fn type over the raw pointer type (M23), so all of them are first-class.
  Pointer `==` promises only this: two pointers to places in live allocations are equal when
  they are the same place and unequal when they are distinct places of nonzero size; a pointer
  one past the end of an array of nonzero-size elements compares by index against pointers into,
  or one past the end of, that same array. Anything else (one past the end against anything
  outside its array, a pointer stepped further out, different zero-size places, a dead
  allocation, `dangling()`, whose address is unspecified and may equal any pointer's) is
  unspecified, even when the addresses match. `dangling()`'s provenance allows no access, so a
  read or write through it is UB.
- **M08** `.&raw` is not a decayed safe borrow, which forces the aliasing model's
  tag-inheritance shape (M10). A raw reborrow `x.*.&raw` is safe to create, because every
  consuming operation on a raw pointer is gated: safe code may create a dangling raw pointer
  but cannot use one. This is the language's single region-laundering path; the soundness
  review must name it.
- **M04** First-class `&T`/`&mut T` plus a borrow checker; raw pointers remain the unsafe
  substrate. The system is designed as one piece with outlives first, because a borrow checker
  contains a region engine. Hard constraint: the specialization law (X11); lifetimes reject
  programs and never choose behaviours.
- **M05** Param-named lifetimes are rejected; any revival is sugar. One binder list, three
  kinds: regions ride the generic binder slot as a distinguished, erased kind. Const arguments
  reach instance keys; regions never do.
- **M06** No elision at launch. Every region a signature binds is hand-written until a corpus
  can discriminate the candidate rules.
- **M07** What a reference permits. Safe `.*` is ruled in; safety is decided by pointer flavour.
  `x.*` yields a place; reading it copies when the referent is copyable and is rejected
  otherwise. `&mut` is affine: the value cannot be duplicated, but projection through the place
  holding it repeats. Write permission is therefore judged over the whole place and not its
  outermost step: a `.&` may not be written through, and neither may a `.&mut` held behind one,
  since reading that `.&mut` out is itself a reborrow a shared place cannot grant. A `.&raw`
  step ends the walk, because reading a raw pointer out copies it, and its write permission is
  its provenance (M23). Lifetime follows the same walk: a borrow taken or read out through `.*`
  steps lives no longer than any borrow on the way, up to and including the first `.&`, so `m.*`
  out of `m: T.&mut::<@a>.&mut::<@b>` is good for `@b` only. Each mention in a position that
  WANTS a borrow mints a fresh, shorter-lived reborrow with the parent suspended for its region;
  a mention read into a position with no borrow-typed expectation (a bare `let`, a read of an
  affine field) still copies, invisibly to both layers, and closing that is a typing change
  rather than a checker one. Must's `&mut` therefore behaves as Rust's, but reborrows are
  inserted at every use rather than at coercion sites, which removes Rust's `let y = x;`-moves
  wart. Degradation to `&` cannot be subtyping (a callee could stash the shared reference for
  the whole region), so it is also a reborrow.
- **M09** Invariance first. Adding variance later is one query and one argument, and the
  union-find trap is unreachable because region values are sets propagated monotonically over
  a DAG. Three implementation rules, each the only way to throw the work away: relate regions
  with an explicit variance argument from the start rather than equating them; do not collapse
  invariance-equated regions into equivalence classes (keep the outlives edge directed); never
  let a real region reach a type or the unifier. The cost is solver precision: invariance
  emits a 2-cycle at every relation site, so regions merge, loans live longer, and the
  spurious errors that follow are ones users cannot attribute, because the two regions look
  identical in source. The un-retrofittable part is library API shape: a slice's region arity
  and narrowing signature are public from day one, so split read-only from mutable views then.
- **M10** Tree Borrows' structure, strictly: the shape, not Rust's policy. Three commitments: a
  tree of provenance, not a stack; per-node, per-location permission state machines driven by
  access, which buys read-read reordering for the planned optimizer; and a raw borrow inherits
  its parent's node, forced by M08. A pointer reaches only part of its allocation, as in Tree
  Borrows' range rule, and an access outside it is UB. A borrow, and `.&raw` of a place, reach
  only that place, whether it is written from a name or through a pointer (`p.*[0].&raw`, never
  more than `p` reaches). `cast`, `add`, `offset` and `with_addr` keep the reach of the pointer
  they start from, so `a.&raw.cast::<T>()` walks all of `a`; `alloc_array`'s head reaches its
  whole block. Posture: more UB than TB wherever Must is unsure, relaxed additively.
  Specifically, no reservation phase at launch and `&mut` starts `Unique`; Rust cannot do this
  because of two-phase borrows, Must can because a `.&mut` operand's access begins at the call
  (G24), which made them unnecessary, and relaxing later is pure UB removal. The licence this
  buys is kept: a `&mut` counts as written from its mint, so it may be written spuriously (a
  store hoisted out of a loop that may not run, a read-modify-write made unconditional), and a
  foreign read after the mint ends its write permission. Rust loses this to the `Reserved`
  state. Underneath, everything lives by access. The borrow checker is what makes safe
  references appear to live by existence, statically. The aliasing model is the dynamic layer
  and must not know about lifetimes.
- **M11** The aliasing tree is path-granular and reads are path-exact. Every node carries the
  element path it was minted over, and a foreign node reacts only when the two paths overlap
  (one is a prefix of the other), so disjoint fields and elements of one allocation are
  borrowed independently. An access without an exact path passes the root, which over-reports
  rather than under-reports. Reads are exact because stores already resolve their exact place;
  anything coarser would make reading a disjoint field stricter than writing it.
- **M13** Match projects through borrows. Matching a borrow binds payload sub-place borrows;
  matching an owned place copies or moves as before; no new pattern grammar. The scrutinee's
  flavour decides, all the way down. Each payload binder gets a fresh region bounded by the
  scrutinee's borrows as M07 bounds a borrow read out through them (bounded, not shortened, so
  it can take the parent's whole region, which is what makes an `as_ref`-shaped member
  writable). The tag test — or, for a scalar referent (`char`, the integer types), the
  literal-equality test — is a read through the borrow, so an invalidated scrutinee is caught at
  the match; a match that dispatches on nothing performs no tag test, and so no access. The rule
  moves by design: "a referent this match can dispatch on lifts the lens" is defined by which
  patterns exist, so every future pattern-kind grant also changes the lens for borrowed
  scrutinees of that type.
- **M14** Loans die when their root moves on, and the safety contract is the static check
  alone. The interpreter's tree is depth (raw pointers, freed allocations, paths the checker
  over-approximates) and is not what makes a safe borrow safe. The rule: no loan may still be
  live where an access foreign to it touches an overlapping part of the same root local, over
  two access kinds mirroring the interpreter's:

  | access | what it kills |
  |---|---|
  | write — a `&mut` mint, an assignment, a move of a whole local | every overlapping loan |
  | read — a `.&` mint, or a by-name value read | overlapping exclusive loans only |

  A `&mut` mint counts whether written or inserted for a mention of a borrow. A read spares
  shared loans because readers coexist; a move is a write through the root, because it takes
  away the storage every loan points into; an assignment is shallow, so `p = q` ends the loans
  through `p.*` instead of conflicting with them. The shape is NLL over MIR: a region is live
  where a local whose type mentions a region it covers is live, and everywhere if it covers a
  universal; a loan is in scope forward from its mint until an assignment to its place or the
  first point its region is not live, and once out it stays out — a holder's one region covers
  every loan it ever held, so a holder reassigned after its old loan went dead does not revive
  it (straight-line and loop reassignment are accepted; a reassignment on some paths only keeps
  the loan on the others); a conflict is an in-scope loan of the same root over an overlapping
  path. Overlap is the conservative rule over MIR's canonical projections — a prefix overlaps,
  and any two element indices overlap. One hop is dated rather than taken everywhere: a
  signature's region is live at every point with no holder, so a loan's flow into one is placed
  at the obligation's own origin, and the loan is live through the universal from there on — not
  in a sibling arm (the conditional-return case, `get_or_default`, is accepted). Forward scope
  from the mint is what keeps a mint that returns from reaching the access beside it; no branch,
  loop or departure rule exists, because reachability answers all of it. Every refusal plants
  a trap where it blames (`mir::mir_checked`), so a refused access never runs; the wasm
  backend compiles safe borrows with no runtime check on the strength of that (P06).
- **M15** A move is an invalidation event exactly as a write is: the storage no longer holds
  what the borrow was taken of. It is one MIR operand produced from the type alone — a linear
  cannot be duplicated, so a read of one is always the last read — and the static rule reads
  the same fact from the same place: a by-name read of a value that cannot be duplicated is a
  move.
- **M16** Must-consume is the dual of use-after-move: one forward dataflow over MIR, one fact
  per named local (what it may hold: nothing yet, a value, or nothing since a move), so the
  checker that refuses a double disposal is the one that refuses a leak — a linear still
  holding a value at its storage end. No unwinding pays for it: a panic traps, so every exit
  from a scope is an edge lowering already wrote, with a storage end on it. A language with
  unwinding has an implicit exit edge at every call, which is why such languages need
  destructors. Loops and branches need nothing of their own: the back edge carries one
  iteration's end into the next, so consuming an outer linear in a loop is the next
  iteration's use after move, and a branch that consumes on one path only is the leak at the
  scope exit, noted at the move on the other path. What one expression or pattern does with a
  linear (a copy out of a place, a discard, a `..` that skips one) needs no path and stays in
  hir's walk (halvko/must#28).
- **M12** A borrowed operand that is not a place gets a temporary: an anonymous local nobody
  can name, born where the expression is written, living to the end of the innermost enclosing
  block, fresh per loop iteration; a shorter life is spelled with an explicit block. The root
  of the borrowed place is what gets storage. Sound without destructors: a longer life is
  observable only through borrows, so strictly more programs check and no behaviour changes.
  Linears self-exclude: a nameless value can never be consumed, so a must-consume temporary is
  refused under both borrow flavours. A refusal that blames one says "temporary", since there
  is no `let` to point at. Block storage, named or temporary, ends at every exit of its block
  (closing brace, `break`, `continue`), and a borrow still live there is refused at the exit.
  A `match` arm is a storage scope of its own; the scrutinee's temporary belongs to the block
  around the `match`.
- **M20** Address-of pins the place the address was taken of and no more, which is also all a
  pointer reaches (M10): a pointer that walks an array was cast from a pointer to the array.
  Materializing a temporary's root is therefore the simple correct choice; copying a
  field-projected prefix instead is an optimization no program can observe, and belongs to a MIR
  pass.
- **M21** A move leaves its storage uninitialized: the allocation stays, so a pointer into it
  is not dangling, but nothing may be read there until a whole write gives it a value again.
  Statically that is M16's one fact per binding consulted at every mention, not only at a
  by-value read: once a binding is consumed, a borrow of it, a raw borrow, a field read and a
  field write are all the use-after-move, and only a whole assignment is allowed. Dynamically
  the interpreter marks a moved local uninitialized, so a read through a pointer taken before
  the move is detected UB with the move as its note. A bare `.&mut` read into a bare `let`
  still copies (M07) and moves nothing. A declaration without a value (`let mut x;`) is a
  binding born in this moved-out state, so definite assignment is the same fact in the same
  dataflow: a deferred binding is tracked whatever its type (a copyable one only for whether
  it holds a value), a diverging path does not join, and paths that disagree make it "maybe
  unassigned", which every mention but a whole assignment refuses. A linear one assigned
  again on a loop's next iteration is overwritten live. Dynamically the deferred local is unwritten
  until assigned and a read of it traps. Strict first (X12): only `let mut` and a single name
  omit the value — an immutable `let x;` is reserved, a destructuring one refused.
- **M22** A place is pinned while it is evaluated. A deref-rooted place reads its pointer
  before its index operands run, and the access goes through that pointer; so from the read
  to the access, assigning the pointer's place or a prefix of it, or moving its root, is
  refused at that write. This is what lets the loan pass judge the access at the place the
  user wrote. The same pin as Rust's shallow borrow of an index or a match guard. For a
  call's `.&mut` operand the access is the call (G24), so the pin lasts across every later
  operand, and the place itself is frozen there: a static shared loan from where the operand
  is written to the call, with nothing minted at runtime.
- **M24** Indexing is a call. Outside the prelude, `a[i]` is `index(a.&, i).*`, and an element
  written or borrowed `.&mut` is `index_mut(a.&mut, i).*`: `const fn`s written in Must in the
  prelude, which panic when `i >= N`. Every index in a place runs before any element is
  borrowed, so its bounds checks all come after its index expressions (as G24's late mint); for
  a call's `.&mut` operand, `index_mut` runs at the call, as part of the mint (M22). So every
  element a program reaches is bounds-checked where it is reached (issue #184), a const context
  can index, and an index out of range there is a compile error. The call borrows the whole
  array, which is why any two element steps overlap (Rust's `IndexMut` rule), why reading
  `a[0].x` conflicts with a live `a[0].y.&mut`, and why an element that cannot be copied cannot
  be read out. The checks over MIR see through the call to the element the user named.
  `a[i].&raw` is checked by the prelude's `check_index::<N>(i)` and then takes the element's
  address directly, borrowing nothing, so raw pointers to two elements of one array coexist (one
  `T.&raw` takes its permission from provenance, M23, and a whole-array borrow per pointer would
  invalidate the earlier ones). Such a pointer reaches only its element (M10); one that walks
  the array is cast from a pointer to it, `a.&raw.cast::<T>()`. There is no unchecked element
  step; an address past the end is `add`'s or `offset`'s job. Inside the prelude `[i]` is the
  element step itself, which `index` is written with.

- **M25** Exposure (#294). `p.expose() -> usize` is safe and exposes `p`'s allocation. `unsafe
  from_addr::<T>(a)` is valid only into a still-exposed allocation, with no more permission than
  some pointer exposed in that allocation had for the place it accesses. `unsafe q.with_addr(p)`
  is `p`'s address with `q`'s provenance. Addresses keep M03's `==` rule: the same place has the
  same address, and non-overlapping places of nonzero size in live allocations have different
  ones; an array and its element 0 share an address (which `cast` relies on), but whether
  another place and one inside it do is unspecified, as are order and differences, except where
  T25 fixes them (fields of `ordered` values, elements of arrays whose element type has a
  fixed layout). Never-exposed allocations lose no optimization. The interpreter's addresses
  are opaque: it follows only addresses `expose` returned (#317). Of the exposed borrows that
  permit an access, it goes through the one that changes the fewest others; one always exists,
  since all of them cover the place (M10).

### Ruled, not built

- **M10** Protectors on reference-typed parameters are in, which pre-rules a piece of the
  lifetime design: "a reference argument is alive for the whole call" is a dynamic rule with UB
  attached. Publish the licence list: what the optimizer may assume, each with its theorem;
  anything not on it is a hope. Neither is built by this stage's aliasing tree.
- **M10** Per-location state within one node is approximated, not built: a node minted over a
  WIDE path (a whole struct, a whole array) is disabled wholesale by any foreign access into
  any part of it, never partially — the path granularity M11 buys stops at the node boundary.
  Strictly more UB than true per-location tracking, on the stated posture; relaxing to genuine
  sub-node partitioning later is pure UB removal.
- **M17** Self-referential structs are not v1, deferred on the typing rather than the move
  hook: a field pointing into its own struct needs a region naming the struct's own storage,
  which is not a parameter. Direction: moves may run code, the opposite of Rust, which made
  moves a memcpy and invented pinning to cope. It is safer here because the borrow checker
  guarantees no outstanding borrows at the move. The price is that memcpy-move dies: growth,
  swap, sort and replace all route through the hook. Design `unsafe move` first.
- **M18** Interior mutability is a field modifier: `shared mut value: T` in a `type`
  declaration's struct (#186). A `.&` freezes a value except its `shared mut` fields, and a
  write into one through a raw pointer, in `unsafe` code, invalidates no `.&` of a value
  holding it. Such a field is writable in a `static`, a non-`mut` local or a `const` copy too.
  Compile-time evaluation sees every `static` at its initial value and cannot write a
  `static`'s `shared mut` field.
  The rest is unchanged: a `.&` of the field itself (or anything inside it) freezes it, a
  `.&mut` stays exclusive, and safe code still writes through no `.&`. `Shared`, `Cell` and
  `Mutex` are library code (`type Shared = struct::<T> { shared mut value: T }`), so nothing
  is a lang item. It is not volatile: it lifts the freeze, nothing more. A struct must stay
  invariant in a `shared mut` field's type when variance arrives (M09). Safe writes through a
  `.&` were rejected for now: every borrow-minting feature would have to keep the field
  unborrowable.
- **M23** The raw pointer type `T.&raw`, minted by `x.&raw`, can be written through; the
  type carries no write permission. Provenance carries it: a raw pointer inherits the
  aliasing node it was minted through (M08/M10). `x.&raw` of a non-`mut` local, a `static`
  or a `const` is legal, and a write through it is undefined behavior: the interpreter mints
  those allocations read-only and detects it, and a write under a `.&` lands on a frozen
  node. Compiled code gets no such check. A read-only kind, if one is added, is a narrower
  `T.&raw const` that `T.&raw` converts into implicitly. A `shared mut` field (M18) is the
  exception: it is writable wherever it lives.
- The acceptance test the design must pass: use-after-free after arena teardown (an outlives
  violation); double free by value copy (moves plus region close); dangling handle copies
  after growth (use-after-move); cross-allocator buffer stealing (region inequality, with the
  runtime identity assert as a backstop).

## Discarded

- **A byte-addressed or flat linear interpreter memory** — address reuse
  makes use-after-free silently read new data. **M01**
- **Second-class references / mutable value semantics** — overridden, not refuted: its case
  was that first-class references are the single largest complexity cliff available, and that
  bill is being paid deliberately. **Raw pointers only** — every collection API would be
  unsafe-flavoured. **Full linearity** — ergonomically heavy at scale; the useful fragment
  returned as must-consume (M16). **M04**
- **Coarse scoping (locality modes, second-class values)** — a two-point lattice can say
  "escapes nothing" but never "outlives arena A but not B"; it tracks escape rather than
  allocator origin; and a container stores its handle, which is first-class use by definition.
  **M04**
- **Runtime-checked safety** — generational references cost 2–10.84% and lose on currency;
  refcounting is hidden allocation traffic plus a de facto runtime; tracing GC fails the
  embeddability checklist (P02). None of them answers allocator-outlives: a GC'd container
  over an arena still dangles when the arena resets, because GC protects the allocation, not
  the allocator relationship. **M04**
- **Param-named implicit lifetimes** — the legality condition is non-local, so adding a region
  to one type breaks unrelated signatures. **M05**
- **Regions as ordinary const parameters** — violates erasure. **Wholesale region elision at
  launch.** **Implied bounds at launch** — sugar, deferred with the rest. **M05 M06**
- **Body-local region names as binders** — a signature region is universal and a body region
  existential, so a body-local name asserts that two regions coincide; it is an annotation,
  not a binder. **M06**
- **"Bodies infer, signatures declare" as the boundary** — a named region in a body annotation
  genuinely constrains, and a nested literal's parameter annotations are signatures inside a
  body. Replaced by type-position-versus-operation (G11), which cuts nothing. **M06**
- **Stacked Borrows** — it contradicts M08 (direct-raw-borrow-then-use-the-place is what it
  calls UB); it forbids read-read reordering, so the planned optimizer would be illegal on day
  one; its two known patches paper over the reference-to-raw decay Must designed out; and "SB
  first, TB later" is not a relaxation, because the models are incomparable. **M10**
- **Inventing an aliasing model** — buy proven components. **Published TB verbatim** —
  strict-first is the hedge, and it is about policy, not structure. **Dynamic exclusivity
  without provenance** — buys almost no optimizer licences and cannot describe raw pointers.
  **M10**
- **Contravariance** — no measured genuine uses, and the shape people write is not rescued by
  it. **A targeted "all-static regions may be viewed shorter" rule** — deciding whether
  shortening is safe needs per-parameter shared-versus-exclusive information, which is
  variance under another name. **M09**
- **Lifetimes choosing codegen** — selection becomes inference-dependent, MIR stops being
  erased, borrow check stops being a decl-level query, the two form a mutual fixpoint with no
  termination argument, and the aliasing model becomes hostage to the solver. **M09 M10**
- **An escape lint for raw reborrows** — an accurate one needs static raw-pointer provenance,
  which the model deletes, so any cheap approximation false-positives. **M08**
- **Binder markers in patterns (`t.&`) and binders-as-places** — patterns stay
  construction-shaped; a per-binder mode breaks construction/destruction symmetry. **M13**
- **A `let`'s temporaries get the block, other statements' get the statement
  (naming-as-override)** — M12 chose one rule; naming-as-override is a second rule to learn and
  buys nothing without destructors. **M12**
- **A synthesized `let` / hoisting a temporary's initializer to the head of its block** —
  reorders operands (`add(a(), mk().&)` would run `mk()` first) and drags a temporary out of a
  `match` arm onto paths that never run. A mark on the borrowed root instead: the value is
  evaluated where it is written, so operands keep their order and a `match` arm's temporary is
  created only on the path that runs. **M12**
- **Materializing a name whatever it resolves to** — a `const` mention is a value, but lowering
  runs before resolution, and the refusals it would silence (a const parameter, `.&mut` of a
  `static`) are the ones stating a rule. **M12**
- **Refusing `.&raw` of a temporary** — a raw pointer to a block-local dangles
  just as easily, checks clean, and is priced at the deref under `unsafe` (D1); refusing the
  temporary buys no safety the local case does not already forgo. **M12**
- **Two raw pointer kinds, `T.&raw` and `T.&raw mut`** — with no conversion between them the
  shared one was unusable from any code holding a mutable pointer, and the flavour had no
  dynamic meaning (M08/M10). Keeping it would make every pointer API come in pairs, as
  Rust's do, since must has no mutability generics. What it caught statically, writes into a
  `static`, a `const` copy, a non-`mut` local or through a `.&`, is UB inside `unsafe` and is
  detected by the interpreter instead. **M23**
- **A maybe-moved dataflow in the loan pass, for M21 alone** — a second owner of
  use-after-move beside M16's, and the two would report one mistake twice at joins and
  loops; M16 is a pass of its own over MIR, beside the loan pass (halvko/must#28). **A separate "consumed on some paths and not others" error at the join** — MIR has
  no node for the merge, and the leak at the exit with the other path's move as its note
  says where it goes wrong. **Allowing `.&raw` of a
  consumed binding** — the pointer would address storage nothing may read, and refusing it
  keeps the static rule one sentence. **A flow-sensitive alias for place temps** — judging
  the access against the pointer it goes through needs the pointer's own loans at the copy, a
  second alias rule; the pin keeps one. **M21 M22**

## Re-evaluate when

- **M19** The checker is NLL-shaped over MIR: local liveness, region liveness through the
  recorded outlives graph, loans in scope forward from the mint until the region goes dead,
  with the flow into a universal dated at its origin. What is deliberately still coarse:
  every array index overlaps every other; a foreign read is refused outright; containment
  is location-insensitive for every other hop, so a loan stored into a body-region slot in
  one arm counts as live in the sibling arm when the slot is used afterwards (full origin
  tracking, Polonius-style, would date every hop); a temp with more than one definition is
  its own root and conflicts with nothing; an access reports the earliest-minted loan it
  kills, once per access expression. Settled when precision is worth buying (below). **M14**
- **A temporary can be mentioned twice** — today no name resolves to one, so it is mentioned
  exactly once (at the borrow that created it) and at most one loan is ever rooted in it; a
  second mention (a named temporary, a `let`-less reuse) revives every aliasing question the
  once-mentioned argument answers for free. **M12**
- **Precision is worth buying** — recorded over-refusals: every array index overlaps every
  other; and the static rule is stricter than the interpreter on foreign reads, deliberately
  (the ordinary NLL rule; the tree's freeze is operational semantics for unsafe code).
  **M14 M19**
- **An immutable deferred `let x;` is wanted** — reserved (X12); granting it means the walk
  also proves "assigned at most once", which a second fact per binding would carry. **M21**
- **A borrowed `str` representation lands** — copying one out of a borrow stops being a copy,
  and the model needs a byte-range path element it deliberately lacks (T17). **M11**
- **A borrowed scrutinee whose referent is unknown where the match is checked** — the lift is
  decided there, so the pattern is refused against the borrow and the message names the
  referent it later resolved to; re-decide the lift once the referent resolves. **M13**
- **The no-reservation fork** — relaxing is pure UB removal; it was ruled ahead of the
  experiment that would justify it. **M10**
- **Covariance is wanted** — the three rules in M09 keep it a one-query change. It revives the
  unused-region-parameter question: a slice's region appears in no field, so variance cannot
  be derived structurally, and a phantom-field marker is written variance. "Variance derived,
  never written" and "no marker" are the same wish, and a slice contradicts both; the question
  is how to spell an annotation that must exist. **M09**
- **Elision rules come back for measurement** — needs an instrument that says which candidate
  rule would have supplied each written region. Without it the corpus reports that all of it
  hurts, which selects no rule. **M06**
- **The move-versus-reborrow rule needs an explicit ruling** — proposed: always reborrow when
  the target region permits it, move only when it requires the source's full region.
  Reject-only under the erasure law. **M07**
- **`unsafe move` is designed** — weigh it against two alternatives: indices (costs nothing,
  moves stay memcpy, fails only where the pointer must be real) and pinning (a discipline
  everywhere). Who the customer is decides it. **M17**
- **Destructors land** — they owe the match-scrutinee-temporary lint (a scrutinee with a
  destructor keeps its loans live through every arm: the deadlocking `match lock()`), drop
  order, glue, partial moves, and the ASAP decision. Both directions of a temporary's life
  become observable then, and a destruct-bearing temporary needs a decision — statement scope,
  an ASAP variant, or the linear line (a nameless value is never consumed, so today a
  must-consume temporary simply refuses). **M12**
- **Data races** are out of scope for both aliasing models. Whether well-typed safe programs
  can violate the model is tested, not proven (as in Rust); it lands at the soundness review.
  **M10**
