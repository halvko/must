//! Region obligations through joins and nested literals.

use super::*;

#[test]
fn the_owners_reborrow_program_checks_clean() {
    // The acceptance test for members that borrow `Self`: the owner's own
    // `get_or_default`, unmodified. It exercises all four gaps at once —
    // a member-own region binder, a dot-call on a borrow receiver, `V`
    // inferred through `Self.&mut`, and `::None` in expression position —
    // and it is also the Polonius conditional-return case: `::Some(v) => v`
    // returns a loan derived from `map` out of a match whose other arm
    // borrows `map` again.
    //
    // `examples/reborrow.must` is the same program with a body, and it
    // RUNS: the borrow it hands back really aliases the map's storage.
    check_diagnostics(
        r#"
type Option = enum::<T> {
    Some(T),
    None,
} with {
    impl Self {
        unwrap = fn(s: Self) -> T {
            match s {
                ::Some(t) => t,
                ::None => panic("unwrap was called on a ::None value"),
            }
        }
    }
}

type Map = struct { } with {
    impl Self {
        get = fn::<@b>(m: Self.&mut::<@b>, key: usize) -> Option::<usize.&mut::<@b>> { ::None };
        insert = fn::<@b>(m: Self.&mut::<@b>, key: usize, val: usize) -> () { };
    }
};

static get_or_default = fn::<@a>(
    key: usize, val: usize, map: Map.&mut::<@a>
) -> usize.&mut::<@a> {
    match map.get(key) {
        ::Some(v) => v,
        ::None => {
            map.insert(key, val);
            map.get(key).unwrap()
        },
    }
};
"#,
        expect![""],
    );
}

// ---- region obligations survive wrapping (joins, arrays, records) ------

