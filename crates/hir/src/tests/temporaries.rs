//! Materialized temporaries.

use super::*;

// ---- materialized temporaries (M12) --------------------------------------

/// Every materialized temporary in the fixture: the ROOT expression whose
/// value got storage, as `range 'snippet'`.
fn check_temps(text: &str, expect: Expect) {
    let db = RootDatabase::default();
    let file = SourceFile::new(&db, "test.must".to_owned(), text.to_owned());
    let mut rows: Vec<(u32, String)> = Vec::new();
    for &item in crate::file_item_ids(&db, file) {
        let (body, source_map) = crate::body_with_source_map(&db, item);
        for (expr, binding) in body.temps.iter() {
            let Some(ptr) = source_map.node_for_expr(expr) else {
                continue;
            };
            let range = ptr.text_range();
            let data = &body.bindings[*binding];
            assert!(
                data.is_temporary() && data.mutable,
                "a temporary reports its kind and is trivially exclusive"
            );
            assert!(
                source_map.node_for_binding(*binding).is_none(),
                "no syntax node IS a temporary's binding"
            );
            rows.push((
                range.start().into(),
                format!("{range:?} '{}'\n", &text[range]),
            ));
        }
    }
    rows.sort();
    expect.assert_eq(&rows.into_iter().map(|(_, row)| row).collect::<String>());
}

