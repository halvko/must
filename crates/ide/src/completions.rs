//! Completions: a speculative-parse core over the real file's memoized
//! queries.
//!
//! The request splices a marker identifier into a *copy* of the real text at
//! the cursor, parses the copy with the pure [`syntax::parse`] (never a
//! salsa input — this runs on a read-only [`crate::Analysis`] snapshot), and
//! classifies the marker's position from its ancestor chain in that
//! speculative tree. Candidates then come from the REAL file's memoized
//! queries ([`hir::file_scope`], [`hir::type_scope`], [`hir::expr_scopes`],
//! [`hir::infer::infer`]): only the *position* is speculative, every fact
//! about the program is real.
//!
//! Back-mapping from the speculative tree to the real one leans on one
//! property: a pure insertion changes no *text* before the cursor, so any
//! real-tree node whose range ends at-or-before the cursor is byte-for-byte
//! identical to its speculative counterpart. Local-variable scope lookup only
//! needs this for an *offset* (via [`real_anchor`]); member and pattern
//! positions need it for whole *expressions* — a `.` receiver, a `match`
//! scrutinee — so [`expr_for_range`] generalizes it to a range: it climbs from
//! the range's start token until it finds the real-tree node the body source
//! map actually registered (skipping wrapper nodes like `NameRef`/`ExprStmt`
//! that share the same range but were never themselves passed to
//! `alloc_expr`).
//!
//! ## Ranking
//!
//! One lexicographic sort key, three components: `"{type}_{provenance}_
//! {label}"`.
//!
//! The leading TYPE tier (one digit) is what the position's *expected
//! type* says about a candidate — read from
//! [`hir::InferenceResult::expectation_of_expr`] via [`expected_type_at`],
//! never reconstructed syntactically (no expectation ⇒ every candidate
//! ties at the worst tier and the provenance order below decides alone):
//! `0` — the candidate's type equals the expectation (a `fn`-typed
//! candidate matches a `fn`-typed expectation as a value: *passing*, not
//! calling); `1` — the position takes it ([`hir::Fit::Taken`]: it widens,
//! `!`→anything or safe `fn`→the corresponding `unsafe fn`, or it is a
//! `&mut` where a `&` is expected), or it is a `fn` whose *return* type
//! fits (calling it would satisfy the position); `2` — no match, or
//! nothing known (keywords always; any candidate without an expectation).
//!
//! [`Provenance`] tiers are two digits wide and spaced by tens (`00`, `10`,
//! `20`, …), not consecutive integers: `Gold` — a context's single best
//! answer, when it can prove one (an *uncovered* `match` variant, a local
//! whose name matches a missing record-literal field) — sits in the gap
//! below every general-purpose tier, so it always sorts first without
//! renumbering `Local`/`Item`/`Builtin`/`Keyword`. Gold candidates keep
//! their provenance *and* get the type tier applied like everyone else
//! (an uncovered variant in a match-arm pattern slot sits at
//! [`PATTERN_VARIANT_TIER`] like every variant there, so gold stays ahead
//! within its context) — except the
//! arm-list template ([`match_template_items`]), which has no type to
//! compare against an expectation and is pinned at tier `0` instead.
//!
//! The gap is what the scrutinee slot spends: it *subdivides* `00`–`09`
//! by definition-scope distance instead of adding a fourth sort component,
//! so the three-part key and every already-pinned `sort_text` are
//! unchanged. See [`SCRUTINEE_LOCAL_TIER_MAX`].
//!
//! ## Snippets
//!
//! A handful of candidates carry an [`InsertText::Snippet`] instead of
//! plain text:
//!
//! - a parameterful `fn` item, builtin or local in expression position:
//!   `name($1)`, or the bare name when the position expects the `fn`
//!   itself as a value;
//! - `requires $0` on a `trait X = …` RHS and `with $0` after a braced
//!   `type`/`trait` value, which, like `if`/`match`, write no braces: a
//!   clause list may come first, and the user types the `{` so the editor
//!   pairs it ([`open_keyword_item`]);
//! - a payload-carrying variant pattern in a match arm: `::Circle($1)` /
//!   `Pair($1, $2)`, one tab stop per payload, because inference counts
//!   sub-patterns against payloads;
//! - a missing record-literal field: `x = $1`;
//! - the block-taking keywords: `loop {$0}`, and `if $0` / `match $0`,
//!   which write no braces;
//! - the `extern` item marker: `extern(struct { lib = "$1" }) static $0`, since every
//!   `extern` item names its provider;
//! - the `match` arm-list template;
//! - one template per form an item keyword opens ([`ITEM_SHAPES`]);
//! - a whole `with` group after a braced item ([`with_shape_item`]), and an
//!   `impl X { … }` block per admitted head in a group ([`impl_block_items`]).
//!
//! Every snippet carries its own plain fallback for a client without
//! `snippetSupport` — `must-lsp::to_proto` picks between the two per client
//! capability; `ide` itself has no notion of "the client", only the two
//! spellings.
//!
//! ## The `match` slots
//!
//! Two positions no earlier round classified, both keyed off the scrutinee:
//!
//! - **The arm-list slot**, scrutinee written and no arm yet — two shapes:
//!   `match s ˽` (no `{` typed) and an editor's auto-closed `match s {˽}`
//!   (see [`ArmListShape`]). Offers one gold snippet that writes the *rest*
//!   of the statement: every variant as an arm, payload bindings and arm
//!   bodies as tab stops, house formatting ([`match_template_items`]).
//!   Unlike every other context this one is detected on the REAL tree, not
//!   the speculative one, and [`match_awaiting_arms`] says why. It is
//!   strictly *additive*: the ordinary expression candidates the position
//!   already produced stay exactly where they were, the template just
//!   outranks them.
//! - **The scrutinee slot** — `match ˽`, nothing written yet. The ordinary
//!   expression candidate set, RE-RANKED so enum-typed values lead it,
//!   nearest definition scope first — a `let` in this scope before one in
//!   an enclosing scope before a parameter before a file item, then a `fn`
//!   whose call yields an enum ([`Context::MatchScrutinee`]). Nothing is
//!   suppressed; the normal set follows underneath.
//!
//! Three further layers are DESIGNED BUT NOT BUILT, and the reasoning lives
//! in `docs/design/platform-codegen-and-tooling.md` rather than here:
//! the other one-step "easily produced" enums (a field access or method
//! call that *yields* an enum), importable enums (moot — no module system
//! exists), and streaming lower-priority layers in behind a first response.
//!
//! ## Detail, and why there is no `completionItem/resolve`
//!
//! Every candidate carries its `detail` eagerly, computed in one pass here:
//! the fully rendered type for a value/`fn`/local (`fn_call_insert`'s
//! candidates and `local_detail`), the declaration shape for a `type` item
//! (`type_item_detail` — a `struct { … }`/`enum { … }` body, the type-item
//! provenance its `Struct`/`Enum` kind already names), a variant's payload
//! signature for a variant candidate (`hir::render_variant`), and the
//! field's own type for a field completion (field access, record-literal
//! fields, and record-pattern fields alike). All of it is already
//! memoized on the real snapshot (`infer`, `type_underlying`,
//! `enum_variants`), so it is a cheap read, not lazy work.
//!
//! Lazy `completionItem/resolve` exists to defer *expensive* per-item work
//! (fetching doc comments, computing import edits) off the initial list.
//! Must has neither: no doc comments in the grammar, and no imports. The
//! only thing a resolve pass could fill in is exactly this type detail —
//! already cheap and already eager — so wiring resolve would add a round
//! trip and a server-side item cache to recompute what the first response
//! already carried. `must-lsp` therefore advertises `resolve_provider:
//! Some(false)` and never registers a resolve handler; revisit only if a
//! genuinely lazy field (docs, import edits) ever lands.

use base_db::{RootDatabase, SourceFile, parse};
use syntax::ast::{self, AstNode as _};
use syntax::{SyntaxKind, SyntaxNode, SyntaxNodePtr, TextRange, TextSize};

use crate::FilePosition;

/// The identifier spliced into the speculative copy at the cursor. Deletion-
/// resistant (no editor-typed prefix collides with it) and self-describing
/// in debug dumps.
const MARKER: &str = "mustCompletionMarker";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    pub kind: CompletionItemKind,
    pub detail: Option<String>,
    /// `"{type_tier}_{provenance:02}_{label}"`: expectation-matching
    /// candidates first (see the module doc's TYPE tier), then gold answers
    /// before locals before items before builtins before keywords,
    /// alphabetically within each tier.
    pub sort_text: String,
    /// Usually `label` (the editor filters client-side). Two exceptions: a
    /// bare match-arm slot's variant items label/insert the sigil form
    /// `::Variant` but filter on the bare variant name — what the user
    /// actually types; and a member reached through a written borrow
    /// filters on `.name`, its edit starting at the dot.
    pub filter_text: String,
    /// Replaces the typed prefix (if any) with [`InsertText`]: a plain
    /// label most of the time, a tab-stop snippet for the handful of rules
    /// in the module doc's "Snippets" section.
    pub text_edit: CompletionTextEdit,
    /// The insertion is a whole expression (a value, call, field or
    /// variant), not the head of a longer one: [`space_before_block`] ends
    /// it in a space when it heads a `match` or `if`.
    pub(crate) whole_expr: bool,
    /// Edits elsewhere in the file that come with the candidate: a fresh
    /// region's declaration in its binder ([`borrow_region_items`]), or the
    /// `use` items a missing member's stub needs.
    pub additional_edits: Vec<crate::TextEdit>,
}

/// A completion's replacement range plus what to insert there. Same shape
/// as [`crate::TextEdit`] (quick fixes' plain-string edit) but the insert
/// side is an [`InsertText`] — plain or snippet — since one completion
/// candidate must carry both spellings for `to_proto` to pick between per
/// client capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionTextEdit {
    pub range: TextRange,
    pub insert: InsertText,
}

/// What a completion inserts. `ide` has no `lsp_types` dependency, so
/// this is not `InsertTextFormat` — just the two shapes a client capability
/// check needs to pick between: literal text, or a tab-stop snippet in LSP
/// snippet syntax (`$1`, …) alongside its own plain fallback for a client
/// that lacks snippet support (`to_proto::completion_item` does the
/// picking, gated on `snippet_support` read at `initialize`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsertText {
    Plain(String),
    Snippet { snippet: String, plain: String },
}

