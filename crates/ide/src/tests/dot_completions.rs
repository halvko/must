//! Completions after a dot: fields, members and bound requirements.

use super::*;

/// The item is a call the checker refuses: sorted in the refused tier (P16).
fn is_refused(item: &crate::CompletionItem) -> bool {
    item.sort_text
        .starts_with(&crate::completions::TYPE_TIER_REFUSED.to_string())
}

const BORROWED_MEMBER_FIXTURE: &str = r#"
type Counter = struct { n: usize } with {
    impl Self {
        take = fn(s: Self) -> usize { s.n };
        get = fn::<@a>(s: Self.&::<@a>) -> usize { s.*.n };
        add = fn::<@a>(s: Self.&mut::<@a>, by: usize) -> () { s.*.n = s.*.n + by; };
    }
};
"#;

/// A `main` declaring `let mut c: Counter`, with `BODY` replaced by `body`.
fn borrowed_member_main(body: &str) -> String {
    const MAIN: &str = r#"
static main = fn () -> () {
    let mut c: Counter = Counter(struct { n = 1 });
    BODY
};
"#;
    format!("{BORROWED_MEMBER_FIXTURE}{}", MAIN.replace("BODY", body))
}

// ---- a bound is a completion source ------------------------------------

/// The owner's shape: a `Write`-bounded writer, borrowed exclusively.
const BOUND_FIXTURE_HEAD: &str = r#"
trait Write = requires {
    push: fn::<@r>(Self.&mut::<@r>, char) -> ();
};
"#;

/// Two bounds, both declaring `push`, DIFFERENT shapes — and only one of
/// them fits the exclusive borrow this receiver is.
const AMBIGUOUS_SHAPES_HEAD: &str = r#"
trait A = requires {
    push: fn::<@r>(Self.&mut::<@r>, char) -> ();
    grow: fn::<@r>(Self.&mut::<@r>) -> ();
};
trait B = requires { push: fn(Self, char) -> (); };
"#;

const ORD_FIXTURE: &str = r#"
type Cmp = enum { Less, Eq, Greater };
trait Ord = requires {
    ord: fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> Cmp;
} with {
    impl usize {
        ord = fn::<@a>(self: Self.&::<@a>, other: Self.&::<@a>) -> Cmp { Cmp::Eq };
    }
};
"#;

/// A `Point` method whose body needs `usize.&` from its `Point.&` parameter
/// `other` (`max` takes the other side by borrow); `RECEIVER` is replaced
/// by the argument to `max`.
const PROJECTION_FIXTURE: &str = r#"
type Point = struct { x: usize, y: usize } with {
    impl Self {
        manhattan_distance = fn::<@a>(other: Self.&::<@a>, self: Self.&::<@a>) -> usize {
            self.*.x.&.max(RECEIVER).*
        }
    }
};
type Cmp = enum { Greater, Eq, Less }
trait Ord = requires {
    max: fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> Self.&::<@a>;
} with {
    impl usize {
        max = fn::<@a>(other: Self.&::<@a>, self: Self.&::<@a>) -> Self.&::<@a> { self }
    }
}
"#;

/// `analysis`'s text of `file` once the completion labeled `label` at
/// `pos` is applied, with `argument` at its tab stop.
fn applied_text(
    analysis: &crate::Analysis,
    pos: FilePosition,
    label: &str,
    argument: &str,
) -> String {
    let items = analysis.completions(pos);
    let item = items
        .iter()
        .find(|c| c.label == label)
        .unwrap_or_else(|| panic!("no completion labeled {label:?}: {items:?}"));
    let insert = match &item.text_edit.insert {
        crate::InsertText::Plain(text) => text.clone(),
        crate::InsertText::Snippet { snippet, .. } => snippet.replace("$1", argument),
    };
    let mut written = analysis.file_text(pos.file).to_string();
    let range = item.text_edit.range;
    written.replace_range(
        usize::from(range.start())..usize::from(range.end()),
        &insert,
    );
    written
}

/// The text once the completion labeled `label` is applied, with
/// `argument` at its tab stop, and the errors that text checks with.
fn applied_errors(text: &str, label: &str, argument: &str) -> (String, Vec<String>) {
    let (analysis, _file, pos) = fixture(text);
    let written = applied_text(&analysis, pos, label, argument);
    let mut host = AnalysisHost::new();
    let written_file = host.create_file("test.must".to_owned(), written.clone());
    let errors = (host.snapshot().diagnostics(written_file).into_iter())
        .filter(|d| d.severity == crate::Severity::Error)
        .map(|d| d.message)
        .collect();
    (written, errors)
}

/// Applies the completion labeled `label`, with `argument` at its tab
/// stop, and asserts the written code checks without errors.
fn check_applied_checks_clean(text: &str, label: &str, argument: &str) {
    let (written, errors) = applied_errors(text, label, argument);
    assert!(
        errors.is_empty(),
        r#"{label:?} in
{written}
errors: {errors:?}"#
    );
}

/// Applies the dot row labeled `label` and asserts its refusal agrees with
/// the checker: the row sorts last exactly when the written code has an
/// error.
fn check_chain_refusal_matches_checker(text: &str, label: &str, refused: bool) {
    let (analysis, _file, pos) = fixture(text);
    let items = analysis.completions(pos);
    let item = items
        .iter()
        .find(|c| c.label == label)
        .unwrap_or_else(|| panic!("no completion labeled {label:?}: {items:?}"));
    let (written, errors) = applied_errors(text, label, "");
    assert_eq!(
        (is_refused(item), !errors.is_empty()),
        (refused, refused),
        r#"{label:?} in
{written}
errors: {errors:?}"#
    );
}

/// The analysis of a library of the fixture's files, and the position of
/// `$0` in its first file.
fn library_fixture(fixture_text: &str) -> (crate::Analysis, Vec<SourceFile>, FilePosition) {
    let mut db = base_db::RootDatabase::default();
    let files = base_db::fixture_files(fixture_text);
    let cursor = files[0].1.find("$0").unwrap_or(0);
    let files: Vec<_> = files
        .into_iter()
        .map(|(path, text)| (path, text.replace("$0", "")))
        .collect();
    let sources = base_db::new_library(&mut db, "", files);
    let pos = FilePosition {
        file: sources[0],
        offset: TextSize::new(cursor as u32),
    };
    (crate::Analysis::new(db), sources, pos)
}

/// Completion labels at `$0` in the fixture's first file, in a library of
/// the fixture's files.
fn library_completion_labels(fixture_text: &str) -> Vec<String> {
    let (analysis, _, pos) = library_fixture(fixture_text);
    analysis
        .completions(pos)
        .into_iter()
        .map(|c| c.label)
        .collect()
}

/// The errors in the fixture's first file once the completion labeled
/// `label` is applied there, with `argument` at its tab stop.
fn library_applied_errors(fixture_text: &str, label: &str, argument: &str) -> Vec<String> {
    let (analysis, _, pos) = library_fixture(fixture_text);
    let written = applied_text(&analysis, pos, label, argument);
    let mut fixture = String::new();
    for (k, (path, text)) in base_db::fixture_files(fixture_text).into_iter().enumerate() {
        let text = if k == 0 { written.clone() } else { text };
        fixture.push_str(&format!(
            r#"//- {path}
{text}
"#
        ));
    }
    let (analysis, sources, _) = library_fixture(&fixture);
    analysis
        .diagnostics(sources[0])
        .into_iter()
        .filter(|d| d.severity == crate::Severity::Error)
        .map(|d| d.message)
        .collect()
}

#[test]
fn dot_completions_offer_members_next_to_fields() {
    check_has_completion(
        &format!(
            "{MEMBER_FIXTURE_HEAD}static main = fn() -> usize {{ Counter(struct {{ n = 1 }}).$0 }};"
        ),
        "bump",
    );
    check_has_completion(
        &format!(
            "{MEMBER_FIXTURE_HEAD}static main = fn() -> usize {{ Counter(struct {{ n = 1 }}).$0 }};"
        ),
        "n",
    );
}