/// Each binding reports its own kind and display name; only a written name
/// is something a scope can bind.
#[test]
fn every_binding_reports_its_kind_and_display_name() {
    let db = RootDatabase::default();
    let text = r#"
static mk = fn() -> usize { 5 };
static main = fn() -> () {
    let struct { mut } = struct { x = 2 };
    // `_` is a wildcard and binds nothing; `mut _` is a hole binding.
    let struct { y = mut _ } = struct { y = 1 };
    let p = mk().&raw;
    unsafe { p.*; }
};
"#;
    let file = SourceFile::new(&db, "test.must".to_owned(), text.to_owned());
    let mut rows = Vec::new();
    for &item in crate::file_item_ids(&db, file) {
        let (body, _) = crate::body_with_source_map(&db, item);
        for (_, data) in body.bindings.iter() {
            rows.push(format!(
                "{:?} shows as {:?}, written {:?}\n",
                data.kind,
                data.name(),
                data.written_name()
            ));
        }
    }
    expect![[r#"
        Missing shows as "<missing>", written None
        Hole shows as "_", written None
        Temporary shows as "<temporary>", written None
        Named("p") shows as "p", written Some("p")
    "#]]
    .assert_eq(&rows.concat());
}

/// `inner.fmt(Printer(struct {}).&mut)`: a freshly built value borrowed
/// exclusively, straight into a member that writes through it, checks
/// clean.
#[test]
fn the_playground_shape_borrows_a_temporary() {
    check_diagnostics(
        r#"
type Printer = struct { count: usize } with {
    impl Self {
        emit = fn::<@a>(p: Self.&mut::<@a>, s: str) -> () {
            p.*.count = p.*.count + 1;
        };
    }
};
type Inner = struct { label: str } with {
    impl Self {
        fmt = fn::<@a>(i: Self, p: Printer.&mut::<@a>) -> usize {
            p.emit(i.label);
            p.*.count
        };
    }
};
static main = fn() -> usize {
    let inner = Inner(struct { label = "x" });
    inner.fmt(Printer(struct { count = 0 }).&mut)
};
"#,
        expect![""],
    );
}

/// The mark lands on the ROOT of the borrowed place: field and element
/// roots, a receiver-position temporary, and a nested one.
#[test]
fn a_borrow_reaches_into_the_temporary_it_materialized() {
    let text = r#"
type Pair = struct { a: usize, b: usize };
type Cell = struct { v: usize } with {
    impl Self {
        bump = fn::<@a>(c: Self.&mut::<@a>, by: usize) -> usize {
            c.*.v = c.*.v + by;
            c.*.v
        };
    }
};
static mk = fn() -> Pair { Pair(struct { a = 3, b = 4 }) };
static arr = fn() -> [usize; 2] { [1, 2] };
static get = fn::<@a>(r: usize.&::<@a>) -> usize { r.* };
static main = fn() -> usize {
    get(mk().a.&) + get(arr()[0].&) + get(get(mk().b.&).&) + Cell(struct { v = 1 }).&mut.bump(1)
};
"#;
    check_diagnostics(text, expect![""]);
    check_temps(
        text,
        expect![[r#"
            435..439 'mk()'
            451..456 'arr()'
            469..482 'get(mk().b.&)'
            473..477 'mk()'
            488..510 'Cell(struct { v = 1 })'
        "#]],
    );
}

/// A temporary inside a `match` arm, an `if` condition, a loop body and a
/// `const` context checks clean.
#[test]
fn a_temporary_in_a_branch_a_loop_or_a_const_context_is_borrowable() {
    check_diagnostics(
        r#"
static get = fn::<@a>(r: usize.&::<@a>) -> usize { r.* };
static mk = fn() -> usize { 7 };
static cget = const fn::<@a>(r: usize.&::<@a>) -> usize { r.* };
static cmk = const fn() -> usize { 7 };
static folded: usize = cget(cmk().&);
static main = fn(n: usize) -> usize {
    let a = match n { 0 => get(mk().&), _ => 0 };
    let b = if get(mk().&) == 7 { 1 } else { 2 };
    let mut i: usize = 0;
    loop {
        if i == get(mk().&) { break; };
        i = i + 1;
    };
    a + b + i + const { cget(cmk().&) } + folded
};
"#,
        expect![""],
    );
}

/// A deref-rooted place gets no temporary: `p.*.x` names storage the
/// pointer already points at.
#[test]
fn a_deref_rooted_place_is_a_place_and_gets_no_temporary() {
    check_temps(
        r#"
type Pair = struct { a: usize, b: usize };
static mk = fn::<@a>(p: Pair.&mut::<@a>) -> Pair.&mut::<@a> { p };
static main = fn() -> usize {
    let mut pair = Pair(struct { a = 1, b = 2 });
    let r = mk(pair.&mut).*.a.&;
    r.*
};
"#,
        expect![""],
    );
}

/// `.&raw` of a temporary checks clean and marks the root, so
/// `mkp().a.&raw` points into the temporary's own field.
#[test]
fn a_temporary_is_materialized_under_raw_address_of_too() {
    let text = r#"
type Pair = struct { a: usize, b: usize };
static mk = fn() -> usize { 7 };
static mkp = fn() -> Pair { Pair(struct { a = 1, b = 2 }) };
static main = fn() -> usize {
    let p = mk().&raw;
    let q = mkp().a.&raw;
    unsafe { p.* + q.* }
};
"#;
    check_diagnostics(text, expect![""]);
    check_temps(
        text,
        expect![[r#"
            180..184 'mk()'
            203..208 'mkp()'
        "#]],
    );
}

/// A borrowed name is never materialized, whatever it resolves to.
/// TODO: a builtin is a function value and should borrow (halvko/must#31).
#[test]
fn a_name_is_never_materialized_whatever_it_resolves_to() {
    let text = r#"
static counter: usize = 1;
const limit: usize = 2;
static by_param = fn::<const N: usize>() -> usize { N.& .* };
static by_static = fn() -> () { let p = counter.&; };
static by_const = fn() -> () { let p = limit.&mut; };
static by_builtin = fn() -> () { let p = print.&; };
static raw_param = fn::<const N: usize>() -> () { let p = N.&raw; };
static raw_builtin = fn() -> () { let p = print.&raw; };
"#;
    check_diagnostics(
        text,
        expect![[r#"
            104..107: `.&` cannot borrow `N`: it is a const parameter, not a value with storage
            207..212: cannot borrow a `const` as `.&mut`: a `const` is copied at every mention, so there is no one place to borrow (`limit` is defined here at 34..39)
            263..270: `.&` cannot borrow `print`: it is a builtin, not a value with storage
            333..339: `.&raw` cannot take the address of `N`: it is a const parameter, not a value with storage
            386..396: `.&raw` cannot take the address of `print`: it is a builtin, not a value with storage
        "#]],
    );
    check_temps(text, expect![""]);
}

/// The temporary's binding is typed as the whole root value (`Pair`, not
/// the borrowed field), displays as `<temporary>`, and has no syntax node,
/// so it never renders.
#[test]
fn a_temporarys_binding_is_typed_and_never_rendered() {
    let text = r#"
type Pair = struct { a: usize, b: usize };
static mk = fn() -> Pair { Pair(struct { a = 3, b = 4 }) };
static get = fn::<@a>(r: usize.&::<@a>) -> usize { r.* };
static f = fn() -> usize { get(mk().a.&) };
"#;
    let db = RootDatabase::default();
    let file = SourceFile::new(&db, "test.must".to_owned(), text.to_owned());
    let f = *crate::file_item_ids(&db, file).last().unwrap();
    let body = crate::body::body(&db, f);
    let infer = crate::infer::infer(&db, f);
    let temps: Vec<_> = body.temps.iter().collect();
    let &[(_, &binding)] = temps.as_slice() else {
        panic!("one temporary, got {temps:?}");
    };
    assert_eq!(infer.type_of_binding[binding].display(), "Pair");
    assert_eq!(body.bindings[binding].name(), "<temporary>");
    let (_, source_map) = crate::body_with_source_map(&db, f);
    assert!(
        source_map.node_for_binding(binding).is_none(),
        "a renderer finds a binding through its syntax node, and a temporary has none"
    );
}