impl InsertText {
    /// The same insert with `prefix` written before it, in both spellings.
    fn prefixed(self, prefix: &str) -> Self {
        match self {
            InsertText::Plain(text) => InsertText::Plain(format!("{prefix}{text}")),
            InsertText::Snippet { snippet, plain } => InsertText::Snippet {
                snippet: format!("{prefix}{snippet}"),
                plain: format!("{prefix}{plain}"),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionItemKind {
    Function,
    Variable,
    Field,
    EnumMember,
    Struct,
    Enum,
    /// A `trait` declaration (LSP's `INTERFACE`).
    Trait,
    Constant,
    Keyword,
    /// A multi-token template rather than a name — the `match` arm list.
    /// Its own kind because the label deliberately does not equal the
    /// insertion, and an editor that renders kind icons should say so
    /// rather than dressing it up as a keyword.
    Snippet,
    /// A region in a borrow type's turbofish (`::<@a>`).
    Region,
}

/// Where a candidate comes from — the sort tier, low to high. See the
/// module doc for why the values are spaced tens apart.
#[derive(Debug, Clone, Copy)]
enum Provenance {
    /// The single best answer a context can *prove*: an uncovered
    /// match-arm variant, or a local whose name matches a missing
    /// record-literal field (the shorthand case, in the flesh).
    Gold = 0,
    Local = 10,
    Item = 20,
    /// An enum's variant offered by its full path (`Shape::Circle`)
    /// wherever a value goes.
    Variant = 25,
    Builtin = 30,
    Keyword = 40,
}

/// The worst TYPE tier: no expectation at the position, no type known for
/// the candidate, or a plain mismatch — all rank the same, leaving the
/// provenance order to decide.
const TYPE_TIER_NONE: u8 = 2;

/// Below [`TYPE_TIER_NONE`]: a candidate offered although accepting it
/// gives an error (P16).
pub(crate) const TYPE_TIER_REFUSED: u8 = 3;

/// Every variant candidate in a match-arm pattern slot: one tier for all
/// of them (a pattern is not a value with a type to compare), behind the
/// arm-list template's pinned `0`.
const PATTERN_VARIANT_TIER: u8 = 1;

/// The scrutinee slot spends the gold band (`00`–`09`, the gap below
/// [`Provenance::Local`]) on **definition-scope distance**: an enum-typed
/// local declared `d` scopes away from the `match` sorts at tier `d`, so
/// this scope's `let`s lead, then enclosing scopes', then the enclosing
/// `fn`'s parameters — the chain [`hir::ExprScopes::visible_bindings_with_depth`]
/// already measures, no tier list of our own.
///
/// The band is ten slots wide and the chain is not, so distances saturate
/// here: past eight nested binding scopes candidates tie and the sort key's
/// alphabetical component decides. That is a display detail — the tie is
/// deterministic, and eight scopes deep the "nearest" signal has stopped
/// meaning much anyway.
const SCRUTINEE_LOCAL_TIER_MAX: u8 = 7;

/// An enum-typed *file item* in the scrutinee slot: below every local
/// however distant.
const SCRUTINEE_ITEM_TIER: u8 = 8;

/// The scrutinee slot's last gold layer: a `fn`, local or item, whose call
/// yields an enum (`make() -> Shape`).
const SCRUTINEE_PRODUCER_TIER: u8 = 9;

/// The leading component of the sort key — see the module doc's TYPE tier
/// for the 0/1/2 scheme. Both types arrive fully resolved (expectations by
/// `InferCtx::finish`, candidate types by their own queries), so
/// [`hir::value_fit`] decides: whether a region fits is the checker's, and
/// a refused row says so (P16).
fn type_tier(candidate: Option<&hir::Ty>, expected: Option<&hir::Ty>) -> u8 {
    let (Some(candidate), Some(expected)) = (candidate, expected) else {
        return TYPE_TIER_NONE;
    };
    match hir::value_fit(candidate, expected) {
        // A `fn` candidate that doesn't fit as a value may still satisfy
        // the position when *called*.
        None if matches!(candidate, hir::Ty::Fn(f) if hir::value_fit(&f.ret, expected).is_some()) => {
            1
        }
        fit => fit_tier(fit),
    }
}

/// The type tier of a value that fits the expectation as `fit`.
fn fit_tier(fit: Option<hir::Fit>) -> u8 {
    match fit {
        Some(hir::Fit::Same) => 0,
        Some(hir::Fit::Taken) => 1,
        None => TYPE_TIER_NONE,
    }
}

fn completion_item(
    label: impl Into<String>,
    kind: CompletionItemKind,
    provenance: Provenance,
    type_tier: u8,
    detail: Option<String>,
    edit_range: TextRange,
) -> CompletionItem {
    completion_item_at_tier(label, kind, provenance as u8, type_tier, detail, edit_range)
}

/// [`completion_item`] with the provenance component given as its raw
/// number rather than a named tier — for the scrutinee slot, which spends
/// the gold band on scope distance (see [`SCRUTINEE_LOCAL_TIER_MAX`]) and
/// so has no single [`Provenance`] to name.
fn completion_item_at_tier(
    label: impl Into<String>,
    kind: CompletionItemKind,
    tier: u8,
    type_tier: u8,
    detail: Option<String>,
    edit_range: TextRange,
) -> CompletionItem {
    let label = label.into();
    CompletionItem {
        sort_text: sort_text(type_tier, tier, &label),
        filter_text: label.clone(),
        text_edit: CompletionTextEdit {
            range: edit_range,
            insert: InsertText::Plain(label.clone()),
        },
        label,
        kind,
        detail,
        whole_expr: false,
        additional_edits: Vec::new(),
    }
}

/// The sort key: `key` (a label, usually) ranked by its type tier, then its provenance tier.
fn sort_text(type_tier: u8, tier: u8, key: &str) -> String {
    format!("{type_tier}_{tier:02}_{key}")
}

/// A fn-shaped dot completion — an inherent member, a bound requirement, or
/// a builtin member: ranked by [`type_tier`] against `tier_candidate` (the
/// candidate's own type; a builtin has none to offer, so callers pass
/// `None` and it sorts by the builtin band alone) and inserted as a call
/// via [`fn_call_insert`], with `sig`'s receiver excluded from the written
/// arity. All three call sites render identically; only the label,
/// provenance and the tier candidate differ.
///
/// `escape` is a G13 escape's (qualifier, receiver argument): the row is
/// labeled `Qualifier::label` and always writes the call
/// `Qualifier::label(receiver, $1)`, so it ranks by the call's return type.
fn fn_shaped_item(
    label: impl Into<String>,
    provenance: Provenance,
    sig: &hir::Ty,
    tier_candidate: Option<&hir::Ty>,
    expected: Option<&hir::Ty>,
    edit_range: TextRange,
    escape: Option<(&str, &str)>,
) -> CompletionItem {
    let written_params = match sig {
        hir::Ty::Fn(f) => f.params.len().saturating_sub(1),
        _ => 0,
    };
    let tier = match (escape, tier_candidate) {
        // The row is a call, never the fn value, so it never takes tier 0
        // (an exact match on the fn type).
        (Some(_), Some(hir::Ty::Fn(f))) => type_tier(Some(&f.ret), expected).max(1),
        _ => type_tier(tier_candidate, expected),
    };
    let mut item = completion_item(
        label,
        CompletionItemKind::Function,
        provenance,
        tier,
        Some(sig.display()),
        edit_range,
    );
    match escape {
        Some((qualifier, receiver)) => {
            item.label = format!("{qualifier}::{}", item.label);
            item.text_edit.insert = call_insert(&item.label, written_params, Some(receiver));
        }
        None => item.text_edit.insert = fn_call_insert(&item.label, written_params, tier),
    }
    item.whole_expr = true;
    item
}

/// The fn-call snippet for a `fn`-typed candidate (a file item, a local,
/// a builtin, or an inherent member): `name($1)` when it takes parameters,
/// `name()` when it's zero-arity — except when `tier` is 0, meaning the
/// candidate's own type (not its return type) matched the expectation: the
/// position wants the `fn` itself as a *value* (passed, not called), so the
/// bare name inserts with no call syntax at all. The zero-arity and
/// snippet-incapable-client cases share one plain spelling (`name()`),
/// computed once here. `written_params` is the arity the user actually
/// types, which for a member excludes the receiver.
fn fn_call_insert(name: &str, written_params: usize, tier: u8) -> InsertText {
    if tier == 0 {
        return InsertText::Plain(name.to_owned());
    }
    call_insert(name, written_params, None)
}

/// `name($1)` / `name()`, or with `first` written as the first argument
/// before the tab stop: `name(first, $1)` / `name(first)`.
fn call_insert(name: &str, written_params: usize, first: Option<&str>) -> InsertText {
    let first = first.unwrap_or_default();
    let plain = format!("{name}({first})");
    if written_params == 0 {
        return InsertText::Plain(plain);
    }
    let sep = if first.is_empty() { "" } else { ", " };
    InsertText::Snippet {
        snippet: format!("{name}({first}{sep}$1)"),
        plain,
    }
}

/// Inserts a `fn`-typed value candidate as a call ([`fn_call_insert`]);
/// any other type keeps its plain label.
fn insert_fn_as_call(item: &mut CompletionItem, ty: &hir::Ty, tier: u8) {
    if let hir::Ty::Fn(f) = ty {
        item.text_edit.insert = fn_call_insert(&item.label, f.params.len(), tier);
    }
}

/// A local's own completion detail: its inferred type, with a
/// `mut ` prefix when it's declared mutable — mirrors `hover`'s
/// `mut_prefix` convention. Falls back to the bare `mut` marker (or
/// nothing) when the type isn't known, matching what this looked like
/// before the type was added to the mix.
fn local_detail(ty: Option<&hir::Ty>, mutable: bool) -> Option<String> {
    let mut_prefix = if mutable { "mut " } else { "" };
    match ty {
        Some(ty) => Some(format!("{mut_prefix}{}", ty.display())),
        None => mutable.then(|| "mut".to_owned()),
    }
}

/// A `type` item's own completion detail: the underlying shape
/// in short form — mirrors `hover::type_item_hover`'s rendering minus the
/// `type NAME = ` prefix (the label already carries the name). A broken
/// declaration (neither a struct nor an enum shape) falls back to the bare
/// `type` keyword.
fn type_item_detail(db: &RootDatabase, item: hir::ItemId<'_>) -> Option<String> {
    if let Some(underlying) = hir::type_underlying(db, item) {
        return Some(underlying.display());
    }
    if let Some(variants) = hir::enum_variants(db, item).as_ref() {
        return Some(format!(
            "enum {{ {} }}",
            variants
                .iter()
                .map(|(name, payload)| hir::render_variant(name, payload))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Some("type".to_owned())
}

/// The marker's classified position.
enum Context {
    /// The nearest classifiable ancestor is a broken item directly under
    /// `SOURCE_FILE` — a bare identifier at the top level.
    ItemKeyword,
    /// After an `extern` or `export` marker (`extern ⟨caret⟩`): only `static` may follow.
    /// `starts_shape` when the head is right so far: the marker, after at most one `unsafe`,
    /// with its list.
    AfterMarker {
        marker: SyntaxKind,
        starts_shape: bool,
    },
    /// `unsafe ⟨caret⟩`: only `extern` or `export` may follow.
    AfterVouch,
    /// File scope right after a `type`/`trait` item whose braced value is
    /// not yet closed by `;`: a new item may start, or the item goes on with a
    /// trailing clause (`with { … }`, and `only move` on a `type`).
    AfterBracedItem {
        /// Where an `impl` of a `with` group here would sit; `None` where nothing may go in
        /// one (a generic trait's reserved chain), so no `with` is offered.
        with_home: Option<syntax::ImplHome>,
        /// No ceiling written yet (only a `type`, the one home of `only`, has one).
        ceiling_open: bool,
        /// The cursor is on the line of the item's closing `}`, where the
        /// clause is the likelier thing to be typing.
        same_line: bool,
    },
    /// A `trait X = ⟨caret⟩` right-hand side: `requires { … }` is the one
    /// supported form (an alias composition parses but is reserved).
    TraitRhs,
    /// A fresh element slot in a `with { … }` group that may hold an impl: `impl`, and an
    /// `impl` block per head the group's home admits. A group with no home (a generic trait's,
    /// one with binders or clauses, one on a `static`) is reserved and gets no context.
    WithElement(syntax::ImplHome),
    /// The first segment of a `PathType`.
    TypePosition,
    /// A bound on a generic type parameter (`T: ⟨caret⟩`, `T: A + ⟨caret⟩`),
    /// with the bounds already written on the same parameter. `None` in
    /// reserved territory (a `type` declaration's binder, a supertrait or
    /// `with` clause), where no bound is valid.
    Bound(Option<Vec<String>>),
    /// The head of an `impl` element in a `with` group, with its home;
    /// `None` in reserved territory, where no head is valid.
    ImplHead(Option<syntax::ImplHome>),
    /// The first segment of a single-segment `PathExpr`.
    Expression {
        /// Sits directly under a `BlockExpr` (or an `ExprStmt` that does):
        /// a fresh statement/would-be tail, not nested in another
        /// expression.
        statement_start: bool,
        /// A `LOOP_EXPR` ancestor exists before any enclosing `FN_LITERAL`/
        /// `CONST_BLOCK_EXPR` boundary — mirrors the const/loop-boundary
        /// reasoning `infer.rs` uses for `BreakOutsideLoop`.
        in_loop: bool,
    },
    /// `receiver.NAME`, the marker is the field name. The receiver's range
    /// ends before the cursor, so it is byte-identical in the real tree and
    /// [`expr_for_range`] back-maps it to an `ExprId`. `dot` is the `.`
    /// token's start, replaced by a written borrow ([`borrowed_member_item`]).
    FieldAccess {
        receiver_range: TextRange,
        dot: TextSize,
    },
    /// The second segment of a `::` path in expression (`PathExpr`)
    /// position. `base_name` is the *first* segment's text, read straight
    /// off the speculative tree — it sits before the cursor, untouched by
    /// the splice, so no back-mapping is needed to resolve it by name.
    VariantSegment { base_name: String },
    /// A match arm's own pattern slot: either a bare name (`BindPat`,
    /// `bare: true`) or a `VariantPat` already past a `::` (elided sigil or
    /// `Enum`-qualified, `bare: false`). Carries the scrutinee's
    /// speculative-tree range for the same back-mapping reason as
    /// `FieldAccess`.
    MatchArmPattern {
        scrutinee_range: TextRange,
        bare: bool,
    },
    /// A shorthand field name (`x` meaning `x = x`) inside a record
    /// literal. Carries the literal's own start offset — its opening
    /// token sits before the cursor, so (unlike its not-yet-closed end)
    /// that start back-maps directly to the real tree.
    RecordLiteralField { record_start: TextSize },
    /// A field-name slot inside a record-destructuring pattern
    /// (`struct { <cursor> }` in a `let`/parameter binding, or nested one
    /// level down inside a `Name(…)` newtype pattern). Completes the record
    /// type's field names; the `..` rest, `mut`, and `= pattern` spellings
    /// are all still valid around the completed shorthand binding. Carries
    /// the record pattern's own start offset — its `struct` keyword sits
    /// before the cursor, so that start back-maps directly to the real tree
    /// (the same trick `RecordLiteralField` uses). The slot after `=`
    /// (`x = <cursor>`) is a pattern of its own and never classifies here.
    RecordPatternField { record_pat_start: TextSize },
    /// The whole RHS of a `type X = …` declaration: offers exactly
    /// the `struct`/`enum` keywords, not the general expression-position
    /// candidates the marker would otherwise classify as.
    TypeItemRhs,
    /// A `match`'s scrutinee slot (`match ˽`, or a prefix of one).
    /// The candidates are the ordinary expression-position set; the only
    /// difference is the RANKING, which leads with enum-typed values
    /// nearest-definition-scope-first (see [`SCRUTINEE_LOCAL_TIER_MAX`]).
    ///
    /// Carries the `match` keyword's own start offset rather than the
    /// cursor: it sits before the cursor, so it back-maps straight to the
    /// real tree (the [`Context::RecordLiteralField`] trick), and the real
    /// `MATCH_EXPR` node it lands on is a registered expression whose
    /// `ExprScopes` scope is exactly the one a scrutinee written there
    /// would see. Reaching for that scope from the *cursor* instead would
    /// mean climbing out of a hole with no registered expression in it.
    MatchScrutinee { match_start: TextSize },
    /// A member name being typed in a trait impl's body (`impl usize {
    /// o˽ }`), nothing after it yet. Carries the impl's start (its `impl`
    /// keyword), which sits before the cursor and so back-maps to the real
    /// tree.
    ImplMember { impl_start: TextSize },
}

pub(crate) fn completions(
    db: &RootDatabase,
    FilePosition { file, offset }: FilePosition,
) -> Vec<CompletionItem> {
    let real_text = file.text(db);
    let real_root = parse(db, file).syntax_node();
    // A completion request inside a comment or a literal offers nothing —
    // the token at the cursor in the *real* tree (unaffected by whatever
    // we're about to splice in) already answers this.
    //
    // CHAR earns its place here for a reason strings don't have: a
    // half-typed `'` is a CHAR token (the lexer's line-bounded scan, see
    // `lexer::scan_char`), so without this line typing one apostrophe would
    // pop the completion list open on the very next keystroke.
    if real_root.token_at_offset(offset).any(|t| {
        matches!(
            t.kind(),
            SyntaxKind::COMMENT | SyntaxKind::STRING | SyntaxKind::CHAR
        )
    }) {
        return Vec::new();
    }

    // A borrow's head and region slots read their own text: the marker
    // splice would land inside the head or turbofish being written.
    if let Some(mut items) =
        borrow_head_items(db, file, &real_root, real_text, offset).or_else(|| {
            borrow_region_slot(&real_root, real_text, offset).map(|slot| borrow_region_items(&slot))
        })
    {
        items.sort_by(|a, b| a.sort_text.cmp(&b.sort_text));
        return items;
    }
    // `&` is a trigger character for the borrow heads; anywhere else it is
    // the binary operator, after which a list would only get in the way.
    if real_text[..usize::from(offset)].ends_with('&') {
        return Vec::new();
    }

    let edit_range = prefix_range(real_text, offset);

    let mut spliced = real_text.clone();
    spliced.insert_str(usize::from(offset), MARKER);
    let speculative_root = syntax::parse(&spliced).syntax_node();
    let marker_end = offset + TextSize::of(MARKER);
    // The token wholly covering the marker — whether it's a bare insertion
    // or glued onto a typed prefix and/or a following identifier suffix
    // (mid-identifier completion), it's always exactly one IDENT token
    // spanning at least the marker's own range.
    let Some(marker_token) = speculative_root
        .token_at_offset(offset)
        .find(|t| t.kind() == SyntaxKind::IDENT && t.text_range().end() >= marker_end)
    else {
        return Vec::new();
    };
    let Some(parent) = marker_token.parent() else {
        return Vec::new();
    };

    // The position's expected type, when the real tree can prove one.
    // Independent of the classified context: every value-producing context
    // below ranks its candidates against it (type positions and keywords
    // ignore it).
    let expected_ty = expected_type_at(db, file, &real_root, offset, edit_range);
    let expected_ty = expected_ty.as_ref();

    let context = classify(&parent);
    // The marker's `NameRef` sits directly under the expression it
    // completes (a `PathExpr` or `FieldExpr`), whatever the context.
    let opens_block = parent
        .parent()
        .is_some_and(|completed| is_brace_less_head(&completed));
    let mut items = match context {
        Some(Context::ItemKeyword) => {
            let mut items = item_keyword_items(edit_range);
            items.extend(item_shape_items(
                real_text,
                ITEM_KEYWORDS,
                false,
                edit_range,
            ));
            items
        }
        Some(Context::AfterMarker {
            marker,
            starts_shape,
        }) => {
            let mut items = keyword_items(&[SyntaxKind::STATIC_KW], edit_range);
            if starts_shape {
                items.extend(item_shape_items(real_text, &[marker], true, edit_range));
            }
            items
        }
        Some(Context::AfterVouch) => {
            let mut items = vec![extern_item(edit_range), export_item(edit_range)];
            let markers = [SyntaxKind::EXTERN_KW, SyntaxKind::EXPORT_KW];
            items.extend(item_shape_items(real_text, &markers, false, edit_range));
            items
        }
        Some(Context::AfterBracedItem {
            with_home,
            ceiling_open,
            same_line,
        }) => {
            let mut items = item_keyword_items(edit_range);
            items.extend(item_shape_items(
                real_text,
                ITEM_KEYWORDS,
                false,
                edit_range,
            ));
            items.extend(trailing_clause_items(
                with_home,
                ceiling_open,
                same_line,
                real_text,
                edit_range,
            ));
            items
        }
        Some(Context::TraitRhs) => vec![open_keyword_item(
            "requires",
            Provenance::Keyword as u8,
            edit_range,
        )],
        Some(Context::WithElement(home)) => {
            let mut items = keyword_items(&[SyntaxKind::IMPL_KW], edit_range);
            items.extend(impl_block_items(db, file, home, real_text, edit_range));
            items
        }
        Some(Context::TypePosition) => {
            let rest = real_text[usize::from(offset)..]
                .trim_start_matches(|c: char| c.is_alphanumeric() || c == '_');
            let mut items =
                type_scope_items(db, file, |_| true, !rest.starts_with("::"), edit_range);
            items.extend(builtin_type_items(|_| true, edit_range));
            items.extend(keyword_items(TYPE_KEYWORDS, edit_range));
            items
        }
        Some(Context::ImplHead(home)) => home
            .map(|home| impl_head_items(db, file, home, edit_range))
            .unwrap_or_default(),
        Some(Context::Bound(written)) => written
            .map(|written| bound_items(db, file, &written, edit_range))
            .unwrap_or_default(),
        Some(Context::Expression {
            statement_start,
            in_loop,
        }) => expression_position_items(
            db,
            file,
            &real_root,
            offset,
            edit_range,
            statement_start,
            in_loop,
            expected_ty,
            false,
        ),
        Some(Context::FieldAccess {
            receiver_range,
            dot,
        }) => field_items(
            db,
            file,
            &real_root,
            receiver_range,
            dot,
            edit_range,
            expected_ty,
        ),
        Some(Context::VariantSegment { base_name }) => {
            variant_segment_items(db, file, &base_name, edit_range, expected_ty)
        }
        Some(Context::MatchArmPattern {
            scrutinee_range,
            bare,
        }) => match_arm_items(
            db,
            file,
            &real_root,
            offset,
            scrutinee_range,
            bare,
            edit_range,
        ),
        Some(Context::RecordLiteralField { record_start }) => record_literal_items(
            db,
            file,
            &real_root,
            offset,
            record_start,
            edit_range,
            expected_ty,
        ),
        Some(Context::RecordPatternField { record_pat_start }) => {
            record_pattern_items(db, file, &real_root, offset, record_pat_start, edit_range)
        }
        Some(Context::TypeItemRhs) => type_item_rhs_items(edit_range),
        Some(Context::MatchScrutinee { match_start }) => expression_position_items(
            db,
            file,
            &real_root,
            match_start,
            edit_range,
            false,
            in_loop(&parent),
            expected_ty,
            true,
        ),
        Some(Context::ImplMember { impl_start }) => {
            impl_member_items(db, file, impl_start, edit_range)
        }
        None => Vec::new(),
    };
    if opens_block {
        space_before_block(&mut items);
    }
    // The arm-list template is strictly ADDITIVE: the position also
    // classifies as something (an ordinary fresh statement, usually — the
    // splice detaches the marker from the arm-less `match`), and those
    // candidates keep both their place and their ranking. The template just
    // outranks them, being the one answer the grammar actually admits here.
    if let Some(awaiting) = match_awaiting_arms(&real_root, real_text, edit_range) {
        items.extend(match_template_items(
            db, file, &real_root, real_text, &awaiting, edit_range,
        ));
    }
    items.sort_by(|a, b| a.sort_text.cmp(&b.sort_text));
    items
}

/// Whether `expr` is the whole head of a `match` or `if` with no `{` after
/// it: a scrutinee (`match x˽`, `match Shape::C˽`, `match p.˽`) or a
/// condition (`if ready˽`).
fn is_brace_less_head(expr: &SyntaxNode) -> bool {
    let Some(parent) = expr.parent() else {
        return false;
    };
    if let Some(match_expr) = ast::MatchExpr::cast(parent.clone()) {
        return match_expr.l_brace_token().is_none();
    }
    ast::IfExpr::cast(parent).is_some_and(|if_expr| {
        if_expr.condition().is_some_and(|c| c.syntax() == expr) && if_expr.then_branch().is_none()
    })
}

/// Appends a space to every [`CompletionItem::whole_expr`] candidate, so
/// the next key is the block's `{`. The user types that brace rather than a
/// snippet writing it: an editor auto-pairs (and steps over) only the
/// braces typed into it, never the ones a completion inserts.
fn space_before_block(items: &mut [CompletionItem]) {
    for item in items.iter_mut().filter(|item| item.whole_expr) {
        match &mut item.text_edit.insert {
            InsertText::Plain(plain) => plain.push(' '),
            InsertText::Snippet { snippet, plain } => {
                snippet.push(' ');
                plain.push(' ');
            }
        }
    }
}

/// The two shapes the template slot can be found in — see
/// [`match_awaiting_arms`]. The only thing this changes about the template
/// itself is whether it writes its own braces ([`match_template`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArmListShape {
    /// `match s ˽` — no `{` typed yet. Reached only by an explicit invoke,
    /// so the template writes the whole `{ ... }` itself.
    NoBraces,
    /// `match s {˽}` — an editor that auto-closes `{` (Zed does, instantly)
    /// has already supplied both braces, and nothing sits between them yet
    /// (checked by [`match_awaiting_arms`], which also tries to rule out a
    /// `}` that parse-error recovery borrowed from an enclosing block — an
    /// indentation heuristic, not an exact test; see that function's doc
    /// for the cases it still misreads). The template must never emit a
    /// closing brace of its own here: the one already in the tree belongs
    /// to the client's auto-close, and the server has no way to tell the
    /// client to delete a second one.
    EmptyBraces,
}

/// A `match` whose scrutinee is written but whose arm list is not (or is
/// empty), with the cursor sitting where an arm belongs — the template
/// slot.
struct MatchAwaitingArms {
    /// The scrutinee's range. It ends before the cursor, so (per the module
    /// doc) it back-maps to an `ExprId` through [`expr_for_range`].
    scrutinee_range: TextRange,
    /// The `match` keyword's own start — the arm list's indentation is
    /// measured from the line this sits on, not from the cursor's line (a
    /// scrutinee may span lines).
    match_start: TextSize,
    shape: ArmListShape,
}

/// Detect the template slot — **on the REAL tree**, which is the one
/// departure from this module's usual "classify on the speculative tree"
/// rule, and deliberate: the question is not where the marker sits but
/// whether an arm list already exists, and the splice destroys the evidence.
/// `match s ˽{ ::Circle(r) => 1 }` becomes `match s MARKER { … }`, where the
/// expression parser stops at `MARKER`, closes the `MATCH_EXPR` without its
/// braces, and leaves the real arm list re-parsed as an unrelated block —
/// so the speculative tree reports "no arms yet" for a match that is fully
/// written. The real tree is not spliced and answers correctly. The same
/// splice hazard applies to `match s {˽}`: `MARKER` between the real braces
/// parses as a bare binding pattern (`match_pattern`'s `IDENT` arm), giving
/// the speculative tree one arm where the real tree has none.
///
/// Requiring `edit_range.start()` to be past the scrutinee's end is what
/// separates "the scrutinee is finished" from "the scrutinee is still being
/// typed": at `match s|` the typed prefix IS the scrutinee's own text, and
/// the user wants scrutinee candidates, not an arm list wrapped around a
/// half-written name.
///
/// The ancestor walk starts at `edit_range.start()`, not `offset`: a typed
/// prefix (`match s n|`) is real text the *real* tree already parsed, and
/// starting from the cursor would land on the prefix's own token — which
/// the splice-detaches-the-scrutinee failure mode already left outside the
/// `MATCH_EXPR` once the parser gave up after the scrutinee. Starting
/// before the prefix keeps the walk on ground the `MATCH_EXPR` still owns.
///
/// Walking back over whitespace/comments from `edit_range.start()` to the
/// last real token, then up that token's ancestors for a `MatchExpr`, finds
/// the same enclosing match regardless of which shape it is: with no `{`
/// yet, that token is part of the scrutinee; with `{}` already there and
/// nothing between them, it's the `{` itself (or, crossing a comment,
/// possibly the closing `}` — the [`ArmListShape::EmptyBraces`] branch
/// below bounds-checks against exactly that).
///
/// One more thing the `EmptyBraces` branch checks that isn't about the
/// walk: an unclosed `match s {` is a parse error, and the parser's error
/// recovery (`grammar.rs`'s `expect_after_prev(R_BRACE)`) hands `r_brace`
/// to the *enclosing* block's own `}` rather than reporting none. That
/// brace is real grammar, not the client's auto-close, so offering it as
/// the arm list's closer would steal it — accepting the template would
/// leave the `match` unclosed and the enclosing block's `}` gone. The two
/// are told apart by indentation: a genuine auto-closed pair keeps the `}`
/// at or past the `match` keyword's own line indent (whether tight or
/// spread across blank lines), while a stolen enclosing-block `}` usually
/// sits at that block's shallower indent. This is a heuristic, not a proof:
/// a body written flush with its own opener (or squeezed onto one line, as
/// in `{ match s {$0 };`) puts the stolen `}` at the SAME indent as
/// `match`, and the guard still misreads it as a genuine pair. Telling
/// those apart for real would mean checking whether the enclosing block
/// still owns an `r_brace_token` of its own — not done here.
fn match_awaiting_arms(
    real_root: &SyntaxNode,
    real_text: &str,
    edit_range: TextRange,
) -> Option<MatchAwaitingArms> {
    let mut token = real_root
        .token_at_offset(edit_range.start())
        .left_biased()?;
    while matches!(token.kind(), SyntaxKind::WHITESPACE | SyntaxKind::COMMENT) {
        token = token.prev_token()?;
    }
    let match_expr = token.parent_ancestors().find_map(ast::MatchExpr::cast)?;
    let match_start = match_expr.syntax().text_range().start();
    let scrutinee_range = match_expr.scrutinee()?.syntax().text_range();

    let Some(l_brace) = match_expr.l_brace_token() else {
        return (scrutinee_range.end() <= edit_range.start()).then_some(MatchAwaitingArms {
            scrutinee_range,
            match_start,
            shape: ArmListShape::NoBraces,
        });
    };

    // Braces exist: the only template slot left is an EMPTY arm list with
    // the cursor actually inside it. An arm already written (however
    // partial) is real grammar, not a slot to fill — `match_arm` always
    // completes its marker node even out of a parse error, so a single
    // stray identifier being typed already counts as one arm and excludes
    // this.
    if match_expr.arms().next().is_some() {
        return None;
    }
    let r_brace = match_expr.r_brace_token()?;
    let r_brace_indent = syntax::line_indent(real_text, r_brace.text_range().start()).len();
    let match_indent = syntax::line_indent(real_text, match_start).len();
    (l_brace.text_range().end() <= edit_range.start()
        && edit_range.end() <= r_brace.text_range().start()
        && r_brace_indent >= match_indent)
        .then_some(MatchAwaitingArms {
            scrutinee_range,
            match_start,
            shape: ArmListShape::EmptyBraces,
        })
}

/// Classify the marker's parent node (in the speculative tree) into one of
/// the contexts above. `None` for anything else (a brand-new `let`/param
/// binding name, the enum segment of a qualified variant pattern before its
/// `::`, …) — there's nothing sound to complete there.
fn classify(parent: &SyntaxNode) -> Option<Context> {
    if parent.kind() == SyntaxKind::ERROR {
        let grandparent = parent.parent()?;
        if grandparent.kind() == SyntaxKind::SOURCE_FILE {
            return Some(after_braced_item(parent).unwrap_or(Context::ItemKeyword));
        }
        // `with { ⟨caret⟩ }`: the element loop bumps a stray word as `ERROR`.
        if let Some(group) = ast::WithGroup::cast(grandparent.clone()) {
            return syntax::with_group_home(&group).map(Context::WithElement);
        }
        // `unsafe ⟨caret⟩` offers the markers; `extern ⟨caret⟩` offers `static`.
        let item = ast::StaticItem::cast(grandparent).filter(|item| item.kind().is_none())?;
        let head = item.head()?;
        let (marker, has_list) = match (head.extern_token(), head.export_token()) {
            (Some(marker), _) => (marker, head.extern_provider().is_some()),
            (None, Some(marker)) => (marker, head.export_name().is_some()),
            (None, None) => return head.unsafe_token().map(|_| Context::AfterVouch),
        };
        let marker = marker.kind();
        let markers: Vec<_> = head.markers().map(|it| it.kind()).collect();
        let in_order = markers == [marker] || markers == [SyntaxKind::UNSAFE_KW, marker];
        return Some(Context::AfterMarker {
            marker,
            starts_shape: has_list && in_order,
        });
    }

    // A bare pattern name: `BIND_PAT` wrapping a declaration `Name` (never
    // a `NameRef` — that's why this is checked before the `NameRef` cast
    // below). Only a match arm's own pattern is a completion context here:
    // a `let`/parameter binding name, or one written after `mut`, is a
    // brand-new name, nothing to complete — this falls through to `None`
    // for that case since `parent` then fails the `NameRef` cast too.
    if let Some(name) = ast::Name::cast(parent.clone())
        && let Some(bind_pat) = name.syntax().parent().and_then(ast::BindPat::cast)
        && !bind_pat.is_mut()
        && let Some(arm) = bind_pat.syntax().parent().and_then(ast::MatchArm::cast)
    {
        let match_expr = ast::MatchExpr::cast(arm.syntax().parent()?)?;
        let scrutinee = match_expr.scrutinee()?;
        return Some(Context::MatchArmPattern {
            scrutinee_range: scrutinee.syntax().text_range(),
            bare: true,
        });
    }

    // A field-name slot inside a record-destructuring pattern: the marker's
    // declaration `Name` is a `RECORD_PAT_FIELD`'s *field* name (its own
    // `Name`; never a name inside its `= pattern`, which is a pattern of its
    // own with nothing to complete). Checked
    // here (before the `NameRef` cast) for the same reason as the match-arm
    // bind above: a pattern field name is a `Name`, not a `NameRef`.
    if let Some(name) = ast::Name::cast(parent.clone())
        && let Some(field) = name.syntax().parent().and_then(ast::RecordPatField::cast)
        && field
            .field_name()
            .is_some_and(|n| n.syntax() == name.syntax())
    {
        let record_pat = ast::RecordPat::cast(field.syntax().parent()?)?;
        return Some(Context::RecordPatternField {
            record_pat_start: record_pat.syntax().text_range().start(),
        });
    }

    // A member name alone in an impl body: the member has no `=` or `:`
    // yet, so the whole member is still to be written.
    if let Some(name) = ast::Name::cast(parent.clone())
        && let Some(member) = name.syntax().parent().and_then(ast::Member::cast)
        && let Some(element) = member.syntax().parent().and_then(ast::ImplElement::cast)
        && member
            .syntax()
            .children_with_tokens()
            .filter(|child| !child.kind().is_trivia())
            .count()
            == 1
    {
        return Some(Context::ImplMember {
            impl_start: element.syntax().text_range().start(),
        });
    }

    let name_ref = ast::NameRef::cast(parent.clone())?;
    let grandparent = name_ref.syntax().parent()?;

    if let Some(path_type) = ast::PathType::cast(grandparent.clone()) {
        // Only the first segment: the second segment of `Shape::Circle`
        // names a variant, which is a value and never a type.
        if path_type.name_ref().as_ref() != Some(&name_ref) {
            return None;
        }
        // The first type of a `trait` RHS: the parser read the word as the
        // start of an alias composition, but `requires` is what goes here.
        let alias = path_type.syntax().parent();
        if let Some(alias) = alias.filter(|a| a.kind() == SyntaxKind::TRAIT_ALIAS)
            && alias.first_child().as_ref() == Some(path_type.syntax())
        {
            return Some(Context::TraitRhs);
        }
        if let Some(element) = path_type.syntax().parent().and_then(ast::ImplElement::cast) {
            return Some(Context::ImplHead(syntax::impl_element_home(&element)));
        }
        if let Some(bound) = bound_context(&path_type) {
            return Some(bound);
        }
        return Some(Context::TypePosition);
    }

    if let Some(field_expr) = ast::FieldExpr::cast(grandparent.clone()) {
        if field_expr.name_ref().as_ref() != Some(&name_ref) {
            return None;
        }
        let receiver = field_expr.receiver()?;
        let dot = field_expr
            .syntax()
            .children_with_tokens()
            .find(|t| t.kind() == SyntaxKind::DOT)?;
        return Some(Context::FieldAccess {
            receiver_range: receiver.syntax().text_range(),
            dot: dot.text_range().start(),
        });
    }

    if let Some(record_field) = ast::RecordExprField::cast(grandparent.clone()) {
        if record_field.name_ref().as_ref() != Some(&name_ref) || !record_field.is_shorthand() {
            return None;
        }
        let record_expr = ast::RecordExpr::cast(record_field.syntax().parent()?)?;
        return Some(Context::RecordLiteralField {
            record_start: record_expr.syntax().text_range().start(),
        });
    }

    if let Some(variant_pat) = ast::VariantPat::cast(grandparent.clone()) {
        if variant_pat.variant_name_ref().as_ref() != Some(&name_ref) {
            return None;
        }
        let arm = ast::MatchArm::cast(variant_pat.syntax().parent()?)?;
        let match_expr = ast::MatchExpr::cast(arm.syntax().parent()?)?;
        let scrutinee = match_expr.scrutinee()?;
        return Some(Context::MatchArmPattern {
            scrutinee_range: scrutinee.syntax().text_range(),
            bare: false,
        });
    }

    let path_expr = ast::PathExpr::cast(grandparent)?;
    if path_expr.variant_name_ref().as_ref() == Some(&name_ref) {
        return Some(Context::VariantSegment {
            base_name: path_expr.name_ref()?.text(),
        });
    }
    // Same first-segment-only restriction as `PathType` above.
    if path_expr.name_ref().as_ref() != Some(&name_ref) {
        return None;
    }
    if path_expr
        .syntax()
        .parent()
        .is_some_and(|p| p.kind() == SyntaxKind::TYPE_ITEM)
    {
        return Some(Context::TypeItemRhs);
    }
    // The scrutinee slot. A `MATCH_EXPR`'s only direct child expression
    // IS its scrutinee (arm bodies live under `MATCH_ARM`), so the parent
    // kind alone settles it. Checked before the general expression case
    // below: same candidates, different ranking.
    if let Some(match_expr) = path_expr.syntax().parent()
        && match_expr.kind() == SyntaxKind::MATCH_EXPR
    {
        return Some(Context::MatchScrutinee {
            match_start: match_expr.text_range().start(),
        });
    }
    let statement_start = path_expr.syntax().parent().is_some_and(|p| {
        p.kind() == SyntaxKind::BLOCK_EXPR
            || (p.kind() == SyntaxKind::EXPR_STMT
                && p.parent()
                    .is_some_and(|pp| pp.kind() == SyntaxKind::BLOCK_EXPR))
    });
    Some(Context::Expression {
        statement_start,
        in_loop: in_loop(path_expr.syntax()),
    })
}

/// The bound slot `path_type` fills, when it is one: a generic type
/// parameter's bound, or the right of a supertrait or `with` clause's `:`
/// (both reserved).
fn bound_context(path_type: &ast::PathType) -> Option<Context> {
    let slot = path_type.syntax().parent()?;
    match slot.kind() {
        SyntaxKind::REQUIRES_CLAUSE | SyntaxKind::WITH_CLAUSE => {
            return Some(Context::Bound(None));
        }
        SyntaxKind::TYPE_PARAM => {}
        _ => return None,
    }
    let param = ast::TypeParam::cast(slot)?;
    if syntax::type_param_bound_home(&param) != syntax::BoundHome::Live {
        return Some(Context::Bound(None));
    }
    let written = param
        .bounds()
        .filter(|bound| bound.syntax() != path_type.syntax())
        .filter_map(|bound| match bound {
            ast::Type::PathType(path) => path.name_ref().map(|name| name.text()),
            _ => None,
        })
        .collect();
    Some(Context::Bound(Some(written)))
}

/// The trailing-clause slot after the `type` or `trait` item before
/// `error`, or `None` when that item takes no more clauses.
fn after_braced_item(error: &SyntaxNode) -> Option<Context> {
    let item = error.prev_sibling()?;
    let type_item = match item.kind() {
        SyntaxKind::TYPE_ITEM => true,
        SyntaxKind::TRAIT_ITEM => false,
        _ => return None,
    };
    // Still open: its value or last `with` group ended in `}`, or it ends
    // in a ceiling (`} only move`), and no `;` closed it.
    let ceiling = |n: &SyntaxNode| n.kind() == SyntaxKind::ONLY_CLAUSE;
    if item.last_token()?.kind() != SyntaxKind::R_BRACE
        && !item.last_child().is_some_and(|n| ceiling(&n))
    {
        return None;
    }
    let ceiling_open = type_item && !item.children().any(|n| ceiling(&n));
    let same_line =
        std::iter::successors(error.prev_sibling_or_token(), |t| t.prev_sibling_or_token())
            .map_while(|t| t.into_token())
            .all(|t| !t.text().contains('\n'));
    Some(Context::AfterBracedItem {
        with_home: ast::Item::cast(item.clone()).and_then(|item| syntax::item_impl_home(&item)),
        ceiling_open,
        same_line,
    })
}

/// The trait impl's missing requirements, each inserting its stub's head
/// (`name = fn(a: T) -> R `, or `name = ` when the requirement does not
/// spell its full signature) and the `use` items its names need. The insert
/// stops before the body's `{`, which the user types so the editor pairs
/// it.
fn impl_member_items(
    db: &RootDatabase,
    file: SourceFile,
    impl_start: TextSize,
    edit_range: TextRange,
) -> Vec<CompletionItem> {
    hir::missing_member_stubs(db, file, impl_start)
        .into_iter()
        .map(|stub| {
            let mut item = completion_item(
                &stub.name,
                CompletionItemKind::Function,
                Provenance::Gold,
                TYPE_TIER_NONE,
                Some(stub.requirement.clone()),
                edit_range,
            );
            item.text_edit.insert = InsertText::Plain(format!("{} ", stub.head));
            item.additional_edits.extend(stub.imports);
            item
        })
        .collect()
}

/// Whether `node` sits inside a `loop` body without crossing a fn-literal
/// or `const` block boundary first — the same reach `break`/`continue`
/// actually have (see `hir::infer`'s `loop_sinks` save/restore around both
/// boundaries). Takes any node, speculative or real — it only reads
/// ancestor *kinds*, which don't depend on which tree it came from.
fn in_loop(node: &SyntaxNode) -> bool {
    for ancestor in node.ancestors() {
        match ancestor.kind() {
            SyntaxKind::LOOP_EXPR => return true,
            SyntaxKind::FN_LITERAL | SyntaxKind::CONST_BLOCK_EXPR => return false,
            _ => {}
        }
    }
    false
}

/// The longest run of identifier characters ending exactly at `offset` — the
/// already-typed prefix the completion's text edit should replace.
fn prefix_range(text: &str, offset: TextSize) -> TextRange {
    let before = &text[..usize::from(offset)];
    let mut start = usize::from(offset);
    for (i, c) in before.char_indices().rev() {
        if c.is_alphanumeric() || c == '_' {
            start = i;
        } else {
            break;
        }
    }
    TextRange::new(TextSize::new(start as u32), offset)
}

/// The heads an `impl` at `home` may name, reserved forms left out. On a
/// type: `Self` first (its own members), then the file's non-generic traits
/// unless the type is generic. On a trait: the types that can implement one (the
/// builtin scalars and non-generic `type` items).
fn impl_head_items(
    db: &RootDatabase,
    file: SourceFile,
    home: syntax::ImplHome,
    edit_range: TextRange,
) -> Vec<CompletionItem> {
    let syntax::ImplHome::Type { generic } = home else {
        let mut items = type_scope_items(
            db,
            file,
            |loc| hir::type_item_can_implement(db, loc),
            false,
            edit_range,
        );
        items.extend(builtin_type_items(hir::builtin_can_implement, edit_range));
        return items;
    };
    let mut items = vec![completion_item(
        "Self",
        CompletionItemKind::Keyword,
        Provenance::Gold,
        TYPE_TIER_NONE,
        None,
        edit_range,
    )];
    if !generic {
        items.extend(trait_scope_items(
            db,
            file,
            |_, loc| hir::trait_can_be_implemented(db, loc),
            edit_range,
        ));
    }
    items
}

/// The file's traits, those `keep` accepts by name and declaration.
fn trait_scope_items(
    db: &RootDatabase,
    file: SourceFile,
    keep: impl Fn(&str, &hir::ItemLoc) -> bool,
    edit_range: TextRange,
) -> Vec<CompletionItem> {
    hir::file_scope(db, file)
        .iter()
        .filter(|(name, resolution)| {
            matches!(resolution, hir::Resolution::TraitItem(loc) if keep(name, loc))
        })
        .map(|(name, _)| {
            completion_item(
                name,
                CompletionItemKind::Trait,
                Provenance::Item,
                TYPE_TIER_NONE,
                None,
                edit_range,
            )
        })
        .collect()
}

/// What a live bound may name, minus the bounds already `written` on the
/// parameter: the file's non-generic traits (a generic trait is reserved),
/// then the capabilities a bound can ask for (`forget`) and the fn bound
/// (`Fn`).
fn bound_items(
    db: &RootDatabase,
    file: SourceFile,
    written: &[String],
    edit_range: TextRange,
) -> Vec<CompletionItem> {
    let fresh = |name: &str| !written.iter().any(|w| w == name);
    let mut items = trait_scope_items(
        db,
        file,
        |name, loc| fresh(name) && hir::trait_can_be_bound(db, loc),
        edit_range,
    );
    items.extend(
        syntax::CAPABILITIES
            .iter()
            .filter(|capability| capability.live && capability.bound && fresh(capability.name))
            .map(|capability| {
                completion_item(
                    capability.name,
                    CompletionItemKind::Keyword,
                    Provenance::Keyword,
                    TYPE_TIER_NONE,
                    None,
                    edit_range,
                )
            })
            .chain(fresh(syntax::FN_BOUND_NAME).then(|| {
                completion_item(
                    syntax::FN_BOUND_NAME,
                    CompletionItemKind::Keyword,
                    Provenance::Keyword,
                    TYPE_TIER_NONE,
                    None,
                    edit_range,
                )
            })),
    );
    items
}

/// The keywords that can open a file-scope item.
///
/// These lists are hand-curated ON PURPOSE, and that is the difference
/// between completion and highlighting: the highlighter asks
/// [`syntax::SyntaxKind::is_keyword`] and so can never drift, because every
/// keyword is a keyword everywhere. Completion is context-sensitive —
/// offering `break` at file scope or `trait` inside an expression would be
/// noise — so each position gets the subset the grammar actually accepts
/// there, which no single predicate can derive.
///
/// This one list *is* mechanically checkable against the grammar, and
/// `tests::item_keywords_match_the_grammar` checks it in both directions,
/// except for `unsafe`. The type- and expression-position lists below have
/// no equivalent single grammar rule to check against and stay a judgement
/// call.
///
/// `unsafe` opens an item but is left out, here and at expression position:
/// completion never writes a vouch. The `extern` and `export` shapes leave it
/// out, and their error asks the user to add it.
const ITEM_KEYWORDS: &[SyntaxKind] = &[
    SyntaxKind::STATIC_KW,
    SyntaxKind::CONST_KW,
    SyntaxKind::TYPE_KW,
    SyntaxKind::TRAIT_KW,
    SyntaxKind::EXTERN_KW,
    SyntaxKind::EXPORT_KW,
    SyntaxKind::USE_KW,
];

/// The keywords that spell a TYPE where a type is expected: an `fn` type,
/// its `unsafe fn` head, and a structural record. `unsafe` is offered here
/// because an `unsafe fn` type vouches for nothing. `enum` is deliberately
/// absent — an enum literal declares a type, so it is spellable only on a
/// `type` item's right-hand side ([`type_item_rhs_items`]), never in an
/// annotation.
const TYPE_KEYWORDS: &[SyntaxKind] = &[
    SyntaxKind::FN_KW,
    SyntaxKind::STRUCT_KW,
    SyntaxKind::UNSAFE_KW,
];

fn keyword_items(words: &[SyntaxKind], edit_range: TextRange) -> Vec<CompletionItem> {
    words.iter().map(|&w| keyword_item(w, edit_range)).collect()
}

fn keyword_item(word: SyntaxKind, edit_range: TextRange) -> CompletionItem {
    completion_item(
        word.keyword_text()
            .expect("keyword_item takes a keyword kind"),
        CompletionItemKind::Keyword,
        Provenance::Keyword,
        TYPE_TIER_NONE,
        None,
        edit_range,
    )
}

/// The item keywords, `extern` and `export` writing their string lists.
fn item_keyword_items(edit_range: TextRange) -> Vec<CompletionItem> {
    ITEM_KEYWORDS
        .iter()
        .map(|&kind| match kind {
            SyntaxKind::EXTERN_KW => extern_item(edit_range),
            SyntaxKind::EXPORT_KW => export_item(edit_range),
            _ => keyword_item(kind, edit_range),
        })
        .collect()
}

/// `extern(struct { lib = "$1" }) static $0`: an `extern` item names its provider (E4), so
/// the marker comes with the parentheses to write it in. Never the `unsafe`
/// vouch, which the user writes.
fn extern_item(edit_range: TextRange) -> CompletionItem {
    keyword_snippet_item(
        "extern",
        "extern(struct { lib = \"$1\" }) static $0".to_owned(),
        "extern".to_owned(),
        edit_range,
    )
}

/// `export("$1") static $0`: an `export` item names what the host calls it.
fn export_item(edit_range: TextRange) -> CompletionItem {
    keyword_snippet_item(
        "export",
        "export(\"$1\") static $0".to_owned(),
        "export".to_owned(),
        edit_range,
    )
}

/// A keyword item inserting `snippet`, or `plain` for a snippet-incapable
/// client.
fn keyword_snippet_item(
    word: &str,
    snippet: String,
    plain: String,
    edit_range: TextRange,
) -> CompletionItem {
    let mut item = completion_item(
        word,
        CompletionItemKind::Keyword,
        Provenance::Keyword,
        TYPE_TIER_NONE,
        None,
        edit_range,
    );
    item.text_edit.insert = InsertText::Snippet { snippet, plain };
    item
}

/// Each form an item can take, `(filter, label, detail, snippet)`, most likely first. `filter` is
/// its leading keywords, then words one may type instead (`fn` for a function); the shape sorts
/// after the first. A `snippet` is written from column 0 ([`lay_out`]). Its `$0` sits above a
/// body's `};`, or past the `;` of an inline `{ … }`, so no `}` is left to type.
const ITEM_SHAPES: &[(&str, &str, &str, &str)] = &[
    (
        "static fn",
        "static name = fn(…) -> … { … };",
        "a function",
        r"static ${1:name} = fn(${2:param}: ${3:Type}) -> ${4:()} {
    $0
};",
    ),
    (
        "static",
        "static name = value;",
        "a value",
        "static ${1:name} = ${2:value};$0",
    ),
    (
        "static",
        "static name: Type = value;",
        "an annotated value",
        "static ${1:name}: ${2:Type} = ${3:value};$0",
    ),
    (
        "static fn",
        "static name = fn { … };",
        "a function without parameters",
        r"static ${1:name} = fn {
    $0
};",
    ),
    (
        "const",
        "const NAME: Type = value;",
        "an annotated constant",
        "const ${1:NAME}: ${2:Type} = ${3:value};$0",
    ),
    (
        "const",
        "const NAME = value;",
        "a constant",
        "const ${1:NAME} = ${2:value};$0",
    ),
    (
        "type struct",
        "type Name = struct { … };",
        "a record type",
        "type ${1:Name} = struct { ${2:field}: ${3:Type} };$0",
    ),
    (
        "type enum",
        "type Name = enum { … };",
        "an enum type",
        "type ${1:Name} = enum { ${2:Variant} };$0",
    ),
    (
        "type struct with",
        "type Name = struct { … } with { … };",
        "a record type with members",
        r"type ${1:Name} = struct { ${2:field}: ${3:Type} } with {
    impl Self {
        ${4:member} = fn(${5:s}: Self) -> ${6:()} {
            $0
        };
    }
};",
    ),
    (
        "type struct",
        "type Name = struct::<T> { … };",
        "a generic record type",
        "type ${1:Name} = struct::<${2:T}> { ${3:field}: ${4:T} };$0",
    ),
    (
        "trait",
        "trait Name = requires { … };",
        "a trait",
        r"trait ${1:Name} = requires {
    ${2:member}: fn(${3:Self}) -> ${4:()};
};$0",
    ),
    (
        "extern static",
        r#"extern(struct { lib = "…" }) static name: fn(…) -> …;"#,
        "an extern function",
        r#"extern(struct { lib = "${1:lib}" }) static ${2:name}: fn(${3:Type}) -> ${4:()};$0"#,
    ),
    (
        "export static",
        r#"export("…") static name = fn { … };"#,
        "an exported function",
        r#"export("${1:name}") static ${2:name} = fn {
    $0
};"#,
    ),
    (
        "use",
        "use file::name;",
        "an import",
        "use ${1:file}::${2:name};$0",
    ),
    (
        "use",
        "use file::{a, b};",
        "several imports",
        "use ${1:file}::{${2:a}, ${3:b}};$0",
    ),
];

/// The [`ITEM_SHAPES`] opened by one of `openers`, indented for the line at `edit_range`. With
/// `from_static`, each is cut to its part from `static` on, the marker being written already.
fn item_shape_items(
    real_text: &str,
    openers: &[SyntaxKind],
    from_static: bool,
    edit_range: TextRange,
) -> Vec<CompletionItem> {
    let indent = syntax::line_indent(real_text, edit_range.start());
    let part = |text: &'static str| {
        if !from_static {
            return text;
        }
        let at = text.find("static").expect("a marker shape is a `static`");
        &text[at..]
    };
    let opener = |filter: &'static str| filter.split_once(' ').map_or(filter, |(word, _)| word);
    ITEM_SHAPES
        .iter()
        .enumerate()
        .filter(|(_, (filter, ..))| {
            SyntaxKind::from_keyword(opener(filter)).is_some_and(|kind| openers.contains(&kind))
        })
        .map(|(rank, (filter, label, detail, snippet))| {
            let filter = part(filter);
            let keyword = opener(filter);
            let snippet = lay_out(part(snippet), &indent);
            let mut item = completion_item(
                part(label),
                CompletionItemKind::Snippet,
                Provenance::Keyword,
                TYPE_TIER_NONE,
                Some((*detail).to_owned()),
                edit_range,
            );
            item.sort_text = sort_text(
                TYPE_TIER_NONE,
                Provenance::Keyword as u8,
                &format!("{keyword}~{rank:02}"),
            );
            item.filter_text = filter.to_owned();
            item.text_edit.insert = InsertText::Snippet {
                plain: snippet_plain(&snippet),
                snippet,
            };
            item
        })
        .collect()
}