#[test]
fn a_join_cannot_launder_an_outlives_obligation() {
    // Wrapping a borrow in an `if` must not erase the obligation its use
    // site would otherwise impose: join leaves go through the reborrow
    // relation, never region-blind `unify`, so the control and the joined
    // form agree.
    let joined = "static f = fn::<@a, @b>(p: usize.&::<@b>, c: bool) -> usize.&::<@a> {\n\
                      let r: usize.&::<@a> = if c { p } else { p };\n\
                      r\n\
                  };";
    let control = "static f = fn::<@a, @b>(p: usize.&::<@b>) -> usize.&::<@a> {\n\
                       let r: usize.&::<@a> = p;\n\
                       r\n\
                   };";
    check_diagnostics(
        joined,
        expect![[r#"
        100..101: using this borrow where a longer-lived one is expected needs `@b` to outlive `@a`, which this signature does not declare; add `@b: @a` to the binder
    "#]],
    );
    check_diagnostics(
        control,
        expect![[r#"
        84..85: using this borrow where a longer-lived one is expected needs `@b` to outlive `@a`, which this signature does not declare; add `@b: @a` to the binder
    "#]],
    );
}

#[test]
fn a_meet_in_the_shorter_position_constrains() {
    // `@b + @c` names the OVERLAP of two universals, and the only way
    // another universal can be known to cover it is to cover a member —
    // the element-set model says the intersection is empty, so
    // propagation alone demands nothing on its own.
    check_diagnostics(
        "static f = fn::<@a, @b, @c>(x: usize.&::<@a>) -> usize.&::<@b + @c> { x };",
        expect![[r#"
            70..71: using this borrow where a longer-lived one is expected needs `@a` to outlive the overlap of `@b + @c`, which this signature does not declare; declaring `@a: @b` or `@a: @c` would be enough
        "#]],
    );
    // Declaring either member is enough — the meet is shorter than both.
    check_diagnostics(
        "static f = fn::<@a: @b, @b, @c>(x: usize.&::<@a>) -> usize.&::<@b + @c> { x };",
        expect![[r#""#]],
    );
}

#[test]
fn an_unknown_region_in_a_signature_says_so() {
    // An unknown region name is reported as such — never as an internal
    // "no error was reported" contradiction — including inside a join.
    check_diagnostics(
        "static f = fn::<@a>(x: usize.&::<@a>) -> usize.&::<@nope> { x };",
        expect![[r#"
            51..56: no region named `@nope` is in scope; declare it in the binder (`fn::<@nope>`)
        "#]],
    );
    check_diagnostics(
        "static f = fn::<@a, @b>(x: usize.&::<@a>) -> usize.&::<@b + @nope> { x };",
        expect![[r#"
            60..65: no region named `@nope` is in scope; declare it in the binder (`fn::<@nope>`)
        "#]],
    );
}

#[test]
fn blame_lands_on_the_obligation_that_introduced_the_element() {
    // The report must blame the edge that actually introduced the
    // region element, not merely the first edge that has this region as
    // its longer side. Line 3 is the culprit here; line 2 is benign.
    check_diagnostics(
        "static f = fn::<@a, @b>(p: usize.&::<@a>) -> usize.&::<@b> {\n\
             let r: usize.&::<@a> = p;\n\
             r\n\
         };",
        expect![[r#"
            87..88: using this borrow where a longer-lived one is expected needs `@a` to outlive `@b`, which this signature does not declare; add `@a: @b` to the binder
        "#]],
    );
}

#[test]
fn a_nested_fn_literal_may_infer_its_regions() {
    // Three intentional rules compose into what would otherwise be a
    // cliff: a nested literal cannot declare a binder, `@_` was refused in
    // every parameter position, and a signature elides nothing — so no
    // function literal in a body could take a borrow parameter at all. A
    // nested literal's regions genuinely are body-local existentials, so
    // `@_` is the true thing to say about them.
    check_diagnostics(
        "static main = fn::<@a>(p: usize.&::<@a>) -> usize {\n\
             let f = fn (r: usize.&::<@_>) -> usize { r.* };\n\
             f(p)\n\
         };",
        expect![[r#""#]],
    );
}

#[test]
fn degradation_happens_at_a_join_too() {
    // A join must degrade `&mut` to `&` exactly as the direct form does:
    // an `if` whose branches are a `&` and a `&mut`, consumed by a `&`
    // parameter, is the same reborrow either way.
    check_diagnostics(
        "static get = fn::<@x>(r: usize.&::<@x>) -> usize { r.* };\n\
         static f = fn::<@a>(p: usize.&::<@a>, m: usize.&mut::<@a>, c: bool) -> usize {\n\
             get(if c { p } else { m })\n\
         };",
        expect![[r#""#]],
    );
}

#[test]
fn no_context_shape_launders_a_region_obligation() {
    let sig = "static f = fn::<@a, @b>(p: usize.&::<@b>, c: bool) -> usize.&::<@a> {";
    // An `if`.
    check_wrapping_changes_nothing(
        &format!("{sig} p }};"),
        &format!("{sig} if c {{ p }} else {{ p }} }};"),
    );
    // A `match` — the same join machinery through another spelling.
    check_wrapping_changes_nothing(
        &format!("{sig} p }};"),
        &format!("{sig} match c {{ _ => p }} }};"),
    );
    // A `loop`/`break` value.
    check_wrapping_changes_nothing(
        &format!("{sig} p }};"),
        &format!("{sig} loop {{ break p }} }};"),
    );
    // An unannotated ARRAY literal, indexed. The literal's elements are a
    // join too, and an eager fast path must not skip it.
    check_wrapping_changes_nothing(
        "static g = fn::<@a, @b>(p: usize.&::<@b>) -> usize.&::<@a> { p };",
        "static g = fn::<@a, @b>(p: usize.&::<@b>) -> usize.&::<@a> {\n\
             let arr = [p, p];\n\
             arr[0]\n\
         };",
    );
    // A borrow nested inside a RECORD, joined. The function context
    // is load-bearing: projecting `.x` off a joined value hits a
    // pre-existing deferred-join limitation and would mask this.
    let getx = "static getx = fn::<@x>(s: struct { x: usize.&::<@x> }) -> usize.&::<@x> { s.x };\n";
    check_wrapping_changes_nothing(
        &format!(
            "{getx}static h = fn::<@a, @b>(q: usize.&::<@b>) -> usize.&::<@a> {{\n\
                 getx(struct {{ x = q }})\n\
             }};"
        ),
        &format!(
            "{getx}static h = fn::<@a, @b>(q: usize.&::<@b>, c: bool) -> usize.&::<@a> {{\n\
                 getx(if c {{ struct {{ x = q }} }} else {{ struct {{ x = q }} }})\n\
             }};"
        ),
    );
    // A borrow under a NOMINAL type's generic argument. `Ty::Record` above
    // and `Ty::Named` here are the same obligation one constructor apart,
    // but the region walkers stopped
    // at `Record` — a generic type constructor was a laundry, and a local
    // escaped through `Opt::<usize.&>` with no diagnostic at all. Three
    // walkers had the hole (`relate_type_regions`, `freshen_regions`,
    // `substitute_regions`); one shape pins them.
    let opt = "type Opt = enum::<T> { Some(T), None };\n";
    check_wrapping_changes_nothing(
        &format!(
            "{opt}static k = fn::<@a, @b>(q: usize.&::<@b>) -> Opt::<usize.&::<@a>> {{\n\
                 Opt::<usize.&::<@b>>::Some(q)\n\
             }};"
        ),
        &format!(
            "{opt}static k = fn::<@a, @b>(q: usize.&::<@b>, c: bool) -> Opt::<usize.&::<@a>> {{\n\
                 if c {{ Opt::<usize.&::<@b>>::Some(q) }} \
                 else {{ Opt::<usize.&::<@b>>::Some(q) }}\n\
             }};"
        ),
    );
    // The member-call shape incurs an escape, which `mir::loans` refuses
    // (`a_member_call_cannot_launder_an_escape`).
}

// ---- a borrow reached through another borrow (#281) -------------------

#[test]
fn a_mut_read_out_through_a_shorter_mut_is_refused() {
    // `m.*` reborrows the inner `.&mut` through `m`, so it is good only
    // while `@b` is: returning it at `@a` needs `@b: @a`. The implicit
    // read, the degraded read, a field, an element and the written
    // `.&mut` all take the same rule.
    for src in [
        "static f = fn::<@a, @b>(m: usize.&mut::<@a>.&mut::<@b>) -> usize.&mut::<@a> { m.* };",
        "static f = fn::<@a, @b>(m: usize.&mut::<@a>.&mut::<@b>) -> usize.&::<@a> { m.* };",
        "static f = fn::<@a, @b>(p: struct { r: usize.&mut::<@a> }.&mut::<@b>) -> usize.&mut::<@a> { p.*.r };",
        "static f = fn::<@a, @b>(m: [usize.&mut::<@a>; 2].&mut::<@b>) -> usize.&mut::<@a> { m.*[0] };",
        "static f = fn::<@a, @b>(m: usize.&mut::<@a>.&mut::<@b>) -> usize.&mut::<@a> { m.*.*.&mut };",
        "static f = fn::<@a, @b>(m: usize.&mut::<@a>.&mut::<@b>) -> usize.&mut::<@a> { if true { m.* } else { m.* } };",
        "static f = fn::<@a, @b>(m: usize.&mut::<@a>.&mut::<@b>) -> usize.&mut::<@a> { let n = m; n.* };",
    ] {
        let diagnostics = render_diagnostics(src);
        assert!(
            diagnostics.contains(
                "reaching this borrow through an outer borrow needs `@b` to outlive `@a`"
            ),
            "{src}\n{diagnostics}"
        );
    }
}

#[test]
fn the_walk_continues_past_a_mut_and_stops_at_a_shared_borrow() {
    // Two `.&mut` layers: the outermost bounds the result too.
    check_diagnostics(
        "static f = fn::<@a, @b: @a, @c>(m: usize.&mut::<@a>.&mut::<@b>.&mut::<@c>) -> usize.&mut::<@a> { m.*.* };",
        expect![[r#"
            97..102: reaching this borrow through an outer borrow needs `@c` to outlive `@a`, which this signature does not declare; add `@c: @a` to the binder
        "#]],
    );
    // A `.&` on the way bounds the result and ends the walk: the borrow
    // under it can be copied out for its whole region, so `@c` above it
    // is not a bound.
    check_diagnostics(
        "static f = fn::<@b, @a: @b, @c>(m: usize.&mut::<@a>.&::<@b>.&mut::<@c>) -> usize.&::<@b> { m.*.* };",
        expect![""],
    );
    check_diagnostics(
        "static f = fn::<@a, @b, @c>(m: usize.&mut::<@a>.&::<@b>.&mut::<@c>) -> usize.&::<@a> { m.*.* };",
        expect![[r#"
            87..92: reaching this borrow through an outer borrow needs `@b` to outlive `@a`, which this signature does not declare; add `@b: @a` to the binder
        "#]],
    );
}

#[test]
fn declaring_the_outer_bound_or_reading_a_shared_borrow_checks_clean() {
    check_diagnostics(
        r#"
static f = fn::<@a, @b: @a>(m: usize.&mut::<@a>.&mut::<@b>) -> usize.&mut::<@a> { m.* };
static g = fn::<@b, @a: @b>(m: usize.&mut::<@a>.&mut::<@b>) -> usize.&mut::<@b> { m.*.*.&mut };
static h = fn::<@a, @b>(m: usize.&::<@a>.&mut::<@b>) -> usize.&::<@a> { m.* };
"#,
        expect![""],
    );
}
