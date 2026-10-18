//! Arrays: building, indexing and bounds traps.

use super::*;

// ---- fixed-size arrays ----

#[test]
fn arrays_build_read_and_write() {
    check_run(
        r#"
static main = fn () -> usize {
    let mut a: [usize; 3] = [1, 2, 3];
    a[0] = 10;
    let m: [[usize; 2]; 2] = [[1, 2], [3, 4]];
    a[0] + a[2] + m[1][0]
};
"#,
        "main()",
        expect![[r#"
            => 16
        "#]],
    );
}

#[test]
fn arrays_const_evaluate_and_freeze_into_statics() {
    check_const(
        r#"
static table = const {
    let mut t: [usize; 4] = [0; 4];
    t[0] = 1;
    t[1] = 2;
    t[3] = t[0] + t[1];
    t
};
static row: struct { name: str, cells: [usize; 3] } = struct { name = "row", cells = [1, 2, 3] };
static grid: [struct { x: usize }; 2] = [struct { x = 1 }, struct { x = 2 }];
"#,
        expect![[r#"
            table = [1, 2, 0, 3]
            row = { cells = [1, 2, 3], name = "row" }
            grid = [{ x = 1 }, { x = 2 }]
        "#]],
    );
}

#[test]
fn compile_time_out_of_bounds_traps_with_the_squiggle_text() {
    // The trap MIR planted for the compile-time-known OOB — the exact text
    // of the editor squiggle (single render), reached at runtime.
    check_run(
        r#"
static main = fn () -> usize {
    let a = [1, 2];
    a[2]
};
"#,
        "main()",
        expect![[r#"
            error[Trap]: index out of bounds: the length is 2 but the index is 2
        "#]],
    );
}

#[test]
fn runtime_out_of_bounds_read_panics() {
    check_run(
        r#"
static get = fn (a: [usize; 2], i: usize) -> usize { a[i] };
static main = fn () -> usize { get([1, 2], 5) };
"#,
        "main()",
        expect![[r#"
            error[Panic]: index out of bounds: the length is 2 but the index is 5
        "#]],
    );
}

#[test]
fn runtime_out_of_bounds_write_panics() {
    check_run(
        r#"
static set = fn (i: usize) -> usize {
    let mut a = [1, 2];
    a[i] = 9;
    a[0]
};
"#,
        "set(2)",
        expect![[r#"
            error[Panic]: index out of bounds: the length is 2 but the index is 2
        "#]],
    );
}

#[test]
fn array_repeat_with_const_param_length() {
    check_run(
        r#"
static rep = const fn::<const N: usize>(v: usize) -> [usize; N] { [v; N] };
static main = fn () -> usize {
    let a = rep::<3>(7);
    a[0] + a[1] + a[2]
};
"#,
        "main()",
        expect![[r#"
            => 21
        "#]],
    );
}

#[test]
fn generic_buffer_type_with_const_length_runs() {
    check_run(
        r#"
type Buf = struct::<const N: usize> { data: [usize; N], len: usize };
static first = fn (b: Buf::<2>) -> usize { b.data[0] + b.len };
static main = fn () -> usize { first(Buf::<2>(struct { data = [40, 1], len = 2 })) };
"#,
        "main()",
        expect![[r#"
            => 42
        "#]],
    );
}

#[test]
fn mixed_variant_array_elements_dispatch_through_match() {
    check_run(
        r#"
type Shape = enum { Point, Circle(usize) };
static area = fn (s: Shape) -> usize {
    match s {
        ::Circle(r) => r * r,
        ::Point => 0,
    }
};
static main = fn () -> usize {
    let shapes = [Shape::Circle(3), Shape::Point];
    area(shapes[0]) + area(shapes[1])
};
"#,
        "main()",
        expect![[r#"
            => 9
        "#]],
    );
}

#[test]
fn arrays_of_records_mutate_in_place() {
    check_run(
        r#"
static main = fn () -> usize {
    let mut pts: [struct { x: usize, y: usize }; 2] = [struct { x = 1, y = 2 }, struct { x = 3, y = 4 }];
    pts[1].x = 30;
    pts[1].x + pts[0].y
};
"#,
        "main()",
        expect![[r#"
            => 32
        "#]],
    );
}

#[test]
fn huge_const_array_repeat_runs_out_of_fuel() {
    check_const(
        "static big: [usize; 4_000_000_000] = [0; 4_000_000_000];",
        expect![[r#"
            big = error[NotConst]: constant evaluation ran out of fuel
        "#]],
    );
}

/// The least const fuel `text`'s first item evaluates with.
fn fuel_needed(text: &str) -> u64 {
    let db = RootDatabase::default();
    let file = SourceFile::new(&db, "test.must".to_owned(), text.to_owned());
    let item = hir::file_item_ids(&db, file)[0];
    let run =
        |fuel| crate::const_value_on(&db, Machine::for_const(&db).with_const_fuel(fuel), item);
    let fits = |fuel| run(fuel).is_ok();
    let (mut lo, mut hi) = (1, 1_000_000);
    if let Err(err) = run(hi) {
        panic!("{text}: {}", err.message);
    }
    while lo < hi {
        let mid = (lo + hi) / 2;
        if fits(mid) { hi = mid } else { lo = mid + 1 }
    }
    lo
}

#[test]
fn an_index_costs_about_a_local_read_of_const_fuel() {
    // `a[i]` calls the prelude's `index`, but the call's body is free, so
    // reading an element costs about what reading a local does (14 more
    // steps when the body was charged).
    let program = r#"
static s: usize = {
    let a: [usize; 100] = [1; 100];
    let x: usize = 1;
    let mut acc: usize = 0;
    let mut i: usize = 0;
    loop {
        if i == 100 { break acc; };
        acc = acc + READ;
        i = i + 1;
    }
};
"#;
    let indexed = fuel_needed(&program.replace("READ", "a[i]"));
    let plain = fuel_needed(&program.replace("READ", "x"));
    let per_read = (indexed - plain) / 100;
    assert!(
        per_read <= 4,
        "an element read costs {per_read} steps of fuel"
    );
}

#[test]
fn empty_array_and_equality() {
    check_run(
        r#"
static main = fn () -> bool {
    let a: [usize; 0] = [];
    let b: [usize; 0] = [];
    let c: [usize; 2] = [1, 2];
    let d: [usize; 2] = [1, 2];
    a == b == (c == d)
};
"#,
        "main()",
        expect![[r#"
            => true
        "#]],
    );
}

#[test]
fn runtime_out_of_bounds_mut_borrow_panics_at_the_borrow() {
    // A safe borrow's `[i]` panics at the borrow, so no out-of-range
    // borrow exists to deref.
    check_run(
        r#"
static elem = fn (i: usize) -> usize {
    let mut a: [usize; 3] = [7, 8, 9];
    let e = a[i].&mut;
    e.* = e.* + 1;
    a[0]
};
"#,
        "elem(3)",
        expect![[r#"
            error[Panic]: index out of bounds: the length is 3 but the index is 3
        "#]],
    );
}

#[test]
fn runtime_out_of_bounds_shared_borrow_panics_at_the_borrow() {
    check_run(
        r#"
static elem = fn (i: usize) -> usize {
    let a: [usize; 3] = [7, 8, 9];
    let e = a[i].&;
    e.*
};
"#,
        "elem(3)",
        expect![[r#"
            error[Panic]: index out of bounds: the length is 3 but the index is 3
        "#]],
    );
}

#[test]
fn runtime_out_of_bounds_borrow_of_a_static_panics_at_the_borrow() {
    check_run(
        r#"
static table: [usize; 3] = [7, 8, 9];
static elem = fn (i: usize) -> usize {
    let e = table[i].&;
    e.*
};
"#,
        "elem(3)",
        expect![[r#"
            error[Panic]: index out of bounds: the length is 3 but the index is 3
        "#]],
    );
}

#[test]
fn in_bounds_borrow_of_a_static_reads_the_element() {
    check_run(
        r#"
static table: [usize; 3] = [7, 8, 9];
static elem = fn (i: usize) -> usize {
    let e = table[i].&;
    e.*
};
"#,
        "elem(2)",
        expect![[r#"
            => 9
        "#]],
    );
}

#[test]
fn runtime_out_of_bounds_borrow_of_a_static_field_panics_at_the_borrow() {
    check_run(
        r#"
static s: struct { buf: [usize; 3] } = struct { buf = [7, 8, 9] };
static elem = fn (i: usize) -> usize {
    let e = s.buf[i].&;
    e.*
};
"#,
        "elem(3)",
        expect![[r#"
            error[Panic]: index out of bounds: the length is 3 but the index is 3
        "#]],
    );
}

#[test]
fn in_bounds_borrow_of_a_static_field_reads_the_element() {
    check_run(
        r#"
static s: struct { buf: [usize; 3] } = struct { buf = [7, 8, 9] };
static elem = fn (i: usize) -> usize {
    let e = s.buf[i].&;
    e.*
};
"#,
        "elem(1)",
        expect![[r#"
            => 8
        "#]],
    );
}

#[test]
fn an_out_of_bounds_raw_address_of_a_static_element_panics() {
    // A static array's raw element address is bounds-checked too.
    check_run(
        r#"
static table: [usize; 3] = [7, 8, 9];
static elem = fn (i: usize) -> usize {
    let p = table[i].&raw;
    unsafe { p.* }
};
"#,
        "elem(3)",
        expect![[r#"
            error[Panic]: index out of bounds: the length is 3 but the index is 3
        "#]],
    );
}

#[test]
fn runtime_out_of_bounds_borrow_through_a_deref_panics_at_the_borrow() {
    // `r.*[i]` checks `i` against the referent's length.
    check_run(
        r#"
static elem = fn (i: usize) -> usize {
    let mut a: [usize; 3] = [7, 8, 9];
    let r = a.&mut;
    let e = r.*[i].&mut;
    e.*
};
"#,
        "elem(3)",
        expect![[r#"
            error[Panic]: index out of bounds: the length is 3 but the index is 3
        "#]],
    );
}

#[test]
fn in_bounds_mut_borrow_writes_through_to_the_array() {
    check_run(
        r#"
static elem = fn (i: usize) -> usize {
    let mut a: [usize; 3] = [7, 8, 9];
    let e = a[i].&mut;
    e.* = e.* + 1;
    a[2]
};
"#,
        "elem(2)",
        expect![[r#"
            => 10
        "#]],
    );
}

#[test]
fn a_const_context_index_in_bounds_evaluates() {
    check_run(
        r#"
static pick = const fn (a: [usize; 3], i: usize) -> usize { a[i] };
static ok: usize = pick([7, 8, 9], 2);
static main = fn () -> usize { ok + const { pick([1, 2, 3], 0) } };
"#,
        "main()",
        expect![[r#"
            => 10
        "#]],
    );
}

#[test]
fn a_nested_index_checks_each_step() {
    check_run(
        r#"
static at = fn (i: usize, j: usize) -> usize {
    let mut m: [[usize; 2]; 3] = [[1, 2], [3, 4], [5, 6]];
    m[i][j] = m[i][j] + 10;
    m[i][j]
};
static main = fn () -> usize { at(2, 1) };
"#,
        "main()",
        expect![[r#"
            => 16
        "#]],
    );
}

#[test]
fn a_nested_index_panics_at_the_inner_step_out_of_range() {
    check_run(
        r#"
static at = fn (i: usize, j: usize) -> usize {
    let m: [[usize; 2]; 3] = [[1, 2], [3, 4], [5, 6]];
    m[i][j]
};
"#,
        "at(1, 2)",
        expect![[r#"
            error[Panic]: index out of bounds: the length is 2 but the index is 2
        "#]],
    );
}

#[test]
fn indexing_a_call_result_borrows_a_temporary() {
    check_run(
        r#"
static mk = fn () -> [usize; 2] { [4, 5] };
static get = fn (i: usize) -> usize { mk()[i] };
"#,
        "get(1)",
        expect![[r#"
            => 5
        "#]],
    );
}

#[test]
fn indexing_through_a_const_param_length() {
    check_run(
        r#"
static last = fn::<const N: usize>(a: [usize; N]) -> usize { a[N - 1] };
static main = fn () -> usize { last::<3>([1, 2, 3]) + last::<1>([10]) };
"#,
        "main()",
        expect![[r#"
            => 13
        "#]],
    );
}

/// Runs `entry` against `text` with the cfg checkers off and returns the
/// error with the source text each of its sites covers.
fn run_error_sites(text: &str, entry: &str) -> (String, Vec<String>) {
    let db = RootDatabase::default();
    let source = format!("{text}\nstatic entrypoint = ({entry});\n");
    let file = SourceFile::new(&db, "test.must".to_owned(), source.clone());
    let entry_item = *hir::file_item_ids(&db, file)
        .iter()
        .find(|&&it| it.name(&db) == "entrypoint")
        .expect("entrypoint item exists");
    let mut machine = Machine::new(&db, RunMode::without_stdin(Vec::new()));
    machine.check_traps = false;
    let err = machine
        .eval_root(&hir::item_loc(&db, entry_item))
        .expect_err("the program fails");
    let site = |origin: &Option<(hir::ItemLoc, hir::ExprId)>| {
        let (loc, expr) = origin.clone().expect("a located site");
        assert_eq!(loc.file, file, "a site outside the program's file");
        let (_, map) = hir::body_with_source_map(&db, loc.to_id(&db));
        let range = map.node_for_expr(expr).expect("a source node").text_range();
        source[range].to_owned()
    };
    let notes = err.notes.iter().map(|note| site(&note.origin)).collect();
    (site(&err.origin), notes)
}

#[test]
fn an_index_panic_is_reported_at_the_programs_index_expression() {
    // The panic happens inside the prelude's `index`; it is reported at
    // the `a[i]` that called it.
    let (at, notes) = run_error_sites(
        "static get = fn (a: [usize; 2], i: usize) -> usize { a[i] };",
        "get([1, 2], 2)",
    );
    assert_eq!(at, "a[i]");
    assert!(notes.is_empty());
}

#[test]
fn borrows_minted_inside_index_are_noted_at_the_programs_index_expression() {
    // `b0` is reborrowed inside `index_mut`, and `a[1]` borrows inside
    // `index`: both notes name the program's own expressions.
    let (at, notes) = run_error_sites(
        r#"
static f = fn () -> usize {
    let mut a: [usize; 2] = [1, 2];
    let b0 = a[0].&mut;
    let v = a[1];
    b0.* = 9;
    v
};"#,
        "f()",
    );
    assert_eq!(at, "9");
    assert_eq!(notes, ["a[0].&mut", "a[1]"]);
}

#[test]
fn every_index_runs_before_an_element_is_borrowed() {
    // `bump` borrows `m` while the inner index is evaluated, before the
    // outer element step borrows it.
    check_run(
        r#"
static bump = fn::<@a>(m: [[usize; 2]; 2].&mut::<@a>) -> usize { m.*[0][0] = 5; 1 };
static f = fn () -> usize {
    let mut m: [[usize; 2]; 2] = [[1, 2], [3, 4]];
    m[1][bump(m.&mut)] = 9;
    m[1][bump(m.&mut)] + m[0][0]
};
"#,
        "f()",
        expect![[r#"
            => 14
        "#]],
    );
}