/// `snippet`, written from column 0 with one [`syntax::INDENT_UNIT`] per level, with each of its
/// lines after the first moved to `indent`.
fn lay_out(snippet: &str, indent: &str) -> String {
    snippet.replace('\n', &format!("\n{indent}"))
}

/// `snippet` with its tab stops taken out: a placeholder `${1:name}` leaves
/// its text, a bare `$1` leaves nothing. For a snippet-incapable client.
fn snippet_plain(snippet: &str) -> String {
    let mut out = String::new();
    let mut rest = snippet;
    while let Some(dollar) = rest.find('$') {
        out.push_str(&rest[..dollar]);
        rest = &rest[dollar + 1..];
        if let Some(body) = rest.strip_prefix('{') {
            let close = body.find('}').expect("a placeholder closes");
            let placeholder = &body[..close];
            out.push_str(placeholder.split_once(':').map_or("", |(_, text)| text));
            rest = &body[close + 1..];
        } else {
            rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        }
    }
    out.push_str(rest);
    out
}

/// `word $0`, or the bare word for a snippet-incapable client. For a
/// keyword followed by a space and then a condition, a scrutinee or the
/// `{` itself; no braces are written, the user types the `{`.
fn open_keyword_item(word: &str, tier: u8, edit_range: TextRange) -> CompletionItem {
    let mut item = completion_item_at_tier(
        word,
        CompletionItemKind::Keyword,
        tier,
        TYPE_TIER_NONE,
        None,
        edit_range,
    );
    item.text_edit.insert = InsertText::Snippet {
        snippet: format!("{word} $0"),
        plain: word.to_owned(),
    };
    item
}