#[test]
fn dot_completions_on_a_borrow_receiver_follow_the_receiver_shape() {
    // Through a `&mut` receiver the dot offers both borrow members and not
    // the value one; through a shared receiver the exclusive one is offered
    // refused (P16). Fields come through a written `.*`, never bare:
    // projecting through a borrow would be auto-deref.
    const BORROW_FIXTURE: &str = r#"
type Counter = struct { n: usize } with {
    impl Self {
        get = fn(c: Self) -> usize { c.n };
        read = fn::<@r>(c: Self.&::<@r>) -> usize { c.*.n };
        bump = fn::<@r>(c: Self.&mut::<@r>) -> () { c.*.n = 1; };
    }
};
"#;
    let exclusive =
        format!("{BORROW_FIXTURE}static main = fn::<@a>(c: Counter.&mut::<@a>) -> () {{ c.$0 }};");
    check_has_completion(&exclusive, "read");
    check_has_completion(&exclusive, "bump");
    check_no_completion(&exclusive, "get");
    check_no_completion(&exclusive, "n");
    check_has_completion(&exclusive, "*.n");
    let shared =
        format!("{BORROW_FIXTURE}static main = fn::<@a>(c: Counter.&::<@a>) -> () {{ c.$0 }};");
    check_has_completion(&shared, "read");
    let (analysis, _file, pos) = fixture(&shared);
    let items = analysis.completions(pos);
    let bump = items.iter().find(|c| c.label == "bump");
    assert!(bump.is_some_and(is_refused), "`bump` is offered refused");
}