/// The `type X = …` RHS keywords, as the bare words: what follows is the
/// user's `{` or a turbofish written flush (`struct::<T> {`), so no space
/// or brace is guessed.
fn type_item_rhs_items(edit_range: TextRange) -> Vec<CompletionItem> {
    keyword_items(&[SyntaxKind::STRUCT_KW, SyntaxKind::ENUM_KW], edit_range)
}

/// `with $0` and its [`with_shape_item`] where a group may hold an impl (`with_home` is
/// `Some`); `only move` while `ceiling_open`. On the line of the item's
/// end they lead the list, `with` first.
fn trailing_clause_items(
    with_home: Option<syntax::ImplHome>,
    ceiling_open: bool,
    same_line: bool,
    real_text: &str,
    edit_range: TextRange,
) -> Vec<CompletionItem> {
    let keyword = Provenance::Keyword as u8;
    let (with_tier, only_tier) = if same_line {
        (Provenance::Gold as u8, Provenance::Gold as u8 + 1)
    } else {
        (keyword, keyword)
    };
    let mut items = with_home
        .map(|home| {
            vec![
                open_keyword_item("with", with_tier, edit_range),
                with_shape_item(home, with_tier, real_text, edit_range),
            ]
        })
        .unwrap_or_default();
    if ceiling_open {
        items.push(completion_item_at_tier(
            "only move",
            CompletionItemKind::Keyword,
            only_tier,
            TYPE_TIER_NONE,
            None,
            edit_range,
        ));
    }
    items
}

/// The `with` group a `type`'s shapes write: one `impl Self` and one member, the cursor in the
/// member's body.
const TYPE_WITH_GROUP: &str = r"with {
    impl Self {
        ${1:member} = fn(${2:s}: Self) -> ${3:()} {
            $0
        };
    }
}";

/// A `with` group of one impl, laid out for the line at `edit_range`: [`TYPE_WITH_GROUP`] after a
/// `type`; after a `trait`, an empty `impl Type`, whose members the trait names.
fn with_shape_item(
    home: syntax::ImplHome,
    tier: u8,
    real_text: &str,
    edit_range: TextRange,
) -> CompletionItem {
    let group = match home {
        syntax::ImplHome::Type { .. } => TYPE_WITH_GROUP,
        syntax::ImplHome::Trait => {
            r"with {
    impl ${1:Type} {
        $0
    }
}"
        }
    };
    let snippet = lay_out(group, &syntax::line_indent(real_text, edit_range.start()));
    let mut item = completion_item_at_tier(
        "with { impl … { … } }",
        CompletionItemKind::Snippet,
        tier,
        TYPE_TIER_NONE,
        Some("an impl block".to_owned()),
        edit_range,
    );
    item.filter_text = "with".to_owned();
    item.text_edit.insert = InsertText::Snippet {
        plain: snippet_plain(&snippet),
        snippet,
    };
    item
}

/// `impl X { … }` for each head [`impl_head_items`] offers, ranked like the head, the cursor on
/// an indented blank line inside the braces.
fn impl_block_items(
    db: &RootDatabase,
    file: SourceFile,
    home: syntax::ImplHome,
    real_text: &str,
    edit_range: TextRange,
) -> Vec<CompletionItem> {
    let indent = syntax::line_indent(real_text, edit_range.start());
    impl_head_items(db, file, home, edit_range)
        .into_iter()
        .map(|mut item| {
            let head = item.label;
            let snippet = lay_out(
                &format!(
                    r"impl {head} {{
    $0
}}"
                ),
                &indent,
            );
            item.label = format!("impl {head} {{ … }}");
            item.filter_text = format!("impl {head}");
            item.kind = CompletionItemKind::Snippet;
            item.text_edit.insert = InsertText::Snippet {
                plain: snippet_plain(&snippet),
                snippet,
            };
            item
        })
        .collect()
}

/// The expression keywords whose grammar always goes on to a block:
/// `loop {$0}` opens it on one line; `if` and `match` are
/// [`open_keyword_item`]s, the candidate accepted for their condition or
/// scrutinee ending in a space ([`space_before_block`]).
fn block_keyword_items(edit_range: TextRange) -> Vec<CompletionItem> {
    let keyword = Provenance::Keyword as u8;
    vec![
        open_keyword_item("if", keyword, edit_range),
        keyword_snippet_item(
            "loop",
            "loop {$0}".to_owned(),
            "loop".to_owned(),
            edit_range,
        ),
        open_keyword_item("match", keyword, edit_range),
    ]
}

/// The integer types plus `str`/`string`/`bool`/`char` — the nameable
/// builtin types (mirrors [`hir::ty::builtin_type_by_name`]'s name set).
/// Only the names `keep` accepts.
fn builtin_type_items(keep: impl Fn(&str) -> bool, edit_range: TextRange) -> Vec<CompletionItem> {
    [
        "i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "usize", "isize", "str", "string",
        "bool", "char",
    ]
    .iter()
    .filter(|w| keep(w))
    .map(|w| {
        completion_item(
            *w,
            CompletionItemKind::Struct,
            Provenance::Builtin,
            TYPE_TIER_NONE,
            None,
            edit_range,
        )
    })
    .collect()
}

/// The builtin functions (mirrors [`hir::scopes::Builtin`]'s name set and
/// `hir::infer`'s signatures for them). The generic ones have no ONE
/// `hir::Ty`; their detail strings spell the scheme by hand and a same-arity
/// placeholder fn type drives the call snippet (its `{error}` params never
/// render — only the arity is consumed).
fn builtin_fn_items(
    db: &RootDatabase,
    edit_range: TextRange,
    expected: Option<&hir::Ty>,
) -> Vec<CompletionItem> {
    let placeholder_fn = |arity: usize| {
        hir::Ty::fn_type(
            std::iter::repeat_n(hir::Ty::Error, arity).collect(),
            hir::Ty::Error,
        )
    };
    [
        (
            "print",
            hir::Ty::fn_type(vec![hir::Ty::Str], hir::Ty::Unit),
            None,
        ),
        (
            "panic",
            hir::Ty::fn_type(vec![hir::Ty::Str], hir::Ty::Never),
            None,
        ),
        (
            "read_line",
            hir::Ty::fn_type(
                Vec::new(),
                hir::Ty::Named(hir::NamedTy::plain(hir::read_line_result_loc(db))),
            ),
            None,
        ),
        (
            "alloc_array",
            placeholder_fn(1),
            Some("fn::<T>(usize) -> AllocResult::<T>"),
        ),
        (
            "dealloc_array",
            placeholder_fn(2),
            Some("unsafe fn::<T>(T.&raw, usize)"),
        ),
        (
            "add",
            placeholder_fn(2),
            Some("unsafe fn::<T>(T.&raw, usize) -> T.&raw"),
        ),
        (
            "offset",
            placeholder_fn(2),
            Some("unsafe fn::<T>(T.&raw, isize) -> T.&raw"),
        ),
        (
            "copy",
            placeholder_fn(3),
            Some("unsafe fn::<T>(T.&raw, T.&raw, usize)"),
        ),
        ("dangling", placeholder_fn(0), Some("fn::<T>() -> T.&raw")),
        (
            "str_from_utf8",
            hir::Ty::unsafe_fn_type(
                vec![
                    hir::Ty::raw_ptr(hir::Ty::Int(hir::IntKind::U8)),
                    hir::Ty::Int(hir::IntKind::Usize),
                ],
                hir::Ty::Named(hir::NamedTy::plain(hir::utf8_result_loc(db))),
            ),
            None,
        ),
        (
            "str_from_utf8_unchecked",
            hir::Ty::unsafe_fn_type(
                vec![
                    hir::Ty::raw_ptr(hir::Ty::Int(hir::IntKind::U8)),
                    hir::Ty::Int(hir::IntKind::Usize),
                ],
                hir::Ty::Str,
            ),
            None,
        ),
    ]
    .into_iter()
    .map(|(name, ty, detail)| {
        let has_real_type = detail.is_none();
        let tier = if has_real_type {
            type_tier(Some(&ty), expected)
        } else {
            type_tier(None, expected)
        };
        let detail = detail.map(str::to_owned).unwrap_or_else(|| ty.display());
        let mut candidate = completion_item(
            name,
            CompletionItemKind::Function,
            Provenance::Builtin,
            tier,
            Some(detail),
            edit_range,
        );
        insert_fn_as_call(&mut candidate, &ty, tier);
        candidate.whole_expr = true;
        candidate
    })
    .collect()
}

/// Whether a `type` item is best offered as `Enum` or `Struct`.
fn type_item_kind(db: &RootDatabase, item: hir::ItemId<'_>) -> CompletionItemKind {
    if hir::enum_variants(db, item).is_some() {
        CompletionItemKind::Enum
    } else {
        CompletionItemKind::Struct
    }
}

/// Expression-position candidates from the file's top-level items: value
/// items (constructors excluded — not lowered yet) as
/// `Function`/`Constant`, struct type items as `Struct` (construction
/// heads), and each enum's variants by their full paths.
fn file_value_and_type_items(
    db: &RootDatabase,
    file: SourceFile,
    edit_range: TextRange,
    expected: Option<&hir::Ty>,
    scrutinee_slot: bool,
) -> Vec<CompletionItem> {
    hir::file_scope(db, file)
        .iter()
        .flat_map(|(name, resolution)| match resolution {
            hir::Resolution::Item(loc) => {
                let item = loc.to_id(db);
                let ty = hir::signature(db, item);
                let tier = type_tier(Some(&ty), expected);
                let kind = if matches!(ty, hir::Ty::Fn(_)) {
                    CompletionItemKind::Function
                } else {
                    CompletionItemKind::Constant
                };
                // The scrutinee slot's "broader context" layers: an
                // enum-typed file item, then a `fn` producing one.
                let provenance = match scrutinee_layer(db, &ty, scrutinee_slot) {
                    Some(ScrutineeLayer::Value) => SCRUTINEE_ITEM_TIER,
                    Some(ScrutineeLayer::Producer) => SCRUTINEE_PRODUCER_TIER,
                    None => item_provenance(db, &loc) as u8,
                };
                let mut candidate = completion_item_at_tier(
                    name,
                    kind,
                    provenance,
                    tier,
                    Some(ty.display()),
                    edit_range,
                );
                insert_fn_as_call(&mut candidate, &ty, tier);
                candidate.whole_expr = true;
                vec![candidate]
            }
            hir::Resolution::TypeItem(loc) => {
                let item = loc.to_id(db);
                // A struct name heads a construction (`Point(...)`); an
                // enum name is not a value, so its variants are offered in
                // its place, by full path.
                let variants = hir::enum_variants(db, item);
                match variants.as_deref() {
                    Some(variants) => {
                        enum_variant_path_items(name, &loc, variants, edit_range, expected)
                    }
                    None => {
                        // The construction has the struct's type, ranked
                        // like any value.
                        let struct_ty = hir::Ty::Named(hir::NamedTy {
                            decl: loc.clone(),
                            args: expected_named_args(&loc, expected),
                        });
                        vec![completion_item(
                            name,
                            CompletionItemKind::Struct,
                            item_provenance(db, &loc),
                            type_tier(Some(&struct_ty), expected),
                            type_item_detail(db, item),
                            edit_range,
                        )]
                    }
                }
            }
            _ => Vec::new(),
        })
        .collect()
}

/// A file item's provenance: the prelude's items rank with the builtins
/// beside them, below what the user wrote.
fn item_provenance(db: &RootDatabase, loc: &hir::ItemLoc) -> Provenance {
    if loc.file == base_db::prelude_file(db) {
        Provenance::Builtin
    } else {
        Provenance::Item
    }
}

/// An enum's variants as values, by their full paths: `Shape::Point`, and
/// `Shape::Circle($1)` for a variant with a payload, one tab stop per
/// payload element.
fn enum_variant_path_items(
    enum_name: &str,
    loc: &hir::ItemLoc,
    variants: &[(String, Vec<hir::Ty>)],
    edit_range: TextRange,
    expected: Option<&hir::Ty>,
) -> Vec<CompletionItem> {
    let enum_ty = hir::Ty::Named(hir::NamedTy {
        decl: loc.clone(),
        args: expected_named_args(loc, expected),
    });
    // The inserted path is a whole construction (a payload gets its tab
    // stops), so every candidate has the enum's type.
    let tier = type_tier(Some(&enum_ty), expected);
    variants
        .iter()
        .map(|(name, payload)| {
            let path = format!("{enum_name}::{name}");
            let mut item = variant_item(
                name,
                payload,
                path.clone(),
                Provenance::Variant,
                tier,
                edit_range,
            );
            if !payload.is_empty() {
                item.text_edit.insert = InsertText::Snippet {
                    snippet: format!("{path}({})", payload_stops(payload)),
                    plain: path,
                };
            }
            item.whole_expr = true;
            item
        })
        .collect()
}

/// A completion for one enum variant, whatever spelling `label` gives it,
/// detailed by its payload.
fn variant_item(
    name: &str,
    payload: &[hir::Ty],
    label: String,
    provenance: Provenance,
    type_tier: u8,
    edit_range: TextRange,
) -> CompletionItem {
    completion_item(
        label,
        CompletionItemKind::EnumMember,
        provenance,
        type_tier,
        Some(hir::render_variant(name, payload)),
        edit_range,
    )
}

/// The arguments of the enum or struct at `loc` as `expected` pins them:
/// no mention writes them at a variant or construction candidate, so an
/// expectation naming this type lends its own, as inference would.
/// Otherwise none; a generic type ranks and renders bare.
fn expected_named_args(loc: &hir::ItemLoc, expected: Option<&hir::Ty>) -> Vec<hir::GenericArg> {
    match expected {
        Some(hir::Ty::Named(named)) if named.decl == *loc => named.args.clone(),
        _ => Vec::new(),
    }
}