#[test]
fn dot_completions_on_an_owned_receiver_write_the_borrow_a_member_takes() {
    check_completion_applied(
        &borrowed_member_main("let v = c.$0;"),
        "get",
        expect_test::expect![[r#"
            let v = c.&.get();
            filter: .get
        "#]],
    );
    check_completion_applied(
        &borrowed_member_main("c.$0;"),
        "add",
        expect_test::expect![[r#"
            c.&mut.add($1);
            filter: .add
        "#]],
    );
}

#[test]
fn dot_completions_written_borrow_replaces_a_typed_prefix() {
    check_completion_applied(
        &borrowed_member_main("let v = c.ge$0;"),
        "get",
        expect_test::expect![[r#"
            let v = c.&.get();
            filter: .get
        "#]],
    );
    // The scrutinee of a brace-less `match` ends in a space.
    assert_eq!(
        completion_insert(&borrowed_member_main("match c.$0"), "get"),
        crate::InsertText::Plain(".&.get() ".to_owned()),
    );
}

#[test]
fn dot_completions_reach_a_value_self_member_as_written() {
    check_completion_applied(
        &borrowed_member_main("let v = c.$0;"),
        "take",
        expect_test::expect![[r#"
            let v = c.take();
            filter: take
        "#]],
    );
}

#[test]
fn dot_completions_rank_a_refused_mut_borrow_last() {
    const MAIN: &str = r#"
static k: Counter = Counter(struct { n = 1 });
static main = fn::<@a>(
    s: Counter.&::<@a>,
    m: Counter.&mut::<@a>,
    x: Counter.&raw,
) -> () {
    let c: Counter = Counter(struct { n = 1 });
    let mut d: Counter = Counter(struct { n = 1 });
    let p: struct { c: Counter } = struct { c = Counter(struct { n = 1 }) };
    let mut q: struct { c: Counter } = struct { c = Counter(struct { n = 1 }) };
    let mut t: Counter.&::<@a> = s;
    RECEIVER.$0;
};
"#;
    // Whether `add` (a `Self.&mut` member) sorts after `get` and `take`.
    let add_last = |receiver: &str| {
        let text = MAIN.replace("RECEIVER", receiver);
        let (analysis, _file, pos) = fixture(&format!("{BORROWED_MEMBER_FIXTURE}{text}"));
        let items = analysis.completions(pos);
        let sort_text = |label: &str| {
            items
                .iter()
                .find(|c| c.label == label)
                .unwrap_or_else(|| panic!("{label} is offered on {receiver}"))
                .sort_text
                .clone()
        };
        let add = sort_text("add");
        add > sort_text("get") && add > sort_text("take")
    };
    assert!(add_last("c"), "an immutable local");
    assert!(!add_last("d"), "a `mut` local");
    assert!(add_last("p.c"), "a field of an immutable local");
    assert!(!add_last("q.c"), "a field of a `mut` local");
    assert!(add_last("k"), "a `static`");
    assert!(add_last("s.*"), "through a shared borrow");
    assert!(
        add_last("t.*"),
        "through a shared borrow held by a `mut` local"
    );
    assert!(
        !add_last("m.*"),
        "through an exclusive borrow held by an immutable local"
    );
    assert!(add_last("x.*"), "through a raw pointer");
}

#[test]
fn dot_completions_on_a_borrow_receiver_offer_the_referents_fields_through_a_deref() {
    check_completions(
        r#"
static main = fn {
    let a = struct {a = 8, b = "11"}.&;
    a.$0
}
"#,
        expect_test::expect![[r#"
            *.a Field ({number})
            *.b Field (str)
        "#]],
    );
}

#[test]
fn dot_completions_deref_field_replaces_a_typed_prefix() {
    check_completion_applied(
        r#"
static main = fn::<@a>(p: struct { x: usize, y: usize }.&mut::<@a>) -> usize {
    p.y$0
};
"#,
        "*.y",
        expect_test::expect![[r#"
            p.*.y
            filter: y
        "#]],
    );
}

#[test]
fn dot_completions_deref_once_per_borrow_layer() {
    check_completion_applied(
        r#"
type Point = struct { x: usize };
static f = fn::<@a, @b>(p: Point.&::<@a>.&::<@b>) -> usize {
    p.$0
};
"#,
        "*.*.x",
        expect_test::expect![[r#"
            p.*.*.x
            filter: x
        "#]],
    );
}

#[test]
fn dot_completions_reach_members_behind_the_innermost_borrow() {
    const F: &str = r#"
static f = fn::<@a, @b>(c: Counter.&::<@a>.&::<@b>) -> usize {
    c.$0
};
"#;
    check_completion_applied(
        &format!("{BORROWED_MEMBER_FIXTURE}{F}"),
        "*.get",
        expect_test::expect![[r#"
            c.*.get()
            filter: get
        "#]],
    );
    check_has_completion(&format!("{BORROWED_MEMBER_FIXTURE}{F}"), "*.*.n");
    check_no_completion(&format!("{BORROWED_MEMBER_FIXTURE}{F}"), "*.take");
}

#[test]
fn dot_completions_refuse_a_mut_member_behind_a_shared_layer() {
    // `c.*` on a `Counter.&mut.&` reborrows through the shared layer, so
    // `*.add()` is offered, sorted last and marked refused.
    let text = format!(
        "{BORROWED_MEMBER_FIXTURE}{}",
        r#"
static f = fn::<@a, @b>(c: Counter.&mut::<@a>.&::<@b>) -> () { c.$0 };
"#
    );
    let (analysis, _file, pos) = fixture(&text);
    let items = analysis.completions(pos);
    let item = |label: &str| {
        items
            .iter()
            .find(|c| c.label == label)
            .unwrap_or_else(|| panic!("{label} is offered"))
    };
    assert!(!is_refused(item("*.get")));
    assert!(is_refused(item("*.add")));
    assert!(item("*.add").sort_text > item("*.get").sort_text);
}

#[test]
fn dot_completions_refuse_a_mut_member_on_a_place_read_through_a_shared_borrow() {
    // `s.*.c.*` reborrows through `s`'s shared layer, so `*.add()` is
    // refused although `c` is a `Counter.&mut`.
    let text = format!(
        "{BORROWED_MEMBER_FIXTURE}{}",
        r#"
static f = fn::<@a, @b>(s: struct { c: Counter.&mut::<@a> }.&::<@b>) -> () { s.*.c.$0 };
"#
    );
    let (analysis, _file, pos) = fixture(&text);
    let items = analysis.completions(pos);
    let item = |label: &str| {
        items
            .iter()
            .find(|c| c.label == label)
            .unwrap_or_else(|| panic!("{label} is offered"))
    };
    assert!(!is_refused(item("get")));
    assert!(is_refused(item("add")));
    assert!(item("add").sort_text > item("get").sort_text);
}

#[test]
fn dot_completions_offer_a_mut_member_on_a_place_read_through_exclusive_borrows() {
    let text = format!(
        "{BORROWED_MEMBER_FIXTURE}{}",
        r#"
static f = fn::<@a, @b>(s: struct { c: Counter.&mut::<@a> }.&mut::<@b>) -> () { s.*.c.$0 };
"#
    );
    let (analysis, _file, pos) = fixture(&text);
    let items = analysis.completions(pos);
    let add = items
        .iter()
        .find(|c| c.label == "add")
        .expect("add is offered");
    assert!(!is_refused(add));
}

#[test]
fn dot_completions_reach_bound_requirements_behind_the_innermost_borrow() {
    check_completions(
        &format!(
            "{BOUND_FIXTURE_HEAD}{}",
            r#"
static f = fn::<@a, @b, W: Write>(w: W.&mut::<@a>.&mut::<@b>) -> () { w.$0 };
"#
        ),
        expect_test::expect![[r#"
            *.push Function (fn(W.&mut::<@r>, char))
        "#]],
    );
}

#[test]
fn dot_completions_refuse_a_mut_bound_requirement_behind_a_shared_layer() {
    let (analysis, _file, pos) = fixture(&format!(
        "{BOUND_FIXTURE_HEAD}{}",
        r#"
static f = fn::<@a, @b, W: Write>(w: W.&mut::<@a>.&::<@b>) -> () { w.$0 };
"#
    ));
    let items = analysis.completions(pos);
    let push = items.iter().find(|c| c.label == "*.push");
    assert!(push.is_some_and(is_refused));
}

#[test]
fn dot_completions_offer_no_deref_fields_through_a_raw_pointer() {
    // TODO: halvko/must#181: a raw-pointer receiver offers no referent fields.
    check_no_completion(
        "static f = fn(p: struct { x: usize }.&raw) -> () { p.$0 };",
        "*.x",
    );
}

#[test]
fn dot_completions_on_a_borrow_receiver_write_no_borrow() {
    const F: &str = r#"
static f = fn::<@a>(c: Counter.&mut::<@a>) -> usize {
    c.$0
};
"#;
    check_completion_applied(
        &format!("{BORROWED_MEMBER_FIXTURE}{F}"),
        "get",
        expect_test::expect![[r#"
            c.get()
            filter: get
        "#]],
    );
}

#[test]
fn dot_completions_on_a_rigid_receiver_offer_its_bounds_requirements() {
    // `w.push(x)` has compiled since bound-directed resolution landed, and
    // `w.` offered nothing: the receiver is rigid, so it has no fields and
    // no impl to look in — its BOUNDS are the only thing that re-opens the
    // dot, and now they are read from the same enumeration resolution
    // picks from. Detail renders the requirement at the receiver's own
    // param (`Self` → `W`), its own binder as written — the shape the
    // trait's hover shows.
    check_completions(
        &format!(
            "{BOUND_FIXTURE_HEAD}\
             static fmt_usize = fn::<@a, W: Write>(w: W.&mut::<@a>, n: usize) -> () {{ w.$0 }};"
        ),
        expect_test::expect![[r#"
            push Function (fn(W.&mut::<@r>, char))
        "#]],
    );
}

#[test]
fn dot_completions_snippet_bound_requirement_call_with_params() {
    // A requirement is fn-shaped like a member, so accepting it inserts the
    // call, not the bare name — the same idiom `field_items` uses for an
    // inherent member. The receiver (`Self`) is not a written argument, so
    // it does not count toward the tab stops.
    assert_eq!(
        completion_insert(
            &format!(
                "{BOUND_FIXTURE_HEAD}\
                 static fmt_usize = fn::<@a, W: Write>(w: W.&mut::<@a>, n: usize) -> () {{ w.$0 }};"
            ),
            "push",
        ),
        crate::InsertText::Snippet {
            snippet: "push($1)".to_owned(),
            plain: "push()".to_owned(),
        }
    );
}

#[test]
fn dot_completions_snippet_bound_requirement_call_without_params() {
    // A NULLARY requirement (past its receiver) inserts a plain call, no
    // tab stop — pinned separately because the receiver-only arity is the
    // one a written-arity miscount would get wrong silently (a snippet
    // with an empty placeholder reads the same as this until a tab stop
    // is expected).
    assert_eq!(
        completion_insert(
            r#"
trait Show = requires { show: fn(Self) -> str; };
static f = fn::<T: Show>(t: T) -> str { t.$0 };
"#,
            "show",
        ),
        crate::InsertText::Plain("show()".to_owned())
    );
}

#[test]
fn a_bound_requirement_sorts_like_an_inherent_member() {
    // A requirement is rendered through the same [`Provenance::Item`] band
    // as an inherent member — not a band of its own — so a bound-directed
    // offer and a field or member candidate interleave by type match, not
    // by which mechanism produced them. Type tier `1`: called, `push`
    // returns the body's expected `()`.
    assert_eq!(
        completion_sort_text(
            &format!(
                "{BOUND_FIXTURE_HEAD}\
                 static fmt_usize = fn::<@a, W: Write>(w: W.&mut::<@a>, n: usize) -> () {{ w.$0 }};"
            ),
            "push",
        ),
        "1_20_push",
    );
}

#[test]
fn a_bound_receivers_offer_is_exactly_what_resolves() {
    // The pin on the one-home claim: the offered name is the name that
    // compiles, on the very same receiver. If the enumeration and the
    // resolver ever part company, one of these two halves fails.
    let source = format!(
        "{BOUND_FIXTURE_HEAD}\
         static fmt_usize = fn::<@a, W: Write>(w: W.&mut::<@a>, _n: usize) -> () {{ w.push('x') }};"
    );
    let (analysis, file, _) = fixture(&format!("{source}$0"));
    assert_eq!(analysis.diagnostics(file), Vec::new());
    check_has_completion(
        &format!(
            "{BOUND_FIXTURE_HEAD}\
             static fmt_usize = fn::<@a, W: Write>(w: W.&mut::<@a>, n: usize) -> () {{ w.$0 }};"
        ),
        "push",
    );
}

#[test]
fn multiple_bounds_union_their_requirements_on_the_dot() {
    // `T: A + B` offers both traits' requirements — the union, not the
    // first bound that answers. (The rendered order is the list's own
    // ranking, which sorts equally-ranked candidates by name; the
    // enumeration itself walks bound order then declaration order, the
    // same order resolution walks when it looks for a name.) The body
    // expects `()`, which no requirement returns, so the expectation
    // leaves the order to the names.
    check_completions(
        r#"
trait Show = requires { show: fn(Self) -> str; };
trait Size = requires { size: fn(Self) -> usize; len: fn(Self) -> usize; };
static f = fn::<T: Show + Size>(t: T) -> () { t.$0 };
"#,
        expect_test::expect![[r#"
            len Function (fn(T) -> usize)
            show Function (fn(T) -> str)
            size Function (fn(T) -> usize)
        "#]],
    );
}

#[test]
fn a_bare_dot_ranks_requirements_by_the_expectation() {
    // Before any name is typed, the body's expected `usize` puts the
    // requirements that return one first.
    check_completions(
        r#"
trait Show = requires { show: fn(Self) -> str; };
trait Size = requires { size: fn(Self) -> usize; len: fn(Self) -> usize; };
static f = fn::<T: Show + Size>(t: T) -> usize { t.$0 };
"#,
        expect_test::expect![[r#"
            len Function (fn(T) -> usize)
            size Function (fn(T) -> usize)
            show Function (fn(T) -> str)
        "#]],
    );
}

#[test]
fn a_requirement_without_the_dot_callable_shape_is_not_offered() {
    // G14 is structural: the receiver sits in the FIRST parameter. A
    // requirement whose `Self` is anywhere else (or nowhere) is callable
    // only by its qualified spelling, so the dot does not offer it — the
    // same test `member_takes_receiver` admits calls by.
    check_completions(
        r#"
trait Mk = requires {
    make: fn(usize) -> Self;
    last: fn(usize, Self) -> usize;
    take: fn(Self, usize) -> usize;
};
static f = fn::<T: Mk>(t: T) -> usize { t.$0 };
"#,
        expect_test::expect![[r#"
            take Function (fn(T, usize) -> usize)
        "#]],
    );
}

#[test]
fn the_receiver_shape_decides_the_bounds_offer() {
    // One table for offers and calls alike. An OWNED receiver reaches a
    // `Self.&mut` requirement through a written `.&mut.` (the edit writes
    // it), a SHARED borrow is offered an exclusive one refused (P16), and
    // an exclusive borrow takes both — `dot_reach`, read through the
    // completion list.
    let owned = format!("{BOUND_FIXTURE_HEAD}static f = fn::<W: Write>(w: W) -> () {{ w.$0 }};");
    check_completion_applied(
        &owned,
        "push",
        expect_test::expect![[r#"
            static f = fn::<W: Write>(w: W) -> () { w.&mut.push($1) };
            filter: .push
        "#]],
    );
    let shared = format!(
        "{BOUND_FIXTURE_HEAD}\
         static f = fn::<@a, W: Write>(w: W.&::<@a>) -> () {{ w.$0 }};"
    );
    let (analysis, _file, pos) = fixture(&shared);
    let items = analysis.completions(pos);
    let push = items.iter().find(|c| c.label == "push");
    assert!(push.is_some_and(is_refused), "`push` is offered refused");
    // A value-`Self` requirement is the mirror: the owned receiver takes
    // it, and the borrowed one does not (that would be auto-deref).
    let by_value = r#"
trait Show = requires { show: fn(Self) -> str; };
static f = fn::<S: Show>(s: S) -> str { s.$0 };
"#;
    check_has_completion(by_value, "show");
    check_no_completion(
        r#"
trait Show = requires { show: fn(Self) -> str; };
static f = fn::<@a, S: Show>(s: S.&::<@a>) -> str { s.$0 };
"#,
        "show",
    );
}

#[test]
fn the_forget_capability_bound_contributes_nothing_to_the_dot() {
    // `forget` is a CAPABILITY, not a trait: it has no members, resolves
    // to no dictionary, and never enters the bound list at all. The dot of
    // a `T: forget` param is therefore empty — cleanly, with no candidate
    // and no complaint.
    check_completions(
        "static f = fn::<T: forget>(t: T) -> () { t.$0 };",
        expect_test::expect![[r#""#]],
    );
    // And a capability written NEXT to a trait leaves the trait's
    // requirements exactly as they were.
    check_completions(
        r#"
trait Show = requires { show: fn(Self) -> str; };
static f = fn::<T: Show + forget>(t: T) -> str { t.$0 };
"#,
        expect_test::expect![[r#"
            show Function (fn(T) -> str)
        "#]],
    );
}

#[test]
fn an_unbounded_rigid_receiver_offers_nothing() {
    // Nothing is assumed of a parameter that writes no bound: it has no
    // fields, no impl and no requirements, and the dot says so by offering
    // nothing rather than guessing at some type's members.
    check_completions(
        "static f = fn::<T>(t: T) -> T { t.$0 };",
        expect_test::expect![[r#""#]],
    );
}

#[test]
fn an_unresolvable_bound_offers_nothing() {
    // `Nope` names nothing: the bound's own declaration carries that
    // diagnostic, and the enumeration contributes no candidate for it —
    // no panic, no guess.
    check_completions(
        "static f = fn::<T: Nope>(t: T) -> () { t.$0 };",
        expect_test::expect![[r#""#]],
    );
}

#[test]
fn a_bound_naming_a_non_trait_offers_nothing() {
    // `usize` resolves to something, but not to a trait: `bound_trait`
    // rejects it the same way a call site's bound resolution does, so it
    // contributes no candidate either.
    check_completions(
        "static f = fn::<T: usize>(t: T) -> () { t.$0 };",
        expect_test::expect![[r#""#]],
    );
}

#[test]
fn a_requirement_without_a_full_signature_is_not_offered() {
    // `n`'s first parameter is a hole, so its signature isn't
    // fully written — the trait declaration carries that diagnostic, and
    // `lower_requirement_sig` returns `None` for it. `Self` is deliberately
    // placed in `n`'s SECOND parameter (not dropped) so this isolates the
    // `sig: None` path from `dot_callable`'s shape refusal: if `n` were
    // offered because it merely lacked a `Self` parameter, this fixture
    // would still catch it. The dot offers `m` (fully written) and skips
    // `n` rather than guessing at its shape.
    check_completions(
        r#"
trait D = requires {
    m: fn(Self) -> usize;
    n: fn(Self, _) -> usize;
};
static f = fn::<T: D>(t: T) -> () { t.$0 };
"#,
        expect_test::expect![[r#"
            m Function (fn(T) -> usize)
        "#]],
    );
}

#[test]
fn a_name_two_bounds_carry_writes_its_escape() {
    // A bound member call is decided by NAME before G14 is asked, so
    // `t.push(c)` is ambiguous even though only `A::push` fits the
    // receiver's shape. That row writes its G13 escape; `B::push` takes
    // `Self` by value, which `t` can't give. `grow`, which only `A`
    // declares, is offered as usual.
    let source = [
        AMBIGUOUS_SHAPES_HEAD,
        r#"
static f = fn::<@a, T: A + B>(t: T.&mut::<@a>) -> () { let y = t.$0; };
"#,
    ]
    .concat();
    check_no_completion(&source, "push");
    check_no_completion(&source, "B::push");
    check_has_completion(&source, "grow");
    check_completion_applied(
        &source,
        "A::push",
        expect_test::expect![[r#"
            static f = fn::<@a, T: A + B>(t: T.&mut::<@a>) -> () { let y = A::push(t, $1); };
            filter: t.push
        "#]],
    );
    check_applied_checks_clean(&source, "A::push", "'c'");
}

#[test]
fn the_ambiguity_diagnostic_names_both_traits() {
    // P15: ambiguity is name-only, and the diagnostic names both traits
    // with the escapes completion writes for them.
    let (analysis, file, _) = fixture(
        &[
            AMBIGUOUS_SHAPES_HEAD,
            r#"
static f = fn::<@a, T: A + B>(t: T.&mut::<@a>) -> () { t.push('x') };$0
"#,
        ]
        .concat(),
    );
    let message = analysis
        .diagnostics(file)
        .into_iter()
        .map(|d| d.message)
        .find(|m| m.contains("is ambiguous"))
        .expect("the collision must be diagnosed");
    assert!(
        message.contains("`A`'s member (`A::push(value)`)")
            && message.contains("`B`'s member (`B::push(value)`)"),
        "the hint must name both traits and their spellings: {message}"
    );
}

#[test]
fn two_bounds_of_the_same_shape_offer_one_escape_each() {
    // With the shapes IDENTICAL the dot-call is just as ambiguous: each
    // trait gets one escape row, and no bare `push` row resolves to nothing.
    let (analysis, _file, pos) = fixture(
        r#"
trait A = requires { push: fn(Self, char) -> (); };
trait B = requires { push: fn(Self, char) -> (); };
static f = fn::<T: A + B>(t: T) -> () { t.$0 };
"#,
    );
    let mut labels: Vec<_> = analysis
        .completions(pos)
        .into_iter()
        .map(|item| item.label)
        .filter(|label| label.ends_with("push"))
        .collect();
    labels.sort();
    assert_eq!(labels, ["A::push", "B::push"]);
}

#[test]
fn a_nested_body_is_still_offered_its_enclosing_bounds() {
    // A bound-directed call here is refused — "cannot use the enclosing
    // bounds YET (it would have to capture the dictionary)" — but that
    // wall is a RESERVATION and a body-lowering fact (`in_nested_body`),
    // not a fact about what the bound declares, so the item-tree-driven
    // offers query does not re-derive it. The refusal explains itself at
    // the call, and the day the wall lifts these offers are already
    // correct.
    check_has_completion(
        r#"
trait Show = requires { show: fn(Self) -> str; };
static f = fn::<T: Show>(t: T) -> str {
    let g = fn(x: T) -> str { x.$0 };
    g(t)
};
"#,
        "show",
    );
}

#[test]
fn dot_completions_offer_trait_impl_members_inside_the_impl() {
    // The trait's own chain implements it for `usize`, so a `usize.&`
    // receiver in a sibling member's body reaches `ord` through that impl.
    check_completion_applied(
        r#"
type Cmp = enum { Less, Eq, Greater };
trait Ord = requires {
    ord: fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> Cmp;
    min: fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> Self.&::<@a>;
} with {
    impl usize {
        ord = fn::<@a>(self: Self.&::<@a>, other: Self.&::<@a>) -> Cmp { Cmp::Eq };
        min = fn::<@a>(self: Self.&::<@a>, other: Self.&::<@a>) -> Self.&::<@a> {
            match self.$0
        };
    }
};
"#,
        "ord",
        expect_test::expect![[r#"
            match self.ord($1)
            filter: ord
        "#]],
    );
}

#[test]
fn dot_completions_offer_trait_impl_members_on_builtin_receivers() {
    check_completions(
        &format!(
            "{ORD_FIXTURE}{}",
            r#"
static g = fn::<@a>(x: usize.&::<@a>) -> () { let y = x.$0; };
"#
        ),
        expect_test::expect![[r#"
            ord Function (fn(usize.&::<@a>, usize.&::<@a>) -> Cmp)
        "#]],
    );
    // An owned receiver reaches the borrow-taking member through a written
    // borrow.
    check_completion_applied(
        &format!(
            "{ORD_FIXTURE}{}",
            r#"
static g = fn (x: usize) -> () { let y = x.$0; };
"#
        ),
        "ord",
        expect_test::expect![[r#"
            static g = fn (x: usize) -> () { let y = x.&.ord($1); };
            filter: .ord
        "#]],
    );
}

#[test]
fn dot_completions_name_a_type_side_trait_member_by_its_requirement() {
    // `impl Ord` in a type's chain names its members `Ord::ord`; the dot
    // reaches them as `ord`, through the trait, not as inherent members.
    check_completions(
        r#"
type Cmp = enum { Less, Eq, Greater };
trait Ord = requires {
    ord: fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> Cmp;
};
type P = struct { n: usize } with {
    impl Ord {
        ord = fn::<@a>(s: Self.&::<@a>, o: Self.&::<@a>) -> Cmp { Cmp::Eq };
    }
};
static g = fn::<@a>(x: P.&::<@a>) -> () { let y = x.$0; };
"#,
        expect_test::expect![[r#"
            *.n Field (usize)
            ord Function (fn(P.&::<@a>, P.&::<@a>) -> Cmp)
        "#]],
    );
}

#[test]
fn dot_completions_write_the_escape_for_a_name_two_impls_carry() {
    // `x.ord(y)` is ambiguous between `Ord` and `Ord2`, so each row writes
    // its escape.
    let text = format!(
        "{ORD_FIXTURE}{}",
        r#"
trait Ord2 = requires {
    ord: fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> Cmp;
    other: fn::<@a>(Self.&::<@a>) -> ();
} with {
    impl usize {
        ord = fn::<@a>(b: Self.&::<@a>, a: Self.&::<@a>) -> Cmp { Cmp::Eq };
        other = fn::<@a>(a: Self.&::<@a>) -> () { () };
    }
};
static g = fn::<@a>(x: usize.&::<@a>) -> () { let y = x.$0; };
"#
    );
    check_no_completion(&text, "ord");
    check_has_completion(&text, "other");
    check_applied_checks_clean(&text, "Ord::ord", "x");
    check_applied_checks_clean(&text, "Ord2::ord", "x");
}

#[test]
fn dot_completions_borrow_a_field_through_the_receiver_when_a_borrow_is_expected() {
    check_completions(
        &PROJECTION_FIXTURE.replace("RECEIVER", "other.$0"),
        expect_test::expect![[r#"
            *.x.& Field (usize.&)
            *.y.& Field (usize.&)
            *.x Field (usize)
            *.y Field (usize)
            manhattan_distance Function (fn(Point.&::<@a>, Point.&::<@a>) -> usize)
        "#]],
    );
}

#[test]
fn dot_completions_write_a_field_borrow_chain() {
    check_completion_applied(
        &PROJECTION_FIXTURE.replace("RECEIVER", "other.$0"),
        "*.x.&",
        expect_test::expect![[r#"
            self.*.x.&.max(other.*.x.&).*
            filter: x
        "#]],
    );
}

#[test]
fn dot_completions_borrow_a_field_chain_replaces_a_typed_prefix() {
    check_completion_applied(
        &PROJECTION_FIXTURE.replace("RECEIVER", "other.x$0"),
        "*.x.&",
        expect_test::expect![[r#"
            self.*.x.&.max(other.*.x.&).*
            filter: x
        "#]],
    );
}

#[test]
fn dot_completions_rank_fields_by_the_expectation_at_a_bare_dot() {
    check_completions(
        r#"
type Point = struct { x: usize, y: str };
static f = fn::<@a>(p: Point.&::<@a>) -> str {
    p.$0
};
"#,
        expect_test::expect![[r#"
            *.y Field (str)
            *.x Field (usize)
        "#]],
    );
}

#[test]
fn dot_completions_borrow_an_owned_receiver_when_a_borrow_of_it_is_expected() {
    check_completion_applied(
        r#"
static g = fn::<@a>(n: usize.&::<@a>) -> usize { n.* };
static f = fn (n: usize) -> usize { g(n.$0) };
"#,
        "&",
        expect_test::expect![[r#"
            static f = fn (n: usize) -> usize { g(n.&) };
            filter: .&
        "#]],
    );
}

#[test]
fn dot_completions_borrow_a_field_of_an_owned_receiver() {
    check_completion_applied(
        r#"
type Point = struct { x: usize, y: usize };
static g = fn::<@a>(n: usize.&::<@a>) -> usize { n.* };
static f = fn (p: Point) -> usize { g(p.$0) };
"#,
        "x.&",
        expect_test::expect![[r#"
            static f = fn (p: Point) -> usize { g(p.x.&) };
            filter: x
        "#]],
    );
}

#[test]
fn dot_completions_deref_to_the_expected_referent() {
    check_completion_applied(
        r#"
static f = fn::<@a, @b>(n: usize.&::<@a>.&::<@b>) -> usize {
    n.$0
};
"#,
        "*.*",
        expect_test::expect![[r#"
            n.*.*
            filter: *.*
        "#]],
    );
}

#[test]
fn dot_completions_refuse_reading_a_value_that_cannot_be_copied_out() {
    const TEXT: &str = r#"
type Lin = struct { n: usize } only move;
static f = fn::<@a>(l: T.&::<@a>) -> T { l.$0 };
"#;
    check_chain_refusal_matches_checker(&TEXT.replace("T", "Lin"), "*", true);
    check_chain_refusal_matches_checker(
        &TEXT.replace("T.", "usize.").replace("-> T", "-> usize"),
        "*",
        false,
    );
}

#[test]
fn dot_completions_refuse_reading_a_field_that_cannot_be_copied_out() {
    // A field read through a borrow is the same read as `l.*`.
    const TEXT: &str = r#"
type Lin = struct { n: usize } only move;
static f = fn::<@a>(p: struct { l: T }.&::<@a>) -> T { p.$0 };
"#;
    check_chain_refusal_matches_checker(&TEXT.replace("T", "Lin"), "*.l", true);
    check_chain_refusal_matches_checker(&TEXT.replace("T", "usize"), "*.l", false);
}

#[test]
fn dot_completions_leave_a_field_read_that_misses_the_expectation_unjudged() {
    // Here `*.l` is a place to continue from (`p.*.l.n`), not a value
    // copied out, so it sorts as a field, not as refused.
    const TEXT: &str = r#"
type Lin = struct { n: usize } only move;
static f = fn::<@a>(p: struct { l: Lin }.&::<@a>) -> WANT { p.$0 };
"#;
    assert!(completion_sort_text(&TEXT.replace("WANT", "usize"), "*.l").starts_with("2_"));
    assert!(completion_sort_text(&TEXT.replace("WANT", "()"), "*.l").starts_with("2_"));
}

#[test]
fn dot_completions_rank_a_fn_field_by_its_result() {
    // Not a chain that reaches `usize`, but calling it would, like any
    // `fn` candidate.
    let text = "static f = fn::<@a>(p: struct { g: fn() -> usize }.&::<@a>) -> usize { p.$0 };";
    assert!(completion_sort_text(text, "*.g").starts_with("1_"));
}

#[test]
fn dot_completions_refuse_a_mut_field_borrow_through_a_shared_borrow() {
    const TEXT: &str = r#"
type Point = struct { x: usize };
static g = fn::<@a>(n: usize.WANT::<@a>) -> () { () };
static f = fn::<@a>(p: Point.BORROW::<@a>) -> () { g(p.$0) };
"#;
    let case = |want: &str, borrow: &str| TEXT.replace("WANT", want).replace("BORROW", borrow);
    check_chain_refusal_matches_checker(&case("&mut", "&"), "*.x.&mut", true);
    check_chain_refusal_matches_checker(&case("&mut", "&mut"), "*.x.&mut", false);
    check_chain_refusal_matches_checker(&case("&", "&"), "*.x.&", false);
}

#[test]
fn dot_completions_refuse_a_mut_read_out_through_a_shared_layer() {
    const TEXT: &str = r#"
static g = fn::<@a>(n: usize.&mut::<@a>) -> () { () };
static f = fn::<@a, @b>(n: usize.&mut::<@a>.BORROW::<@b>) -> () { g(n.$0) };
"#;
    check_chain_refusal_matches_checker(&TEXT.replace("BORROW", "&"), "*", true);
    check_chain_refusal_matches_checker(&TEXT.replace("BORROW", "&mut"), "*", false);
}

#[test]
fn dot_completions_refuse_a_mut_read_out_under_a_shared_inner_layer() {
    // Two layers read through: the `&mut` outside does not make up for the
    // shared one inside.
    check_chain_refusal_matches_checker(
        r#"
static g = fn::<@a>(n: usize.&mut::<@a>) -> () { () };
static f = fn::<@a, @b, @c>(n: usize.&mut::<@a>.&::<@b>.&mut::<@c>) -> () { g(n.$0) };
"#,
        "*.*",
        true,
    );
}

#[test]
fn dot_completions_read_a_mut_out_where_a_shared_borrow_is_expected() {
    // The position degrades the `&mut` read out to a `&` (M07), so `*`
    // meets the expectation, one tier below an exact match.
    const TEXT: &str = r#"
static g = fn::<@a>(n: usize.&::<@a>) -> () { () };
static f = fn::<@a, @b>(n: usize.&mut::<@a>.&mut::<@b>) -> () { g(n.$0) };
"#;
    check_chain_refusal_matches_checker(TEXT, "*", false);
    assert!(completion_sort_text(TEXT, "*").starts_with("1_"));
}

#[test]
fn dot_completions_refuse_a_mut_read_out_that_cannot_outlive_its_layers() {
    // Reading the `&mut` out reborrows it through `@b`, degraded to a `&`
    // or not, and only `@b: @a` says that lives as long as `@a`.
    const TEXT: &str = r#"
static f = fn::<BINDER>(
    m: usize.&mut::<@a>.&mut::<@b>,
    p: struct { r: usize.&mut::<@a> }.&mut::<@b>,
) -> usize.WANT::<@a> {
    RECEIVER.$0
};
"#;
    for want in ["&mut", "&"] {
        for (receiver, label) in [("m", "*"), ("p", "*.r"), ("p.*", "r")] {
            let case = |binder: &str| {
                (TEXT.replace("BINDER", binder).replace("WANT", want)).replace("RECEIVER", receiver)
            };
            check_chain_refusal_matches_checker(&case("@a, @b"), label, true);
            check_chain_refusal_matches_checker(&case("@a, @b: @a"), label, false);
        }
    }
}

#[test]
fn dot_completions_bound_a_loan_only_up_to_the_first_shared_layer() {
    // The borrow under a `.&` is copied out for the `.&`'s whole region, so
    // only `@c: @a` matters; `@b` beyond it bounds nothing (M07).
    const TEXT: &str = r#"
static f = fn::<@a, @b, @c: @a>(PARAM) -> usize.&::<@a> { RECEIVER.$0 };
"#;
    for (param, receiver, label) in [
        ("p: struct { x: usize }.&::<@c>.&mut::<@b>", "p", "*.*.x.&"),
        ("p: struct { x: usize }.&::<@c>.&mut::<@b>", "p.*", "*.x.&"),
        ("p: usize.&mut::<@a>.&::<@c>.&mut::<@b>", "p", "*.*"),
    ] {
        let text = TEXT.replace("PARAM", param).replace("RECEIVER", receiver);
        check_chain_refusal_matches_checker(&text, label, false);
    }
}

#[test]
fn dot_completions_judge_a_read_through_the_derefs_the_receiver_wrote() {
    // `p.*.$0` writes the same `p.*.l` as `p.$0` choosing `*.l`, so it gets
    // the same verdict.
    check_chain_refusal_matches_checker(
        r#"
type Lin = struct { n: usize } only move;
static f = fn::<@a>(p: struct { l: Lin }.&::<@a>) -> Lin { p.*.$0 };
"#,
        "l",
        true,
    );
    const MUT: &str = r#"
static g = fn::<@a>(n: usize.&mut::<@a>) -> () { () };
static f = fn::<@a, @b>(p: struct { c: usize.&mut::<@a> }.BORROW::<@b>) -> () { g(p.*.$0) };
"#;
    check_chain_refusal_matches_checker(&MUT.replace("BORROW", "&"), "c", true);
    check_chain_refusal_matches_checker(&MUT.replace("BORROW", "&mut"), "c", false);
}

#[test]
fn dot_completions_refuse_a_shared_borrow_read_out_for_a_longer_region() {
    // Copying a `&` out keeps its own region, `@c`, which only `@c: @a`
    // says lives as long as `@a`.
    const TEXT: &str = r#"
static f = fn::<BINDER>(p: struct { r: usize.&::<@c> }) -> usize.&::<@a> { p.$0 };
"#;
    check_chain_refusal_matches_checker(&TEXT.replace("BINDER", "@a, @c"), "r", true);
    check_chain_refusal_matches_checker(&TEXT.replace("BINDER", "@a, @c: @a"), "r", false);
}

#[test]
fn dot_completions_refuse_a_value_whose_inner_region_differs() {
    // `@c: @a` alone doesn't make the inner `@c` the position's `@a`.
    const COPY: &str = r#"
static f = fn::<@a, @b, @c: @a>(
    p: struct { s: struct { r: usize.&::<INNER> } }.&::<@b>,
) -> struct { r: usize.&::<@a> } {
    p.$0
};
"#;
    check_chain_refusal_matches_checker(&COPY.replace("INNER", "@c"), "*.s", true);
    check_chain_refusal_matches_checker(&COPY.replace("INNER", "@a"), "*.s", false);
    // Below a borrow read out.
    const READ: &str = r#"
static f = fn::<@a, @b, @c: @a>(
    p: struct { r: usize.&::<INNER>.&::<@b> },
) -> usize.&::<@a>.&::<@b> {
    p.$0
};
"#;
    check_chain_refusal_matches_checker(&READ.replace("INNER", "@c"), "r", true);
    check_chain_refusal_matches_checker(&READ.replace("INNER", "@a"), "r", false);
    // Inside a generic argument and an array.
    const HELD: &str = r#"
type Opt = enum::<T> { Some(T), None };
static f = fn::<@a, @b, @c: @a>(p: struct { s: HOLDER }.&::<@b>) -> WANTED {
    p.$0
};
"#;
    for (holder, wanted) in [
        ("Opt::<usize.&::<INNER>>", "Opt::<usize.&::<@a>>"),
        ("[usize.&::<INNER>; 2]", "[usize.&::<@a>; 2]"),
    ] {
        let text = HELD.replace("HOLDER", holder).replace("WANTED", wanted);
        check_chain_refusal_matches_checker(&text.replace("INNER", "@c"), "*.s", true);
        check_chain_refusal_matches_checker(&text.replace("INNER", "@a"), "*.s", false);
    }
    // In the place a new borrow takes.
    const BORROW: &str = r#"
static f = fn::<@a, @b: @a, @c: @a>(
    p: struct { s: struct { r: usize.&::<INNER> } }.&::<@b>,
) -> struct { r: usize.&::<@a> }.&::<@a> {
    p.$0
};
"#;
    check_chain_refusal_matches_checker(&BORROW.replace("INNER", "@c"), "*.s.&", true);
    check_chain_refusal_matches_checker(&BORROW.replace("INNER", "@a"), "*.s.&", false);
}

#[test]
fn dot_completions_refuse_a_borrow_minted_through_a_raw_pointer() {
    const TEXT: &str = r#"
static g = fn::<@a>(n: WANT.&::<@a>) -> () { () };
static f = fn (r: struct { x: usize }.&raw) -> () { unsafe { g(r.*.$0) } };
"#;
    check_chain_refusal_matches_checker(&TEXT.replace("WANT", "usize"), "x.&", true);
    check_chain_refusal_matches_checker(&TEXT.replace("WANT", "struct { x: usize }"), "&", true);
}

#[test]
fn dot_completions_judge_a_loan_through_a_borrow_behind_a_raw_pointer() {
    // The loan is bounded by `@b`, the borrow between the raw pointer and
    // `x`.
    const TEXT: &str = r#"
static f = fn::<BINDER>(p: struct { x: usize }.&mut::<@b>.&raw) -> usize.&::<@a> {
    unsafe { p.*.$0 }
};
"#;
    check_chain_refusal_matches_checker(&TEXT.replace("BINDER", "@a, @b"), "*.x.&", true);
    check_chain_refusal_matches_checker(&TEXT.replace("BINDER", "@a, @b: @a"), "*.x.&", false);
}

#[test]
fn dot_completions_deref_a_field_that_holds_a_borrow() {
    check_completion_applied(
        r#"
static f = fn::<@a, @b>(p: struct { r: usize.&::<@a> }.&::<@b>) -> usize { p.$0 };
"#,
        "*.r.*",
        expect_test::expect![[r#"
            static f = fn::<@a, @b>(p: struct { r: usize.&::<@a> }.&::<@b>) -> usize { p.*.r.* };
            filter: r
        "#]],
    );
}

#[test]
fn dot_completions_refuse_a_borrow_that_cannot_live_as_long_as_the_signature_asks() {
    // A tail of `usize.&::<@a>` borrows for the caller's `@a`: a borrow of
    // a parameter can't, nor one through `@b`, which the signature doesn't
    // say outlives `@a`.
    check_chain_refusal_matches_checker(
        "static f = fn::<@a>(n: usize) -> usize.&::<@a> { n.$0 };",
        "&",
        true,
    );
    check_chain_refusal_matches_checker(
        r#"
type Point = struct { x: usize };
static f = fn::<@a>(p: Point) -> usize.&::<@a> { p.$0 };
"#,
        "x.&",
        true,
    );
    const THROUGH: &str = r#"
type Point = struct { x: usize };
static f = fn::<BINDER>(p: Point.&::<@b>) -> usize.&::<@a> { p.$0 };
"#;
    check_chain_refusal_matches_checker(&THROUGH.replace("BINDER", "@a, @b"), "*.x.&", true);
    check_chain_refusal_matches_checker(&THROUGH.replace("BINDER", "@a, @b: @a"), "*.x.&", false);
}

#[test]
fn dot_completions_offer_no_chain_without_an_expectation() {
    check_completions(
        r#"
type Point = struct { x: usize };
static f = fn::<@a>(p: Point.&::<@a>) -> () {
    p.$0;
};
"#,
        expect_test::expect![[r#"
            *.x Field (usize)
        "#]],
    );
}

#[test]
fn dot_completions_judge_a_shared_name_per_spelling() {
    // On an owned `x`, `x.ord()` resolves to `Ord2` (value `Self`) and
    // `x.&.ord()` to `Ord` (borrowed `Self`): each spelling has one carrier,
    // so both are offered.
    let text = format!(
        "{ORD_FIXTURE}{}",
        r#"
trait Ord2 = requires {
    ord: fn(Self, Self) -> Cmp;
} with {
    impl usize {
        ord = fn(b: Self, a: Self) -> Cmp { Cmp::Eq };
    }
};
static g = fn (x: usize) -> () { let y = x.$0; };
"#
    );
    check_completions_applied(
        &text,
        expect_test::expect![[r#"
            fn(usize.&::<@a>, usize.&::<@a>) -> Cmp: static g = fn (x: usize) -> () { let y = x.&.ord($1); };
            fn(usize, usize) -> Cmp: static g = fn (x: usize) -> () { let y = x.ord($1); };
            fn(usize) -> T: static g = fn (x: usize) -> () { let y = x.into(); };
            fn(usize) -> Result::<T, OutOfRange>: static g = fn (x: usize) -> () { let y = x.try_into(); };
        "#]],
    );
}

#[test]
fn dot_completions_offer_a_name_only_one_member_takes_from_the_receiver() {
    // `Zero::make` takes no `Self`, so `x.make()` can only mean `Mk::make`.
    check_completions(
        r#"
trait Zero = requires {
    make: fn() -> Self;
} with {
    impl usize {
        make = fn() -> Self { 0 };
    }
};
trait Mk = requires {
    make: fn::<@a>(Self.&::<@a>) -> usize;
} with {
    impl usize {
        make = fn::<@a>(s: Self.&::<@a>) -> usize { 0 };
    }
};
static g = fn::<@a>(x: usize.&::<@a>) -> () { let y = x.$0; };
"#,
        expect_test::expect![[r#"
            make Function (fn(usize.&::<@a>) -> usize)
        "#]],
    );
}

#[test]
fn dot_completions_write_the_escape_for_a_name_an_inherent_and_a_trait_member_share() {
    // `x.ord(y)` is ambiguous between the inherent `ord` and `Ord`'s, so
    // each row writes the path-call that names its member (G13).
    const TEXT: &str = r#"
type Cmp = enum { Less, Eq, Greater };
trait Ord = requires {
    ord: fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> Cmp;
};
type P = struct { n: usize } with {
    impl Self {
        ord = fn::<@a>(s: Self.&::<@a>, o: Self.&::<@a>) -> Cmp { Cmp::Eq };
    }
    impl Ord {
        ord = fn::<@a>(s: Self.&::<@a>, o: Self.&::<@a>) -> Cmp { Cmp::Eq };
    }
};
static g = fn::<@a>(x: P.&::<@a>) -> () { let y = x.$0; };
"#;
    check_completions(
        TEXT,
        expect_test::expect![[r#"
            *.n Field (usize)
            P::ord Function (fn(P.&::<@a>, P.&::<@a>) -> Cmp)
            Ord::ord Function (fn(P.&::<@a>, P.&::<@a>) -> Cmp)
        "#]],
    );
    check_completions_applied(
        TEXT,
        expect_test::expect![[r#"
            usize: static g = fn::<@a>(x: P.&::<@a>) -> () { let y = x.*.n; };
            fn(P.&::<@a>, P.&::<@a>) -> Cmp: static g = fn::<@a>(x: P.&::<@a>) -> () { let y = P::ord(x, $1); };
            fn(P.&::<@a>, P.&::<@a>) -> Cmp: static g = fn::<@a>(x: P.&::<@a>) -> () { let y = Ord::ord(x, $1); };
        "#]],
    );
    check_applied_checks_clean(TEXT, "P::ord", "x");
    check_applied_checks_clean(TEXT, "Ord::ord", "x");
}

#[test]
fn the_applied_check_sees_a_wrong_argument() {
    // The control for `check_applied_checks_clean`: the same escape with a
    // wrong argument is an error.
    const TEXT: &str = r#"
type Cmp = enum { Less, Eq, Greater };
trait Ord = requires { ord: fn(Self, Self) -> Cmp; };
type P = struct { n: usize } with {
    impl Self {
        ord = fn(s: Self, o: Self) -> Cmp { Cmp::Eq };
    }
    impl Ord {
        ord = fn(s: Self, o: Self) -> Cmp { Cmp::Eq };
    }
};
static g = fn(x: P, z: P) -> Cmp { x.$0 };
"#;
    check_applied_checks_clean(TEXT, "Ord::ord", "z");
    let (written, errors) = applied_errors(TEXT, "Ord::ord", "'c'");
    assert!(!errors.is_empty(), "{written}");
}

#[test]
fn an_escape_row_ranks_by_what_its_call_returns() {
    // The escape is always a call, so it ranks as one: a match on the call's
    // `Cmp`, never the top band a position expecting the fn value would give
    // the member itself.
    const TEXT: &str = r#"
type Cmp = enum { Less, Eq, Greater };
trait Ord = requires { ord: fn(Self, Self) -> Cmp; };
type P = struct { n: usize } with {
    impl Self {
        ord = fn(s: Self, o: Self) -> Cmp { Cmp::Eq };
    }
    impl Ord {
        ord = fn(s: Self, o: Self) -> Cmp { Cmp::Eq };
    }
};
static g = fn(x: P) -> EXPECTED { x.o$0 };
"#;
    let sort_text =
        |expected: &str| completion_sort_text(&TEXT.replace("EXPECTED", expected), "Ord::ord");
    assert_eq!(sort_text("fn(P, P) -> Cmp"), "2_20_ord");
    assert_eq!(sort_text("Cmp"), "1_20_ord");
}

#[test]
fn dot_completions_write_the_escape_with_the_receiver_as_the_dot_reaches_it() {
    // The escape passes the receiver as the row would have reached it: an
    // owned one borrowed, one behind two borrows dereferenced once.
    const TEXT: &str = r#"
type Cmp = enum { Less, Eq, Greater };
trait Ord = requires {
    ord: fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> Cmp;
};
type P = struct { n: usize } with {
    impl Self {
        ord = fn::<@a>(s: Self.&::<@a>, o: Self.&::<@a>) -> Cmp { Cmp::Eq };
    }
    impl Ord {
        ord = fn::<@a>(s: Self.&::<@a>, o: Self.&::<@a>) -> Cmp { Cmp::Eq };
    }
};
static g = fn::<@a, @b>(RECEIVER) -> () { let y = x.$0; };
"#;
    let owned = TEXT.replace("RECEIVER", "x: P");
    check_completion_applied(
        &owned,
        "Ord::ord",
        expect_test::expect![[r#"
            static g = fn::<@a, @b>(x: P) -> () { let y = Ord::ord(x.&, $1); };
            filter: x.ord
        "#]],
    );
    check_applied_checks_clean(&owned, "Ord::ord", "x.&");
    let layered = TEXT.replace("RECEIVER", "x: P.&::<@a>.&::<@b>");
    check_completion_applied(
        &layered,
        "P::ord",
        expect_test::expect![[r#"
            static g = fn::<@a, @b>(x: P.&::<@a>.&::<@b>) -> () { let y = P::ord(x.*, $1); };
            filter: x.ord
        "#]],
    );
    check_applied_checks_clean(&layered, "P::ord", "x.*");
}

#[test]
fn dot_completions_write_the_escape_for_a_trait_member_a_fn_field_shares() {
    // `x.ord(y)` on an owned `P` is ambiguous between `Ord`'s member and the
    // fn-typed field: the field reads as written, the member writes its
    // escape.
    const TEXT: &str = r#"
type Cmp = enum { Less, Eq, Greater };
trait Ord = requires {
    ord: fn(Self, Self) -> Cmp;
};
type P = struct { ord: fn(usize) -> Cmp } with {
    impl Ord {
        ord = fn(s: Self, o: Self) -> Cmp { Cmp::Eq };
    }
};
static g = fn (x: P) -> () { let y = x.$0; };
"#;
    check_completions_applied(
        TEXT,
        expect_test::expect![[r#"
            fn(usize) -> Cmp: static g = fn (x: P) -> () { let y = x.ord; };
            fn(P, P) -> Cmp: static g = fn (x: P) -> () { let y = Ord::ord(x, $1); };
        "#]],
    );
}

#[test]
fn dot_completions_skip_a_trait_member_with_an_unwritten_signature() {
    check_no_completion(
        r#"
type Cmp = enum { Less, Eq, Greater };
trait Ord = requires {
    ord: fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> Cmp;
} with {
    impl usize {
        ord = fn::<@a>(s: Self.&::<@a>, o: Self.&::<@a>) -> Nope { Cmp::Eq };
    }
};
static g = fn::<@a>(x: usize.&::<@a>) -> () { let y = x.$0; };
"#,
        "ord",
    );
}

#[test]
fn dot_completions_refuse_a_mut_read_out_through_a_shared_step() {
    // `s.*.n.*` reborrows the `&mut` `n` holds, but `n` is read through the
    // shared `s`.
    const TEXT: &str = r#"
static g = fn::<@a>(m: usize.&mut::<@a>) -> () { () };
static f = fn::<@a, @b, @c>(s: struct { n: usize.&mut::<@a>.&mut::<@b> }.BORROW::<@c>) -> () {
    g(s.*.n.$0)
};
"#;
    check_chain_refusal_matches_checker(&TEXT.replace("BORROW", "&"), "*", true);
    check_chain_refusal_matches_checker(&TEXT.replace("BORROW", "&mut"), "*", false);
}

#[test]
fn dot_completions_judge_a_receiver_mut_borrow_by_its_binding() {
    // `n.&mut` borrows the binding itself, so its `mut` decides, not the
    // borrow layers it holds.
    const TEXT: &str = r#"
static g = fn::<@a, @b>(m: usize.LAYER::<@a>.&mut::<@b>) -> () { () };
static f = fn::<@a>(x: usize.LAYER::<@a>) -> () { let MUTn = x; g(n.$0) };
"#;
    let case = |layer: &str, mutable: &str| TEXT.replace("LAYER", layer).replace("MUT", mutable);
    check_chain_refusal_matches_checker(&case("&mut", ""), "&mut", true);
    check_chain_refusal_matches_checker(&case("&mut", "mut "), "&mut", false);
    check_chain_refusal_matches_checker(&case("&", ""), "&mut", true);
    check_chain_refusal_matches_checker(&case("&", "mut "), "&mut", false);
}

/// `Ord` lives in `b.must` and has an impl for `a.must`'s `P`, whose own
/// `ord` takes the same call. `IMPORT` is where `a.must` may import it.
const IMPORTED_ORD_FIXTURE: &str = r#"
//- a.must
IMPORT
type Cmp = enum { Less, Eq, Greater };
type P = struct { n: usize } with {
    impl Self {
        ord = fn::<@a>(s: Self.&::<@a>, o: Self.&::<@a>) -> usize { 0 };
    }
};
static g = fn::<@a>(x: P.&::<@a>) -> () { let y = x.$0; };
//- b.must
use a::P;
trait Ord = requires {
    ord: fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> usize;
} with {
    impl P {
        ord = fn::<@a>(s: Self.&::<@a>, o: Self.&::<@a>) -> usize { 0 };
    }
};
"#;

#[test]
fn dot_completions_spell_the_escape_by_the_name_the_file_imports() {
    // `a.must` knows `Ord` only as `O`, so its escape is `O::ord`, and it
    // checks; a wrong argument shows the check reads the written code.
    let fixture = IMPORTED_ORD_FIXTURE.replace("IMPORT", "use b::{Ord as O};");
    let labels = library_completion_labels(&fixture);
    assert!(labels.contains(&"O::ord".to_owned()), "{labels:?}");
    assert!(labels.contains(&"P::ord".to_owned()), "{labels:?}");
    for label in ["O::ord", "P::ord"] {
        let errors = library_applied_errors(&fixture, label, "x");
        assert!(errors.is_empty(), "{label}: {errors:?}");
    }
    assert!(!library_applied_errors(&fixture, "O::ord", "nope").is_empty());
}

#[test]
fn the_ambiguity_diagnostic_spells_the_escape_as_completion_does() {
    let fixture = (IMPORTED_ORD_FIXTURE.replace("IMPORT", "use b::{Ord as O};"))
        .replace("let y = x.$0;", "let y = x.ord(x);$0");
    let (analysis, sources, _) = library_fixture(&fixture);
    let message = (analysis.diagnostics(sources[0]).into_iter())
        .map(|d| d.message)
        .find(|m| m.contains("is ambiguous"))
        .expect("the collision is diagnosed");
    assert!(message.contains("`O::ord(value)`"), "{message}");
}

#[test]
fn an_ambiguous_member_the_file_cannot_name_is_left_out() {
    // Without the import `x.ord` is ambiguous (impls are library-wide,
    // M05), but `a.must` has no name for `Ord`: its row is left out rather
    // than writing `Ord::ord`, which wouldn't resolve. The inherent member
    // writes its own escape.
    let labels = library_completion_labels(&IMPORTED_ORD_FIXTURE.replace("IMPORT", ""));
    let ord_rows: Vec<_> = labels.iter().filter(|l| l.ends_with("ord")).collect();
    assert_eq!(ord_rows, ["P::ord"]);
}