/// One snippet tab stop per payload element: `$1, $2`.
fn payload_stops(payload: &[hir::Ty]) -> String {
    (1..=payload.len())
        .map(|i| format!("${i}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Type-position candidates: only the file's declared types, those `keep`
/// accepts. With `open_args`, a generic one writes `Name::<` and leaves its
/// arguments and `>` to the user (P17).
fn type_scope_items(
    db: &RootDatabase,
    file: SourceFile,
    keep: impl Fn(&hir::ItemLoc) -> bool,
    open_args: bool,
    edit_range: TextRange,
) -> Vec<CompletionItem> {
    hir::type_scope(db, file)
        .iter()
        .filter(|(_, loc)| keep(loc))
        .map(|(name, loc)| {
            let item = loc.to_id(db);
            let mut candidate = completion_item(
                name,
                type_item_kind(db, item),
                Provenance::Item,
                TYPE_TIER_NONE,
                type_item_detail(db, item),
                edit_range,
            );
            if open_args && takes_written_args(db, item) {
                candidate.text_edit.insert = InsertText::Plain(format!("{name}::<"));
            }
            candidate
        })
        .collect()
}

/// Whether a type's binder declares a type or const parameter, which every
/// mention writes.
fn takes_written_args(db: &RootDatabase, item: hir::ItemId<'_>) -> bool {
    hir::item_data(db, item).as_ref().is_some_and(|data| {
        data.generics
            .iter()
            .any(|param| param.kind != hir::item_tree::GenericParamKind::Region)
    })
}

/// Expression/statement-position candidates: file items, builtins,
/// keywords (`let` only at a fresh statement, `break`/`continue` only
/// inside a reachable `loop`), and visible locals. Shared by the ordinary
/// `Expression` context and — with `statement_start: false` — the
/// record-literal fallback when no field expectation is derivable (see
/// [`record_literal_items`]).
#[allow(clippy::too_many_arguments)]
fn expression_position_items(
    db: &RootDatabase,
    file: SourceFile,
    real_root: &SyntaxNode,
    offset: TextSize,
    edit_range: TextRange,
    statement_start: bool,
    in_loop: bool,
    expected: Option<&hir::Ty>,
    scrutinee_slot: bool,
) -> Vec<CompletionItem> {
    let mut items = file_value_and_type_items(db, file, edit_range, expected, scrutinee_slot);
    items.extend(builtin_fn_items(db, edit_range, expected));
    items.extend(block_keyword_items(edit_range));
    items.extend(
        keyword_items(&[SyntaxKind::TRUE_KW, SyntaxKind::FALSE_KW], edit_range)
            .into_iter()
            .map(|item| CompletionItem {
                whole_expr: true,
                ..item
            }),
    );
    let mut words = vec![
        SyntaxKind::FN_KW,
        SyntaxKind::STRUCT_KW,
        SyntaxKind::CONST_KW,
    ];
    if statement_start {
        words.push(SyntaxKind::LET_KW);
    }
    if in_loop {
        words.push(SyntaxKind::BREAK_KW);
        words.push(SyntaxKind::CONTINUE_KW);
    }
    items.extend(keyword_items(&words, edit_range));
    items.extend(
        locals_for(db, file, real_root, offset, statement_start)
            .into_iter()
            .map(|local| {
                // In the scrutinee slot an enum-typed local is ranked by
                // how far away its declaration is, and a local `fn`
                // producing one joins the producer layer; everywhere else
                // every local shares one tier.
                let layer = local
                    .ty
                    .as_ref()
                    .and_then(|ty| scrutinee_layer(db, ty, scrutinee_slot));
                let provenance = match layer {
                    Some(ScrutineeLayer::Value) => {
                        local.depth.min(SCRUTINEE_LOCAL_TIER_MAX as u32) as u8
                    }
                    Some(ScrutineeLayer::Producer) => SCRUTINEE_PRODUCER_TIER,
                    None => Provenance::Local as u8,
                };
                let tier = type_tier(local.ty.as_ref(), expected);
                let mut item = completion_item_at_tier(
                    local.name,
                    CompletionItemKind::Variable,
                    provenance,
                    tier,
                    local_detail(local.ty.as_ref(), local.mutable),
                    edit_range,
                );
                if let Some(ty) = &local.ty {
                    insert_fn_as_call(&mut item, ty, tier);
                }
                item.whole_expr = true;
                item
            }),
    );
    items
}

/// Whether a value of this type can be a `match` scrutinee that dispatches
/// — [`hir::dispatches_on`] behind one peeled borrow, so an enum, a scalar
/// (`char`, the integer types, whose literal patterns dispatch by
/// equality), or a borrow of any of them, because `match` looks through a
/// borrow. The scrutinee slot's test for its leading layers.
///
/// A `fn` returning an enum does NOT dispatch: calling it produces a
/// scrutinee, which [`scrutinee_layer`] ranks as its own layer.
fn dispatches_as_scrutinee(db: &RootDatabase, ty: &hir::Ty) -> bool {
    hir::dispatches_on(db, dispatch_ty(ty))
}

/// Which of the scrutinee slot's layers a candidate of this type joins;
/// `None` outside the slot.
enum ScrutineeLayer {
    /// It dispatches itself ([`dispatches_as_scrutinee`]).
    Value,
    /// It is a `fn` whose call dispatches.
    Producer,
}

fn scrutinee_layer(
    db: &RootDatabase,
    ty: &hir::Ty,
    scrutinee_slot: bool,
) -> Option<ScrutineeLayer> {
    if !scrutinee_slot {
        return None;
    }
    if dispatches_as_scrutinee(db, ty) {
        return Some(ScrutineeLayer::Value);
    }
    match ty {
        hir::Ty::Fn(f) if dispatches_as_scrutinee(db, &f.ret) => Some(ScrutineeLayer::Producer),
        _ => None,
    }
}

/// One borrow layer peeled off, if there is one; the type itself otherwise.
/// Whether what comes back dispatches is [`hir::dispatches_on`]'s call —
/// `str.&` peels to a `str` that dispatches on nothing, and a borrow of a
/// borrow peels to a `Borrow`, which is right: neither `infer_match` nor
/// mir lifts a lens there either.
///
/// `match` projects through borrows, so `s: Opt::<T>.&::<@a>` covers `Opt`'s
/// variants and its arms bind borrows of the payloads. Every scrutinee-side
/// completion has to look through the same lens `infer_match` does, or it
/// would decline exactly the scrutinees the checker accepts.
///
/// This is NOT auto-deref, which is sealed shut: nothing here changes what
/// a `.` means, only which variants a `match` can offer as arms.
fn dispatch_ty(ty: &hir::Ty) -> &hir::Ty {
    match ty {
        hir::Ty::Borrow { referent, .. } => referent,
        _ => ty,
    }
}

/// `receiver.field` completions: the receiver's fields directly
/// (`Ty::Record`) or through its declaration (`Ty::Named`); empty for
/// anything else (no record shape to project through — the diagnostic for
/// a genuinely wrong receiver already squiggles it, this just offers no
/// candidates instead of a wrong one).
///
/// A BORROW receiver has no fields of its own (projecting through it
/// would be auto-deref, which is sealed); its referent's are offered as
/// `*.f`, one `*.` per layer. It also reaches the members its innermost
/// borrow can reach, behind a `*.` per layer above that one. Reach and
/// refusal both come from [`hir::dot_offer`], so the dot offers what a call
/// would accept, counting the borrow the edit adds
/// ([`borrowed_member_item`]); a member that needs a `&mut` the receiver
/// can't provide is offered, refused ([`refuse`]).
///
/// A RIGID receiver has neither fields nor an impl to look in, and its
/// bounds are the only thing that re-opens its dot (TR07) — so its offers
/// come from [`hir::bound_dot_offers`], over the same enumeration
/// bound-directed resolution picks from, narrowed by the same rule. One
/// divergence is deliberate and documented there: a nested body still gets
/// offers for what the captured-dictionary reservation refuses.
///
/// A concrete receiver also reaches the members of the traits implemented
/// for its type ([`hir::concrete_dot_offers`]). On either receiver, a row
/// whose dot-call would be ambiguous writes its G13 escape ([`escape_item`]).
///
/// When the position expects a type the receiver reaches by deref, field
/// and borrow, that chain leads the list ([`chain_item`], P18).
fn field_items(
    db: &RootDatabase,
    file: SourceFile,
    real_root: &SyntaxNode,
    receiver_range: TextRange,
    dot: TextSize,
    edit_range: TextRange,
    expected: Option<&hir::Ty>,
) -> Vec<CompletionItem> {
    let Some(anchor) = real_anchor(real_root, receiver_range.start()) else {
        return Vec::new();
    };
    let Some(item) = hir::checkable_item_at(db, file, &anchor) else {
        return Vec::new();
    };
    let (_, source_map) = hir::body_with_source_map(db, item);
    let Some(expr) = expr_for_range(source_map, real_root, receiver_range) else {
        return Vec::new();
    };
    let inference = hir::infer::infer(db, item);
    let Some(ty) = inference.type_of_expr.get(expr) else {
        return Vec::new();
    };
    // Members are reached through `member_receiver` behind `derefs`; a
    // borrow's fields take one `*.` more.
    let deref = hir::deref_receiver(ty);
    let exclusive = hir::infer::dot_receiver_exclusive(db, item, expr, &deref);
    let member_receiver = deref.receiver;
    let derefs = "*.".repeat(deref.layers);
    let mut items: Vec<CompletionItem> = hir::dot_chains::dot_chains(db, item, expr, expected)
        .into_iter()
        .map(|chain| chain_item(chain, dot, edit_range, expected))
        .collect();
    // Members, offered next to the fields: a CONCRETE receiver's inherent
    // and trait-impl members, a RIGID one's bounds. hir decides which a call
    // would resolve to and which it would refuse, so the offered set and the
    // callable set can't drift; this side renders what it is handed.
    let concrete = hir::concrete_dot_offers(db, file, &member_receiver, exclusive);
    let bounds = hir::bound_dot_offers(db, item, &member_receiver, exclusive);
    for offer in concrete.into_iter().chain(bounds) {
        let refused = offer.refused;
        // A member is fn-shaped, so it may satisfy the position when
        // CALLED — the same ranking a top-level fn gets. The receiver does
        // not count toward the written arity, so a nullary-through-the-dot
        // member inserts `name()`.
        let item = match &offer.escape {
            Some(qualifier) => {
                let receiver = real_root.text().slice(receiver_range).to_string();
                let receiver = EscapeReceiver {
                    text: &receiver,
                    start: receiver_range.start(),
                    derefs: deref.layers,
                    reach: offer.reach,
                };
                escape_item(&offer, qualifier, receiver, expected, edit_range)
            }
            None => {
                let item = fn_shaped_item(
                    offer.name,
                    Provenance::Item,
                    &offer.sig,
                    Some(&offer.sig),
                    expected,
                    edit_range,
                    None,
                );
                member_item(item, offer.reach, dot, &derefs)
            }
        };
        items.push(if refused { refuse(item) } else { item });
    }
    // BUILTIN members (`"...".next_char`), offered on the same dot unless a
    // user member of the name shadows it there. Ranked as a builtin, like
    // the builtin *functions* in expression position.
    for builtin in hir::builtin_dot_members(db, file, ty) {
        let sig = hir::infer::builtin_member_type(db, builtin, ty);
        // The receiver does not count toward the written arity here
        // either. `None` tier candidate: a builtin ranks by its band
        // alone, not by matching its own type against the expectation.
        items.push(fn_shaped_item(
            builtin.name(),
            Provenance::Builtin,
            &sig,
            None,
            expected,
            edit_range,
            None,
        ));
    }
    items
}

/// The receiver a G13 escape passes as its first argument: its source
/// text, where it starts, and how the dot row would have reached it.
struct EscapeReceiver<'a> {
    text: &'a str,
    start: TextSize,
    derefs: usize,
    reach: hir::DotReach,
}

/// A dot member row whose dot-call would be ambiguous (G13), written as
/// the escape `Qualifier::name(x, $1)`: the receiver goes first, spelled as
/// the dot reaches it (`x.*`, `x.&`). The edit takes back the receiver, so
/// the filter text starts with it.
fn escape_item(
    offer: &hir::MemberDotOffer,
    qualifier: &str,
    receiver: EscapeReceiver<'_>,
    expected: Option<&hir::Ty>,
    edit_range: TextRange,
) -> CompletionItem {
    let mut argument = format!("{}{}", receiver.text, ".*".repeat(receiver.derefs));
    if let hir::DotReach::WrittenBorrow { mutable } = receiver.reach {
        argument.push_str(borrow_spelling(mutable));
    }
    let mut item = fn_shaped_item(
        offer.name.clone(),
        Provenance::Item,
        &offer.sig,
        Some(&offer.sig),
        expected,
        edit_range,
        Some((qualifier, &argument)),
    );
    item.text_edit.range = TextRange::new(receiver.start, edit_range.end());
    item.filter_text = format!("{}.{}", receiver.text, offer.name);
    item
}

/// The written borrow of a receiver, `.&` or `.&mut`.
fn borrow_spelling(mutable: bool) -> &'static str {
    if mutable { ".&mut" } else { ".&" }
}

/// A dot's place chain (P18) as a row. Typing the field's own name picks a
/// field's chain.
fn chain_item(
    chain: hir::dot_chains::DotChain,
    dot: TextSize,
    edit_range: TextRange,
    expected: Option<&hir::Ty>,
) -> CompletionItem {
    use hir::dot_chains::ChainStep;
    // A field read that doesn't fit ranks like any candidate of its type.
    let tier = match chain.fit {
        None => type_tier(Some(&chain.ty), expected),
        fit => fit_tier(fit),
    };
    let label = (chain.steps.iter())
        .map(|step| match step {
            ChainStep::Deref => "*".to_owned(),
            ChainStep::Field(name) => name.clone(),
            ChainStep::Borrow { mutable } => borrow_spelling(*mutable)[1..].to_owned(),
        })
        .collect::<Vec<_>>()
        .join(".");
    let mut item = completion_item(
        label.clone(),
        CompletionItemKind::Field,
        Provenance::Item,
        tier,
        Some(chain.ty.display()),
        edit_range,
    );
    item.whole_expr = true;
    item.filter_text = chain.field().map_or(label, str::to_owned);
    if let [ChainStep::Borrow { mutable }] = chain.steps.as_slice() {
        let borrow = borrow_spelling(*mutable);
        item.text_edit.insert = InsertText::Plain(borrow.to_owned());
        item.filter_text = borrow.to_owned();
        item = over_dot(item, dot);
    }
    if chain.refused { refuse(item) } else { item }
}

/// `item` as a call the checker refuses: sorted last (P16).
fn refuse(mut item: CompletionItem) -> CompletionItem {
    // The key's first character is its type tier.
    item.sort_text
        .replace_range(..1, &TYPE_TIER_REFUSED.to_string());
    item
}

/// A dot member item: with the `*.`s in `derefs` written before it and shown
/// in its label (typing the member's own name still picks it), or, when
/// `derefs` is empty, with the borrow it needs ([`borrowed_member_item`]).
fn member_item(
    item: CompletionItem,
    reach: hir::DotReach,
    dot: TextSize,
    derefs: &str,
) -> CompletionItem {
    if derefs.is_empty() {
        return borrowed_member_item(item, reach, dot);
    }
    let mut item = item;
    item.filter_text = item.label.clone();
    item.label = format!("{derefs}{}", item.label);
    item.text_edit.insert = item.text_edit.insert.prefixed(derefs);
    item
}

/// A dot item whose member an owned receiver reaches only through a written
/// borrow ([`hir::DotReach::WrittenBorrow`]): the edit takes the `.` back
/// and writes `.&.get()` / `.&mut.get()`, and the filter text starts with
/// the dot. Any other item passes through untouched.
fn borrowed_member_item(
    mut item: CompletionItem,
    reach: hir::DotReach,
    dot: TextSize,
) -> CompletionItem {
    let hir::DotReach::WrittenBorrow { mutable } = reach else {
        return item;
    };
    let borrow = format!("{}.", borrow_spelling(mutable));
    item.text_edit.insert = item.text_edit.insert.prefixed(&borrow);
    item.filter_text = format!(".{}", item.label);
    over_dot(item, dot)
}

/// `item` with its edit taking the dot back, for an insert that starts with
/// its own `.` (a written borrow, `.&`).
fn over_dot(mut item: CompletionItem, dot: TextSize) -> CompletionItem {
    item.text_edit.range = TextRange::new(dot, item.text_edit.range.end());
    item
}

/// The second segment of a `::` path (`Shape::Circle`) in expression
/// position: the base name's own enum variants, detail rendered
/// like `hover`'s variant hover. Empty for anything the base doesn't
/// resolve to an enum `type` item (a plain value item, a struct-type item,
/// or nothing at all) — those already get their own squiggle.
fn variant_segment_items(
    db: &RootDatabase,
    file: SourceFile,
    base_name: &str,
    edit_range: TextRange,
    expected: Option<&hir::Ty>,
) -> Vec<CompletionItem> {
    let Some(hir::Resolution::TypeItem(loc)) = hir::file_scope(db, file).resolve(base_name) else {
        return Vec::new();
    };
    let Some(variants) = hir::enum_variants(db, loc.to_id(db)).as_ref() else {
        return Vec::new();
    };
    let args = expected_named_args(&loc, expected);
    variants
        .iter()
        .enumerate()
        .map(|(index, (name, payload))| {
            // The candidate's type is the one the path has: the enum for a
            // payload-less variant, its constructor `fn` otherwise.
            let candidate = hir::ResolvedVariant {
                decl: loc.clone(),
                args: args.clone(),
                index: index as u32,
                name: std::sync::Arc::from(name.as_str()),
            }
            .value_ty(db);
            CompletionItem {
                whole_expr: true,
                ..variant_item(
                    name,
                    payload,
                    name.clone(),
                    Provenance::Item,
                    type_tier(Some(&candidate), expected),
                    edit_range,
                )
            }
        })
        .collect()
}

/// Match-arm pattern candidates: the scrutinee's enum variants,
/// ranked uncovered-first over the other (already-written) arms' patterns
/// — read via `InferenceResult::variant_of_pat`, never recomputed — then
/// `_`. Non-enum (or unknown) scrutinee: no variants to suggest, so just
/// `_` in a bare slot, nothing at all past a `::` (there's no variant to
/// even guess at).
///
/// `bare` picks the insertion spelling: a bare pattern slot has no `::` at
/// all yet, so inserting a bare variant name would just bind a fresh local
/// under that name (bare names always bind, never reinterpret as a
/// variant — G25) — it inserts the sigil form `::Variant` instead (the
/// terser of the two safe spellings, mirroring how the sigil elides the
/// enum in handwritten patterns; the qualified `Enum::Variant` stays
/// valid syntax, it's just not what completion inserts). Label matches
/// the insertion (`::Variant` — what you see is what inserts) while
/// `filter_text` stays the bare variant name so a typed prefix like
/// `Cir` still matches. A pattern
/// already past a `::` (elided sigil or `Enum::`-qualified) inserts just
/// the variant name; the sigil is already on screen.
fn match_arm_items(
    db: &RootDatabase,
    file: SourceFile,
    real_root: &SyntaxNode,
    offset: TextSize,
    scrutinee_range: TextRange,
    bare: bool,
    edit_range: TextRange,
) -> Vec<CompletionItem> {
    let wildcard = || {
        vec![completion_item(
            "_",
            CompletionItemKind::Keyword,
            Provenance::Keyword,
            TYPE_TIER_NONE,
            None,
            edit_range,
        )]
    };

    let Some(anchor) = real_anchor(real_root, scrutinee_range.start()) else {
        return Vec::new();
    };
    let Some(item) = hir::checkable_item_at(db, file, &anchor) else {
        return Vec::new();
    };
    let (_, source_map) = hir::body_with_source_map(db, item);
    let Some(scrutinee_expr) = expr_for_range(source_map, real_root, scrutinee_range) else {
        return Vec::new();
    };
    let inference = hir::infer::infer(db, item);

    // Through the borrow, if there is one: the arms of a borrowed match are
    // the same arms, and only the bindings' types differ.
    let enum_named = match inference.type_of_expr.get(scrutinee_expr).map(dispatch_ty) {
        Some(hir::Ty::Named(named)) if hir::enum_variants(db, named.decl.to_id(db)).is_some() => {
            named.clone()
        }
        _ => return if bare { wildcard() } else { Vec::new() },
    };
    let Some(variants) = hir::enum_variants(db, enum_named.decl.to_id(db)).as_ref() else {
        return if bare { wildcard() } else { Vec::new() };
    };

    // The other (already-written) arms' patterns: back-mapped to `PatId`s
    // so the covered set reads what `infer` already resolved each one to,
    // rather than recomputing variant resolution here.
    let Some(scrutinee_node) = source_map
        .node_for_expr(scrutinee_expr)
        .map(|ptr| ptr.to_node(real_root))
    else {
        return Vec::new();
    };
    let Some(match_expr) = scrutinee_node.ancestors().find_map(ast::MatchExpr::cast) else {
        return Vec::new();
    };
    let mut covered = vec![false; variants.len()];
    for arm in match_expr.arms() {
        // The arm being typed right now (its range contains the cursor) is
        // not an "other" arm — its own (possibly nonsensical, half-typed)
        // pattern must not count as covering anything.
        if arm.syntax().text_range().contains(offset) {
            continue;
        }
        let Some(pat) = arm.pat() else { continue };
        let Some(pat_id) = source_map.pat_for_node(SyntaxNodePtr::new(pat.syntax())) else {
            continue;
        };
        if let Some(variant) = inference.variant_of_pat.get(pat_id) {
            covered[variant.index as usize] = true;
        }
    }

    // A pattern names a variant of the scrutinee's own enum, so every
    // candidate shares one tier (gold or not), ahead of where an
    // unrankable candidate would sort and behind the arm-list template's
    // pinned `0`, preserving gold-before-covered within the tier.
    let mut items: Vec<CompletionItem> = variants
        .iter()
        .enumerate()
        .map(|(index, (name, payload))| {
            let insert = if bare {
                format!("::{name}")
            } else {
                name.clone()
            };
            let provenance = if covered[index] {
                Provenance::Item
            } else {
                Provenance::Gold
            };
            let mut item = variant_item(
                name,
                payload,
                insert.clone(),
                provenance,
                PATTERN_VARIANT_TIER,
                edit_range,
            );
            if bare {
                // The label/insertion carry the sigil, but filtering must
                // match what the user actually types (`Cir`, not `::Cir`).
                item.filter_text = name.clone();
            }
            // A payload-carrying variant inserts a snippet with a
            // tab-stop per payload element (`::Circle($1)` /
            // `Pair($1, $2)`, matching the context's own spelling) — one
            // stop each, not one for the lot, because inference counts
            // a pattern's sub-patterns against the variant's payloads
            // and hands a mismatch the `PatternArity` error. A
            // snippet-incapable client falls back to the bare insertion
            // (no parens — there's no sound name to invent).
            if !payload.is_empty() {
                item.text_edit.insert = InsertText::Snippet {
                    snippet: format!("{insert}({})", payload_stops(payload)),
                    plain: insert,
                };
            }
            item
        })
        .collect();
    if bare {
        items.extend(wildcard());
    }
    items
}

/// The whole arm list for an arm-less `match` over an enum: one gold
/// snippet writing every variant as an arm, payload bindings and arm bodies
/// as tab stops in document order.
///
/// Empty unless the scrutinee's type is a `Ty::Named` enum. Non-enum
/// scrutinees offer nothing at all — there are no arms to guess.
fn match_template_items(
    db: &RootDatabase,
    file: SourceFile,
    real_root: &SyntaxNode,
    real_text: &str,
    awaiting: &MatchAwaitingArms,
    edit_range: TextRange,
) -> Vec<CompletionItem> {
    let Some(anchor) = real_anchor(real_root, awaiting.scrutinee_range.start()) else {
        return Vec::new();
    };
    let Some(item) = hir::checkable_item_at(db, file, &anchor) else {
        return Vec::new();
    };
    let (_, source_map) = hir::body_with_source_map(db, item);
    let Some(scrutinee) = expr_for_range(source_map, real_root, awaiting.scrutinee_range) else {
        return Vec::new();
    };
    let inference = hir::infer::infer(db, item);
    // Through the borrow, if there is one — same lens as [`match_arm_items`].
    let Some(hir::Ty::Named(named)) = inference.type_of_expr.get(scrutinee).map(dispatch_ty) else {
        return Vec::new();
    };
    let Some(variants) = hir::enum_variants(db, named.decl.to_id(db)).as_ref() else {
        return Vec::new();
    };
    if variants.is_empty() {
        return Vec::new();
    }

    let indent = syntax::line_indent(real_text, awaiting.match_start);
    // Type tier `0`, not [`TYPE_TIER_NONE`]: the arm list is the one answer
    // the grammar admits at this position regardless of what the position
    // *expects* a value to look like, so it must lead even when a typed
    // prefix (`match s n˽`) carries an expectation another candidate
    // happens to satisfy exactly.
    let mut template = completion_item(
        "match arms",
        CompletionItemKind::Snippet,
        Provenance::Gold,
        0,
        Some(format!(
            "all {} {} of {}",
            variants.len(),
            if variants.len() == 1 {
                "variant"
            } else {
                "variants"
            },
            named.decl.name,
        )),
        edit_range,
    );
    template.text_edit.insert = InsertText::Snippet {
        snippet: match_template(variants, &indent, awaiting.shape, true),
        plain: match_template(variants, &indent, awaiting.shape, false),
    };
    vec![template]
}

/// The arm-list text: one arm per variant, house-formatted, closing brace
/// back at the `match`'s own indentation.
///
/// **The indentation is ABSOLUTE** — every continuation line carries the
/// full indentation it should end up with (P12). Zed's snippet insertion
/// shifts the body by its indents query's suggestion for the first arm
/// minus that arm's indentation in the text, which is zero for an absolute
/// arm list opening on its own line. `insertTextMode` cannot pin this down
/// instead: Zed reads it only on its non-snippet path.
///
/// `snippet` picks the two spellings apart. With tab stops, a payload gets
/// **one stop per element** (`::Pair($1, $2)`) because a pattern must name
/// exactly as many bindings as the variant declares. Without them the
/// parens are dropped entirely rather than left empty — the same call
/// `match_arm_items` makes for a single variant, and for the same reason:
/// there is no sound name to invent, and `::Pair()` claims an arity of zero.
///
/// `shape` picks whether the arm list's own braces are part of the output.
/// [`ArmListShape::NoBraces`] writes them (nothing else will); under
/// [`ArmListShape::EmptyBraces`] the pair already sits in the tree —
/// courtesy of the client's auto-close, per [`match_awaiting_arms`] — and
/// this emits arms only, so the existing `}` lands, unduplicated, right
/// after the last arm at `indent`. The output always starts with `\n`
/// before the first arm: the tight auto-close shape needs it to put the arm
/// list on its own line, and the across-whitespace `EmptyBraces` case is
/// accepted as-is rather than stripped, leaving the buffer's own blank line
/// where it was.
fn match_template(
    variants: &[(String, Vec<hir::Ty>)],
    indent: &str,
    shape: ArmListShape,
    snippet: bool,
) -> String {
    let mut out = String::new();
    if shape == ArmListShape::NoBraces {
        out.push('{');
    }
    out.push('\n');
    let mut stop = 1;
    for (name, payload) in variants {
        out.push_str(indent);
        out.push_str(syntax::INDENT_UNIT);
        out.push_str("::");
        out.push_str(name);
        if snippet && !payload.is_empty() {
            out.push('(');
            for i in 0..payload.len() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&format!("${stop}"));
                stop += 1;
            }
            out.push(')');
        }
        out.push_str(" => ");
        if snippet {
            out.push_str(&format!("${stop}"));
            stop += 1;
        }
        out.push_str(",\n");
    }
    out.push_str(indent);
    if shape == ArmListShape::NoBraces {
        out.push('}');
    }
    out
}

/// A shorthand record-literal field name: the missing fields of the
/// expected record type (construction `Foo(struct { … })`, or an
/// annotated `let`/`static`/`const` initializer — both read straight off
/// the syntax in [`expected_record`]; `type_underlying` is the only
/// semantic lookup, real bidirectional expectations are
/// [`expected_type_at`]'s job). Fields already written elsewhere in the
/// literal are excluded. A visible local
/// whose name matches a missing field is the shorthand case in the flesh —
/// it ranks above every field (`Provenance::Gold`).
///
/// No expectation derivable at all (an un-annotated `let`, a value passed
/// to something that isn't a bare-name construction, …): the record's
/// shape says nothing here, so this falls back to the plain
/// expression-position candidates — it's still an expression position,
/// just one this pass can't type. (The alternative — offering nothing —
/// is defensible too, but silently going quiet on every un-derivable
/// expectation would be a worse floor than the ordinary expression
/// candidates a user would otherwise get typing anywhere else.)
fn record_literal_items(
    db: &RootDatabase,
    file: SourceFile,
    real_root: &SyntaxNode,
    offset: TextSize,
    record_start: TextSize,
    edit_range: TextRange,
    expected: Option<&hir::Ty>,
) -> Vec<CompletionItem> {
    let Some(anchor) = real_anchor(real_root, record_start) else {
        return Vec::new();
    };
    let Some(record_expr) = anchor.ancestors().find_map(ast::RecordExpr::cast) else {
        return Vec::new();
    };

    let already_written: Vec<String> = record_expr
        .fields()
        .filter(|field| !field.syntax().text_range().contains(offset))
        .filter_map(|field| field.name_ref())
        .map(|name_ref| name_ref.text())
        .collect();

    let Some(hir::Ty::Record(rec)) = expected_record(db, file, &record_expr) else {
        return expression_position_items(
            db,
            file,
            real_root,
            offset,
            edit_range,
            false,
            in_loop(&anchor),
            expected,
            false,
        );
    };

    let missing: Vec<&(String, hir::Ty)> = rec
        .fields
        .iter()
        .filter(|(name, _)| !already_written.contains(name))
        .collect();

    let mut items: Vec<CompletionItem> = locals_for(db, file, real_root, offset, false)
        .into_iter()
        .filter_map(|local| {
            // The gold local's own expectation is the field it would fill
            // (shorthand: `x` means `x = x`): matching the field's *type*
            // too ranks it tier 0.
            let (_, field_ty) = missing.iter().find(|(field, _)| **field == local.name)?;
            Some(completion_item(
                local.name,
                CompletionItemKind::Variable,
                Provenance::Gold,
                type_tier(local.ty.as_ref(), Some(field_ty)),
                local_detail(local.ty.as_ref(), local.mutable),
                edit_range,
            ))
        })
        .collect();
    items.extend(missing.iter().map(|(name, ty)| {
        // A field *name* is not a value — nothing to rank (its detail
        // already shows the type the value must have).
        let mut item = completion_item(
            name.clone(),
            CompletionItemKind::Field,
            Provenance::Item,
            TYPE_TIER_NONE,
            Some(ty.display()),
            edit_range,
        );
        // `x = $1` snippets past the field name, tab-stop ready for the
        // value; a snippet-incapable client gets just `x = ` (the shorthand
        // gold-local match above stays a plain bare name — unchanged). Both
        // spellings define with `=`: a plain fallback of `x: ` would hand
        // that client the retired spelling, which is now a parse error.
        item.text_edit.insert = InsertText::Snippet {
            snippet: format!("{name} = $1"),
            plain: format!("{name} = "),
        };
        item
    }));
    items
}

/// The record type a literal at `record_expr` is expected to have —
/// syntactic only: either the single argument of a bare-name construction
/// call (`Foo(struct { … })`) or the initializer of a `let`/`static`/
/// `const` item annotated with a bare type name. Anything else (no
/// annotation, a `RecordType`-literal annotation, a
/// callee that isn't a plain name) yields `None` — [`expected_type_at`]'s
/// job, not this pass's.
fn expected_record(
    db: &RootDatabase,
    file: SourceFile,
    record_expr: &ast::RecordExpr,
) -> Option<hir::Ty> {
    let parent = record_expr.syntax().parent()?;
    if parent.kind() == SyntaxKind::ARG_LIST {
        let call = ast::CallExpr::cast(parent.parent()?)?;
        let ast::Expr::PathExpr(callee) = call.callee()? else {
            return None;
        };
        if callee.colon2_token().is_some() {
            return None;
        }
        let name = callee.name_ref()?.text();
        let hir::Resolution::TypeItem(loc) = hir::file_scope(db, file).resolve(&name)? else {
            return None;
        };
        return hir::type_underlying(db, loc.to_id(db));
    }
    let ty = if let Some(let_stmt) = ast::LetStmt::cast(parent.clone()) {
        let_stmt.ty()
    } else if let Some(static_item) = ast::StaticItem::cast(parent) {
        static_item.ty()
    } else {
        None
    }?;
    let ast::Type::PathType(path_ty) = ty else {
        return None;
    };
    if path_ty.variant_name_ref().is_some() {
        return None;
    }
    let name = path_ty.name_ref()?.text();
    let hir::Resolution::TypeItem(loc) = hir::type_scope(db, file).resolve(&name)? else {
        return None;
    };
    hir::type_underlying(db, loc.to_id(db))
}

/// A field-name slot inside a record-destructuring pattern
/// (`let struct { <cursor> } = p;`, a `fn (struct { <cursor> }: T)`
/// parameter, or the inner `struct { <cursor> }` of a `Name(…)` newtype
/// pattern): the field names of the record type flowing into the pattern,
/// minus the fields already bound elsewhere in the *same* pattern.
///
/// The type comes from the real snapshot's `InferenceResult::type_of_pat`
/// — the record type `check_pat` matched this pattern against (the
/// initializer's type for a `let`, the parameter's annotation, the
/// newtype's underlying record) — never reconstructed syntactically. A
/// completed field inserts just its own name (the shorthand binding); the
/// surrounding `mut`, `..` rest, and `= pattern` spellings all stay valid
/// around it, so no snippet is needed. Detail is the field's own type,
/// like every other field completion.
///
/// When the pattern's type isn't a record we can project through (unknown,
/// still-inferring, or genuinely non-record — each already carries its own
/// squiggle), this offers no field items rather than guessing; a record
/// pattern's field slot has no other generally-valid candidates, so that
/// leaves the same empty result the classifier gave before this.
fn record_pattern_items(
    db: &RootDatabase,
    file: SourceFile,
    real_root: &SyntaxNode,
    offset: TextSize,
    record_pat_start: TextSize,
    edit_range: TextRange,
) -> Vec<CompletionItem> {
    let Some(anchor) = real_anchor(real_root, record_pat_start) else {
        return Vec::new();
    };
    let Some(record_pat) = anchor.ancestors().find_map(ast::RecordPat::cast) else {
        return Vec::new();
    };

    // Fields already bound earlier in this pattern — excluding the field
    // slot the cursor sits in (its own half-typed name must not exclude
    // itself). Mirrors `record_literal_items`' already-written filter.
    let already_bound: Vec<String> = record_pat
        .fields()
        .filter(|field| !field.syntax().text_range().contains(offset))
        .filter_map(|field| field.field_name())
        .map(|name| name.text())
        .collect();

    let Some(item) = hir::checkable_item_at(db, file, &anchor) else {
        return Vec::new();
    };
    let (_, source_map) = hir::body_with_source_map(db, item);
    let Some(pat_id) = source_map.pat_for_node(SyntaxNodePtr::new(record_pat.syntax())) else {
        return Vec::new();
    };
    let inference = hir::infer::infer(db, item);
    let Some(ty) = inference.type_of_pat.get(pat_id) else {
        return Vec::new();
    };
    // Anything without a record shape has nothing to complete against.
    let Some(record) = hir::ty::record_of(db, ty) else {
        return Vec::new();
    };
    record
        .fields
        .iter()
        .filter(|(name, _)| !already_bound.contains(name))
        .map(|(name, ty)| {
            // A field *name* binds a value, it is not itself a value — there
            // is nothing to rank against an expectation (its detail already
            // shows the type the binding will have). Like `record_literal_
            // items`' field candidates, it stays at `TYPE_TIER_NONE`.
            completion_item(
                name.clone(),
                CompletionItemKind::Field,
                Provenance::Item,
                TYPE_TIER_NONE,
                Some(ty.display()),
                edit_range,
            )
        })
        .collect()
}

/// The type the expression completed at `offset` is expected to have, when
/// the REAL tree can prove one — read from the persisted
/// [`hir::InferenceResult::expectation_of_expr`]. Exactly three provable
/// shapes; everything else is `None` (no syntactic reconstruction — type
/// ranking simply doesn't apply then):
///
/// - A typed prefix (`let s: str = pri|`, `f(pri|)`, `x.fi|`): the prefix
///   is part of a real, registered expression ending exactly at the cursor
///   (`pri` as a `PathExpr`, `x.fi` as a `FieldExpr`) — climb from the
///   prefix's start token to the innermost such expression and read its
///   expectation.
/// - A fresh hole right after an annotated `let`'s `=` (`let s: str = |`):
///   the absent initializer lowers as `ExprData::Missing`, which IS
///   checked against the annotation and so carries the expectation — but a
///   missing expression has no syntax node to back-map through, so it is
///   reached structurally instead: the `let`'s pattern maps to its
///   `PatId`, and the body's one `Stmt::Let` holding that pattern names
///   the initializer's `ExprId`.
/// - A dot awaiting its name (`f(p.|)`): the body already holds the field
///   expression, ending at the dot.
fn expected_type_at(
    db: &RootDatabase,
    file: SourceFile,
    real_root: &SyntaxNode,
    offset: TextSize,
    edit_range: TextRange,
) -> Option<hir::Ty> {
    if !edit_range.is_empty() {
        return expectation_ending_at(
            db,
            file,
            real_anchor(real_root, edit_range.start())?,
            offset,
        );
    }

    // No prefix: the provable holes are a `let`'s missing initializer —
    // the nearest non-trivia token left of the cursor is its `=` — and a
    // dot awaiting its name, whose field expression the body already holds.
    let mut token = real_root.token_at_offset(offset).left_biased()?;
    while matches!(token.kind(), SyntaxKind::WHITESPACE | SyntaxKind::COMMENT) {
        token = token.prev_token()?;
    }
    if token.kind() == SyntaxKind::DOT {
        return expectation_ending_at(db, file, token.parent()?, token.text_range().end());
    }
    if token.kind() != SyntaxKind::EQ {
        return None;
    }
    let let_stmt = ast::LetStmt::cast(token.parent()?)?;
    if let_stmt.initializer().is_some() {
        return None;
    }
    let pat = let_stmt.pat()?;
    let item = hir::checkable_item_at(db, file, let_stmt.syntax())?;
    let (body, source_map) = hir::body_with_source_map(db, item);
    let pat_id = source_map.pat_for_node(SyntaxNodePtr::new(pat.syntax()))?;
    let inference = hir::infer::infer(db, item);
    for (_, data) in body.exprs.iter() {
        let hir::body::ExprData::Block { stmts, .. } = data else {
            continue;
        };
        for stmt in stmts {
            if let hir::body::Stmt::Let { pat, init, .. } = stmt
                && *pat == pat_id
            {
                return inference.expectation_of_expr.get((*init)?).cloned();
            }
        }
    }
    None
}

/// The expectation of the innermost registered expression that ends at
/// `end`, climbing from `node`; `None` once the climb passes `end`.
fn expectation_ending_at(
    db: &RootDatabase,
    file: SourceFile,
    mut node: SyntaxNode,
    end: TextSize,
) -> Option<hir::Ty> {
    let item = hir::checkable_item_at(db, file, &node)?;
    let (_, source_map) = hir::body_with_source_map(db, item);
    let inference = hir::infer::infer(db, item);
    loop {
        if node.text_range().end() == end
            && let Some(expr) = source_map.expr_for_node(SyntaxNodePtr::new(&node))
        {
            return inference.expectation_of_expr.get(expr).cloned();
        }
        if node.text_range().end() > end {
            return None;
        }
        node = node.parent()?;
    }
}

/// The real-tree node whose position best represents `offset`: the token
/// at-or-after the cursor (see the module doc — trivia already attaches to
/// the correct enclosing node, so this needs no further back-mapping).
fn real_anchor(real_root: &SyntaxNode, offset: TextSize) -> Option<SyntaxNode> {
    real_root
        .token_at_offset(offset)
        .right_biased()
        .and_then(|t| t.parent())
}

/// The real-tree `ExprId` for a speculative-tree range that ends before the
/// cursor (see the module doc): starts at the real token at `range`'s own
/// start, then climbs ancestors until one both has the exact same range
/// and is registered in `source_map` — skipping wrapper nodes (`NameRef`,
/// a parenthesized expression's own paren node, …) that share the range
/// but were never themselves the node passed to `alloc_expr`. Bails once a
/// node's range grows past `range`'s end without a match — the target was
/// never registered (broken source, or a range that wasn't actually
/// identical between the two trees after all).
fn expr_for_range(
    source_map: &hir::BodySourceMap,
    real_root: &SyntaxNode,
    range: TextRange,
) -> Option<hir::ExprId> {
    let mut node = real_anchor(real_root, range.start())?;
    loop {
        if node.text_range() == range
            && let Some(expr) = source_map.expr_for_node(SyntaxNodePtr::new(&node))
        {
            return Some(expr);
        }
        if node.text_range().end() > range.end() {
            return None;
        }
        node = node.parent()?;
    }
}

/// A visible local, as a completion candidate.
struct Local {
    name: String,
    mutable: bool,
    /// The inferred type, for the sort key's TYPE tier and the scrutinee slot's enum test.
    /// `None` when inference has no entry.
    ty: Option<hir::Ty>,
    /// Definition-scope distance from the completion position — see
    /// [`hir::ExprScopes::visible_bindings_with_depth`]. Only the
    /// scrutinee slot ranks on it; every other context ignores it.
    depth: u32,
}

/// Visible locals at `offset` — the candidate source for expression/
/// statement-start completions. Empty when `offset` isn't inside any item's
/// body (defensive; shouldn't happen for a position classified as
/// `Expression`).
fn locals_for(
    db: &RootDatabase,
    file: SourceFile,
    real_root: &SyntaxNode,
    offset: TextSize,
    statement_start: bool,
) -> Vec<Local> {
    let Some(anchor) = real_anchor(real_root, offset) else {
        return Vec::new();
    };
    let Some(item) = hir::checkable_item_at(db, file, &anchor) else {
        return Vec::new();
    };
    let (body, source_map) = hir::body_with_source_map(db, item);
    let expr_scopes = hir::expr_scopes(db, item);
    let bindings = if statement_start {
        let Some(block) = anchor.ancestors().find_map(ast::BlockExpr::cast) else {
            return Vec::new();
        };
        locals_in_block(body, source_map, expr_scopes, &block, offset, true)
    } else {
        let Some((node, expr_id)) = anchor.ancestors().find_map(|n| {
            let expr_id = source_map.expr_for_node(SyntaxNodePtr::new(&n))?;
            Some((n, expr_id))
        }) else {
            return Vec::new();
        };
        // The cursor sits in no lowered expression of its own — e.g. the
        // empty initializer of `let t = $0;` — so the nearest one is the
        // enclosing block, whose scope is its *entry* scope and misses every
        // `let` before the cursor. Reconstruct the scope at `offset` instead.
        if let Some(block) = ast::BlockExpr::cast(node) {
            locals_in_block(body, source_map, expr_scopes, &block, offset, false)
        } else {
            let Some(scope) = expr_scopes.scope_of(expr_id) else {
                return Vec::new();
            };
            expr_scopes.visible_bindings_with_depth(scope)
        }
    };
    let inference = hir::infer::infer(db, item);
    bindings
        .into_iter()
        .map(|(name, binding, depth)| Local {
            mutable: body.bindings[binding].mutable,
            ty: inference.type_of_binding.get(binding).cloned(),
            name,
            depth,
        })
        .collect()
}

/// Visible bindings right before `offset` inside `block` (a real, already-
/// parsed block): the block's own entry scope, with each `let` before the
/// cursor overlaid in source order (shadowing later ones) — reconstructs
/// exactly the scope `hir::scopes::compute_expr_scopes` would have handed a
/// statement written at `offset`, without needing an `ExprId` there (there
/// usually isn't one — that's the position we're completing).
///
/// The reconstruction extends to the definition-scope DISTANCES too: each
/// `let` opens a scope over the one before it — including a binding-free
/// `let _ = …`, which still costs a hop in the real chain — so overlaying
/// one pushes everything already visible a hop further away. No caller
/// ranks on the distance from *this* path today (the scrutinee slot always
/// resolves a real `ExprId`, never a statement-start position), so this is
/// unexercised rather than tested; kept accurate anyway, since a
/// reconstruction that got it wrong would be a trap for the one that
/// eventually does rank on it.
fn locals_in_block(
    body: &hir::Body,
    source_map: &hir::BodySourceMap,
    expr_scopes: &hir::ExprScopes,
    block: &ast::BlockExpr,
    offset: TextSize,
    statement_start: bool,
) -> Vec<(String, hir::BindingId, u32)> {
    let Some(block_id) = source_map.expr_for_node(SyntaxNodePtr::new(block.syntax())) else {
        return Vec::new();
    };
    let Some(scope) = expr_scopes.scope_of(block_id) else {
        return Vec::new();
    };
    let mut current = expr_scopes.visible_bindings_with_depth(scope);
    for stmt in block.statements() {
        // A statement that ends after `offset` contains the cursor: a `let`
        // is not in scope in its own initializer.
        if stmt.syntax().text_range().end() > offset {
            break;
        }
        let ast::Stmt::LetStmt(let_stmt) = &stmt else {
            // Neither `Assign` nor a plain `Expr` statement changes scope.
            continue;
        };
        // An unterminated `let` ends at its last parsed token (`let t = $0`
        // at the `=`, `let t = s + $0` at the `+`), before the cursor. Off a
        // statement start, the cursor is inside an expression, so when such
        // a `let` is the last node (statement or tail) before it, that
        // expression is the `let`'s own initializer.
        let last_before_cursor = let_stmt
            .syntax()
            .next_sibling()
            .is_none_or(|next| next.text_range().start() >= offset);
        if !statement_start && let_stmt.semicolon_token().is_none() && last_before_cursor {
            break;
        }
        let Some(pat) = let_stmt.pat() else { continue };
        let Some(pat_id) = source_map.pat_for_node(SyntaxNodePtr::new(pat.syntax())) else {
            continue;
        };
        let bindings = body.pat_scope_entries(pat_id);
        // `compute_expr_scopes` allocates a scope for every `let`, even a
        // `let _ = …` with no bindings at all — so every hop bumps depth
        // here too, before the (possibly empty) bindings loop below.
        for (_, _, depth) in current.iter_mut() {
            *depth += 1;
        }
        for (name, binding) in bindings {
            match current.iter_mut().find(|(n, _, _)| *n == name) {
                Some(slot) => {
                    slot.1 = binding;
                    slot.2 = 0;
                }
                None => current.push((name, binding, 0)),
            }
        }
    }
    current
}

/// A borrow type's region turbofish being written: `T.˽`, `T.&m˽`,
/// `T.&mut:˽`, `T.&::<@˽`, or a further member of a join, `T.&::<@a + @˽`.
/// Every borrow type needs a region (`hir`'s `BORROW_NEEDS_REGION`).
struct BorrowRegionSlot {
    /// What the candidates replace: from the end of `&`/`mut` to the cursor
    /// (and over a `>` an editor already closed), from the type's `.`, or a
    /// join member's name.
    replace: TextRange,
    shape: SlotShape,
    regions: hir::BorrowRegions,
    /// Regions the signature's other parameters name.
    mentioned: Vec<String>,
}

/// Where in a borrow type a [`BorrowRegionSlot`] sits, which decides what
/// its candidates write.
enum SlotShape {
    /// After the type's `.`: the region heads (`&`, `&mut`) the typed text
    /// is a prefix of, each written with its whole turbofish, and `&raw`,
    /// which takes no region, when it is also a prefix of that.
    Head {
        heads: Vec<&'static str>,
        raw: Option<BorrowHead>,
    },
    /// Inside the turbofish: candidates are a whole `::<@b>`.
    Turbofish,
    /// A join member, with the regions the join already lists: candidates
    /// are a bare `@b`.
    Join(Vec<String>),
}

/// Detect a [`BorrowRegionSlot`] at `offset`, on the REAL tree: the typed
/// tail after the borrow's `&`/`mut` must be a prefix of `::<@name`, or
/// after a join's `+` a prefix of `@name`.
fn borrow_region_slot(
    real_root: &SyntaxNode,
    real_text: &str,
    offset: TextSize,
) -> Option<BorrowRegionSlot> {
    let bytes = real_text.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut start = usize::from(offset);
    while start > 0 && is_ident(bytes[start - 1]) {
        start -= 1;
    }
    let at = start > 0 && bytes[start - 1] == b'@';
    if at {
        start -= 1;
    } else {
        start = usize::from(offset);
    }

    let member_start = TextSize::new(start as u32);
    if let Some(slot) = join_member_slot(real_text, member_start, offset) {
        return Some(slot);
    }

    let angle = start > 0 && bytes[start - 1] == b'<';
    if angle {
        start -= 1;
    }
    let colons = bytes[..start]
        .iter()
        .rev()
        .take(2)
        .take_while(|&&b| b == b':')
        .count();
    if (at && !angle) || (angle && colons < 2) {
        return None;
    }
    start -= colons;
    let head = real_root
        .token_at_offset(TextSize::new(start as u32))
        .left_biased()?;
    if head.text_range().end() != TextSize::new(start as u32) {
        return None;
    }
    let borrow = ast::BorrowType::cast(head.parent()?)?;
    let head_end = borrow
        .mut_token()
        .or_else(|| borrow.amp_token())?
        .text_range()
        .end();
    if head_end != head.text_range().end() {
        return None;
    }
    let after = &real_text[usize::from(offset)..];
    // Past a typed `<`, a `>` right at the cursor is the turbofish's own.
    let closed = angle && after.starts_with('>');
    let end = offset + TextSize::new(u32::from(closed));
    let replace = TextRange::new(head_end, end);
    Some(borrow_region_slot_at(
        &borrow,
        replace,
        SlotShape::Turbofish,
    ))
}

/// The slot when the region being typed (from `member_start`) is one member
/// of a join. A lone `@` is no region token, so the question is put to a
/// copy with a whole region name spliced in, where the join parses.
fn join_member_slot(
    real_text: &str,
    member_start: TextSize,
    offset: TextSize,
) -> Option<BorrowRegionSlot> {
    // Only a `+` beside the member makes a join; anything else skips the
    // reparse.
    let before = real_text[..usize::from(member_start)].trim_end();
    let after = real_text[usize::from(offset)..]
        .trim_start_matches(|c: char| c.is_alphanumeric() || c == '_')
        .trim_start();
    if !before.ends_with('+') && !after.starts_with('+') {
        return None;
    }
    let marker = splice_marker_region(real_text, TextRange::new(member_start, offset), "", "")?;
    let region = ast::RegionArg::cast(marker.parent()?)?;
    let join: Vec<String> = region
        .regions()
        .filter(|token| token != &marker)
        .map(|token| token.text().to_owned())
        .collect();
    if join.is_empty() {
        return None;
    }
    let borrow = region
        .syntax()
        .ancestors()
        .find_map(ast::BorrowType::cast)?;
    let replace = TextRange::new(member_start, offset);
    Some(borrow_region_slot_at(
        &borrow,
        replace,
        SlotShape::Join(join),
    ))
}

/// The region token of a copy of `real_text` with `range` replaced by
/// `before`, a marker region and `after`: a slot the real tree does not
/// parse as a region is read off that copy.
fn splice_marker_region(
    real_text: &str,
    range: TextRange,
    before: &str,
    after: &str,
) -> Option<syntax::SyntaxToken> {
    let mut spliced = real_text[..usize::from(range.start())].to_owned();
    spliced.push_str(before);
    spliced.push('@');
    spliced.push_str(MARKER);
    spliced.push_str(after);
    spliced.push_str(&real_text[usize::from(range.end())..]);
    let root = syntax::parse(&spliced).syntax_node();
    root.token_at_offset(range.start() + TextSize::of(before))
        .find(|t| t.kind() == SyntaxKind::REGION_IDENT && t.text().contains(MARKER))
}

fn borrow_region_slot_at(
    borrow: &ast::BorrowType,
    replace: TextRange,
    shape: SlotShape,
) -> BorrowRegionSlot {
    let regions = hir::borrow_regions(borrow.syntax());
    let mut mentioned: Vec<String> = Vec::new();
    let params = regions
        .signature
        .iter()
        .flat_map(|(owner, _)| owner.children())
        .filter(|c| c.kind() == SyntaxKind::PARAM_LIST);
    for other in params
        .flat_map(|c| c.descendants())
        .filter_map(ast::BorrowType::cast)
        .filter(|other| other != borrow)
    {
        let names = other
            .generic_arg_list()
            .into_iter()
            .flat_map(|list| list.args())
            .filter_map(|arg| match arg {
                ast::GenericArg::RegionArg(region) => Some(region),
                _ => None,
            })
            .flat_map(|region| region.regions());
        for name in names {
            let name = name.text().to_owned();
            if !mentioned.contains(&name) {
                mentioned.push(name);
            }
        }
    }
    BorrowRegionSlot {
        replace,
        shape,
        regions,
        mentioned,
    }
}

/// A head a `.` can start.
#[derive(Clone, Copy)]
struct BorrowHead {
    text: &'static str,
    detail: &'static str,
    /// Whether its type form takes a region turbofish.
    takes_region: bool,
}

const BORROW_HEADS: [BorrowHead; 3] = [
    BorrowHead {
        text: "&",
        detail: "shared borrow",
        takes_region: true,
    },
    BorrowHead {
        text: "&mut",
        detail: "mutable borrow",
        takes_region: true,
    },
    BorrowHead {
        text: "&raw",
        detail: "raw pointer",
        takes_region: false,
    },
];

/// The candidates right after a `.`, where the typed text is a prefix of a
/// head in [`BORROW_HEADS`]. In an expression (`n.&m`) the heads are written
/// bare, since an operation never carries a region (G11); in a type each
/// region head is written with its whole turbofish.
fn borrow_head_items(
    db: &RootDatabase,
    file: SourceFile,
    real_root: &SyntaxNode,
    real_text: &str,
    offset: TextSize,
) -> Option<Vec<CompletionItem>> {
    let before = &real_text[..usize::from(offset)];
    let start = TextSize::new(before.rfind('.')? as u32 + 1);
    let typed = &before[usize::from(start)..];
    let heads: Vec<BorrowHead> = BORROW_HEADS
        .into_iter()
        .filter(|head| head.text.starts_with(typed))
        .collect();
    if heads.is_empty() {
        return None;
    }
    let replace = TextRange::new(start, offset);
    // A written `&` says on the real tree which it is.
    let in_expression = real_root
        .token_at_offset(start)
        .find(|t| t.kind() == SyntaxKind::AMP && t.text_range().start() == start)
        .and_then(|amp| amp.parent())
        .is_some_and(|parent| parent.kind() == SyntaxKind::BORROW_EXPR);
    if in_expression {
        let items = heads
            .into_iter()
            .map(|head| head_item(head.text, head.detail.to_owned(), replace))
            .collect();
        return Some(items);
    }
    let slot = borrow_type_head_slot(db, file, real_text, replace, &heads)?;
    Some(borrow_region_items(&slot))
}

/// The slot of a type's `.` head, found by parsing a copy with a complete
/// borrow written after the `.`, since `T.` alone is not a borrow type.
fn borrow_type_head_slot(
    db: &RootDatabase,
    file: SourceFile,
    real_text: &str,
    replace: TextRange,
    heads: &[BorrowHead],
) -> Option<BorrowRegionSlot> {
    let marker = splice_marker_region(real_text, replace, "&::<", ">")?;
    let borrow = marker
        .parent()?
        .ancestors()
        .find_map(ast::BorrowType::cast)?;
    if borrow.amp_token()?.text_range().start() != replace.start() {
        return None;
    }
    // A construction field's `:` with no value after it is undecided, and
    // its deciding name decides as in inference: `x: p.` naming a value is
    // the retired value spelling, which completes `p`'s fields.
    if let Some(name) = ast::RecordExprField::cast(borrow.syntax().parent()?)
        .and_then(|field| field.deciding_name())
        && hir::deciding_name_names_type(db, file, name.syntax().text_range()) != Some(true)
    {
        return None;
    }
    let raw = heads.iter().copied().find(|head| !head.takes_region);
    let heads = heads
        .iter()
        .filter(|head| head.takes_region)
        .map(|head| head.text)
        .collect();
    Some(borrow_region_slot_at(
        &borrow,
        replace,
        SlotShape::Head { heads, raw },
    ))
}

fn head_item(head: &str, detail: String, replace: TextRange) -> CompletionItem {
    completion_item_at_tier(
        head,
        CompletionItemKind::Keyword,
        Provenance::Keyword as u8,
        TYPE_TIER_NONE,
        Some(detail),
        replace,
    )
}

/// The candidates for a [`BorrowRegionSlot`]: each region in the form its
/// shape writes, and `&raw` where it is a head.
fn borrow_region_items(slot: &BorrowRegionSlot) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    // After `.&r`, only `&raw` fits: no region to look for.
    if !matches!(&slot.shape, SlotShape::Head { heads, .. } if heads.is_empty()) {
        for (name, tier, detail, edit) in region_candidates(slot) {
            let texts = match &slot.shape {
                SlotShape::Head { heads, .. } => heads
                    .iter()
                    .map(|head| format!("{head}::<{name}>"))
                    .collect(),
                SlotShape::Turbofish => vec![format!("::<{name}>")],
                SlotShape::Join(_) => vec![name],
            };
            for text in texts {
                let mut item = completion_item_at_tier(
                    text,
                    CompletionItemKind::Region,
                    tier,
                    TYPE_TIER_NONE,
                    Some(detail.clone()),
                    slot.replace,
                );
                item.additional_edits.extend(edit.clone());
                items.push(item);
            }
        }
    }
    if let SlotShape::Head { raw: Some(raw), .. } = slot.shape {
        let detail = format!("{}, which takes no region", raw.detail);
        items.push(head_item(raw.text, detail, slot.replace));
    }
    items
}

/// The regions a [`BorrowRegionSlot`] can name, each with its tier, detail
/// and any declaring edit, most likely first (P17). Where the region is
/// inferred, `@_` leads the declared regions. In a signature a fresh region
/// is offered too; a parameter ranks a region no other parameter names
/// first, a return type one a parameter names.
fn region_candidates(
    slot: &BorrowRegionSlot,
) -> Vec<(String, u8, String, Option<crate::TextEdit>)> {
    let joined: &[String] = match &slot.shape {
        SlotShape::Join(join) => join,
        _ => &[],
    };
    let declared = slot
        .regions
        .declared
        .iter()
        .filter(|name| !joined.contains(name));
    let Some((owner, in_return)) = &slot.regions.signature else {
        let mut candidates = Vec::new();
        if slot.regions.inferred && !matches!(slot.shape, SlotShape::Join(_)) {
            candidates.push((
                "@_".to_owned(),
                Provenance::Gold as u8,
                "infer the region".to_owned(),
                None,
            ));
        }
        candidates.extend(declared.map(|name| {
            (
                name.clone(),
                Provenance::Local as u8,
                format!("region declared in the binder `{name}`"),
                None,
            )
        }));
        return candidates;
    };
    let (unused_tier, fresh_tier, mentioned_tier) = if *in_return { (1, 2, 0) } else { (0, 1, 2) };
    let mut candidates: Vec<_> = declared
        .map(|name| {
            let tier = if slot.mentioned.contains(name) {
                mentioned_tier
            } else {
                unused_tier
            };
            (
                name.clone(),
                tier,
                format!("region declared in the binder `{name}`"),
                None,
            )
        })
        .collect();
    let fresh = ('a'..='z')
        .map(|c| format!("@{c}"))
        .find(|name| !slot.regions.declared.contains(name) && !slot.mentioned.contains(name));
    if let Some(fresh) = fresh
        && let Some(edit) = declare_region(owner, &fresh)
    {
        let detail = format!("new region, declared in the binder `{fresh}`");
        candidates.push((fresh, fresh_tier, detail, Some(edit)));
    }
    candidates
}

/// The edit declaring `region` in the binder of `owner` (a fn literal or fn
/// type): after its last region (regions come first, G10), at the front of
/// a binder with none, or a whole `::<@a>` after a `fn` with no binder.
fn declare_region(owner: &SyntaxNode, region: &str) -> Option<crate::TextEdit> {
    let list = ast::FnLiteral::cast(owner.clone())
        .and_then(|it| it.generic_param_list())
        .or_else(|| ast::FnType::cast(owner.clone()).and_then(|it| it.generic_param_list()));
    let Some(list) = list else {
        let fn_kw = owner
            .children_with_tokens()
            .find(|t| t.kind() == SyntaxKind::FN_KW)?;
        return Some(crate::TextEdit {
            range: TextRange::empty(fn_kw.text_range().end()),
            insert: format!("::<{region}>"),
        });
    };
    if let Some(last) = list
        .params()
        .filter(|param| matches!(param, ast::GenericParam::RegionParam(_)))
        .last()
    {
        return Some(crate::TextEdit {
            range: TextRange::empty(last.syntax().text_range().end()),
            insert: format!(", {region}"),
        });
    }
    let l_angle = list
        .syntax()
        .children_with_tokens()
        .find(|t| t.kind() == SyntaxKind::L_ANGLE)?;
    let separator = if list.params().next().is_some() {
        ", "
    } else {
        ""
    };
    Some(crate::TextEdit {
        range: TextRange::empty(l_angle.text_range().end()),
        insert: format!("{region}{separator}"),
    })
}

#[cfg(test)]
mod tests {
    use super::{ITEM_KEYWORDS, ITEM_SHAPES, TYPE_WITH_GROUP, snippet_plain};

    /// Each shape's plain spelling parses with no error, its label, snippet and
    /// filter share their leading keywords, and its snippet has exactly one `$0`.
    #[test]
    fn item_shapes_parse() {
        for (filter, label, _, snippet) in ITEM_SHAPES {
            let plain = snippet_plain(snippet);
            let parse = syntax::parse(&plain);
            let errors: Vec<_> = parse.errors().iter().map(|e| &e.message).collect();
            // The marker shapes leave the vouch to the user; the error asks for it.
            let expected: &[&str] = match filter.split(' ').next() {
                Some("extern") => {
                    &["declaring an `extern` item is a VOUCH: write `unsafe` before `extern`"]
                }
                Some("export") => {
                    &["declaring an `export` item is a VOUCH: write `unsafe` before `export`"]
                }
                _ => &[],
            };
            assert_eq!(errors, expected, "`{label}` writes `{plain}`");
            let keywords = |text: &'static str| -> Vec<&'static str> {
                text.split(' ')
                    .map(|word| word.split('(').next().unwrap_or(word))
                    .take_while(|word| syntax::SyntaxKind::from_keyword(word).is_some())
                    .collect()
            };
            let leading = keywords(label);
            assert!(!leading.is_empty(), "`{label}` starts with a keyword");
            assert_eq!(keywords(snippet), leading, "`{label}`: snippet");
            assert!(
                filter.split(' ').collect::<Vec<_>>().starts_with(&leading),
                "`{label}` is filtered on `{filter}`"
            );
            assert_eq!(snippet.matches("$0").count(), 1, "`{label}`: one `$0`");
            // The rest of a marker shape is cut at its `static`.
            if ["extern", "export"].contains(&leading[0]) {
                for text in [filter, label, snippet] {
                    assert_eq!(text.matches("static").count(), 1, "`{text}`: one `static`");
                }
            }
        }
    }

    /// The snippets are written with four-space levels, so they must be what a level is.
    #[test]
    fn snippets_indent_by_indent_unit() {
        assert_eq!(syntax::INDENT_UNIT, "    ");
    }

    /// The `type … with` shape writes the same group the `with` completion does.
    #[test]
    fn the_type_with_shape_writes_the_type_with_group() {
        let (_, _, _, snippet) = ITEM_SHAPES
            .iter()
            .find(|(filter, ..)| *filter == "type struct with")
            .expect("the `type … with` shape");
        // The group's stops follow the shape's own three, so shift them by 3 (highest first,
        // so `${1:` never becomes a `${4:` that a later step shifts again).
        let group = (1..=3)
            .rev()
            .fold(TYPE_WITH_GROUP.to_owned(), |group, stop| {
                group.replace(&format!("${{{stop}:"), &format!("${{{}:", stop + 3))
            });
        assert_eq!(
            *snippet,
            format!("type ${{1:Name}} = struct {{ ${{2:field}}: ${{3:Type}} }} {group};")
        );
    }

    #[test]
    fn snippet_plain_keeps_placeholder_text_and_drops_bare_stops() {
        assert_eq!(snippet_plain("f(${1:x}, $2) {$0}"), "f(x, ) {}");
    }

    /// Ask the PARSER whether `keyword` can open an item, instead of
    /// restating the grammar's item-head set here: at file scope, anything
    /// the grammar will not accept as an item head is rejected at offset 0
    /// with `expected an item`. A future item keyword therefore starts
    /// answering `true` on its own, with no edit to this test.
    fn opens_an_item(keyword: &str) -> bool {
        !syntax::parse(keyword)
            .errors()
            .iter()
            .any(|err| err.range.start() == 0.into() && err.message.starts_with("expected an item"))
    }

    #[test]
    fn item_keywords_match_the_grammar() {
        // Both directions: nothing the grammar accepts may be missing (the
        // drift that lost `trait`), and nothing we offer may be a keyword
        // the parser would reject on the spot. The two asserts show the
        // discriminator answers both ways, so the loop cannot pass against an
        // empty grammar and an empty list.
        assert!(opens_an_item("trait"), "`trait` opens an item");
        assert!(!opens_an_item("break"), "`break` does not open an item");
        // `unsafe` opens an item but is not offered there (see `ITEM_KEYWORDS`).
        assert!(opens_an_item("unsafe"), "`unsafe` opens an item");
        for (text, kind) in syntax::KEYWORDS {
            if *kind == syntax::SyntaxKind::UNSAFE_KW {
                assert!(
                    !ITEM_KEYWORDS.contains(kind),
                    "`unsafe` is not offered at item position"
                );
                continue;
            }
            assert_eq!(
                opens_an_item(text),
                ITEM_KEYWORDS.contains(kind),
                "`{text}`: the grammar and the item-position completion list disagree"
            );
        }
    }
}
