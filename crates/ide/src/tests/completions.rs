//! Completions outside `match` and the dot.

use super::*;

// ---- turbofishes ----

/// The fixture after accepting the completion labeled `label`: its own
/// edit plus any additional edits (a fresh region's declaration).
fn accept_completion(fixture_text: &str, label: &str) -> String {
    let (analysis, _file, pos) = fixture(fixture_text);
    let items = analysis.completions(pos);
    let item = items
        .iter()
        .find(|c| c.label == label)
        .unwrap_or_else(|| panic!("no completion labeled {label:?}: {items:?}"));
    let insert = match &item.text_edit.insert {
        crate::InsertText::Plain(text) => text.clone(),
        crate::InsertText::Snippet { snippet, .. } => snippet.clone(),
    };
    let mut edits: Vec<(TextRange, String)> = item
        .additional_edits
        .iter()
        .map(|edit| (edit.range, edit.insert.clone()))
        .collect();
    edits.push((item.text_edit.range, insert));
    edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start()));
    let mut text = fixture_text.replace("$0", "");
    for (range, insert) in edits {
        text.replace_range(std::ops::Range::<usize>::from(range), &insert);
    }
    text
}

#[test]
fn completions_expression_position_ranks_locals_items_builtins_keywords() {
    // A call argument: expression position, but not a fresh statement — no
    // `let` among the keywords. The typed prefix `x` is a real
    // expression checked against `print`'s parameter, so the position
    // carries a `str` expectation — `panic` (returns `!`, which widens to
    // anything) is the one candidate whose *call* satisfies it, so its
    // type tier lifts it above every tier-2 candidate; below that the
    // provenance order (locals, items, builtins, keywords) is intact.
    check_completions(
        r#"
type Shape = struct { r: usize };
static area = fn (r: usize) -> usize { r * r };
static main = fn {
    let x: usize = 1;
    print(x$0);
};
"#,
        expect_test::expect![[r#"
            panic Function (fn(str) -> !)
            str_from_utf8_unchecked Function (unsafe fn(u8.&raw, usize) -> str)
            x Variable (usize)
            Shape Struct (struct { r: usize })
            area Function (fn(usize) -> usize)
            main Function (fn())
            AllocResult::Err EnumMember (Err)
            AllocResult::Ok EnumMember (Ok(T.&raw))
            NextChar::Char EnumMember (Char(char, usize))
            NextChar::End EnumMember (End)
            ReadLineResult::End EnumMember (End)
            ReadLineResult::Line EnumMember (Line(str))
            Result::Err EnumMember (Err(E))
            Result::Ok EnumMember (Ok(T))
            Utf8Result::Err EnumMember (Err)
            Utf8Result::Ok EnumMember (Ok(str))
            OutOfRange Struct (struct {})
            add Function (unsafe fn::<T>(T.&raw, usize) -> T.&raw)
            alloc_array Function (fn::<T>(usize) -> AllocResult::<T>)
            copy Function (unsafe fn::<T>(T.&raw, T.&raw, usize))
            dangling Function (fn::<T>() -> T.&raw)
            dealloc_array Function (unsafe fn::<T>(T.&raw, usize))
            index Function (fn([T; N].&::<@a>, usize) -> T.&::<@a>)
            index_mut Function (fn([T; N].&mut::<@a>, usize) -> T.&mut::<@a>)
            offset Function (unsafe fn::<T>(T.&raw, isize) -> T.&raw)
            print Function (fn(str))
            read_line Function (fn() -> ReadLineResult)
            str_from_utf8 Function (unsafe fn(u8.&raw, usize) -> Utf8Result)
            const Keyword
            false Keyword
            fn Keyword
            if Keyword
            loop Keyword
            match Keyword
            struct Keyword
            true Keyword
        "#]],
    );
}

#[test]
fn completions_mutable_local_carries_mut_in_detail() {
    // Doubles as the type-tier no-expectation regression pin: an empty
    // prefix in a call-argument hole is not one of `expected_type_at`'s two
    // provable shapes, so no type ranking applies and the provenance
    // ordering is untouched.
    check_completions_head(
        r#"
static main = fn {
    let mut x: usize = 1;
    print($0);
};
"#,
        3,
        expect_test::expect![[r#"
            x Variable (mut usize)
            main Function (fn())
            AllocResult::Err EnumMember (Err)
        "#]],
    );
}

#[test]
fn completions_type_position_shows_only_types_and_builtins() {
    check_completions(
        r#"
type Point = struct { x: usize, y: usize };
static make_point = fn (x: usize) -> $0 { x };
"#,
        expect_test::expect![[r#"
            AllocResult Enum (enum { Ok(T.&raw), Err })
            NextChar Enum (enum { Char(char, usize), End })
            OutOfRange Struct (struct {})
            Point Struct (struct { x: usize, y: usize })
            ReadLineResult Enum (enum { Line(str), End })
            Result Enum (enum { Ok(T), Err(E) })
            Utf8Result Enum (enum { Ok(str), Err })
            bool Struct
            char Struct
            i16 Struct
            i32 Struct
            i64 Struct
            i8 Struct
            isize Struct
            str Struct
            string Struct
            u16 Struct
            u32 Struct
            u64 Struct
            u8 Struct
            usize Struct
            fn Keyword
            struct Keyword
            unsafe Keyword
        "#]],
    );
    // A parameter annotation is the same type position: neither the
    // parameter being declared nor a value item is offered.
    check_completions(
        r#"
type Point = struct { x: usize, y: usize };
static make_point = fn (x: $0) { x };
"#,
        expect_test::expect![[r#"
            AllocResult Enum (enum { Ok(T.&raw), Err })
            NextChar Enum (enum { Char(char, usize), End })
            OutOfRange Struct (struct {})
            Point Struct (struct { x: usize, y: usize })
            ReadLineResult Enum (enum { Line(str), End })
            Result Enum (enum { Ok(T), Err(E) })
            Utf8Result Enum (enum { Ok(str), Err })
            bool Struct
            char Struct
            i16 Struct
            i32 Struct
            i64 Struct
            i8 Struct
            isize Struct
            str Struct
            string Struct
            u16 Struct
            u32 Struct
            u64 Struct
            u8 Struct
            usize Struct
            fn Keyword
            struct Keyword
            unsafe Keyword
        "#]],
    );
}

#[test]
fn completions_break_does_not_cross_a_nested_fn_literal_boundary() {
    // A closure written inside a loop's body is its own const-check/loop
    // boundary (mirrors `hir::infer`'s `loop_sinks` save/restore) — `break`
    // here couldn't exit the outer loop, so it shouldn't be offered.
    check_no_completion(
        r#"
static main = fn {
    loop {
        let inner = fn { $0 };
    }
};
"#,
        "break",
    );
}

#[test]
fn completions_top_level_offers_exactly_the_item_keywords() {
    // Exactly the grammar's item heads — `completions::tests` guards this
    // set against the parser in both directions — each followed by the
    // shapes it can open, which `completions::tests` parses.
    check_completions(
        "$0",
        expect_test::expect![[r#"
            const Keyword
            const NAME: Type = value; Snippet (an annotated constant)
            const NAME = value; Snippet (a constant)
            export Keyword
            export("…") static name = fn { … }; Snippet (an exported function)
            extern Keyword
            extern(struct { lib = "…" }) static name: fn(…) -> …; Snippet (an extern function)
            static Keyword
            static name = fn(…) -> … { … }; Snippet (a function)
            static name = value; Snippet (a value)
            static name: Type = value; Snippet (an annotated value)
            static name = fn { … }; Snippet (a function without parameters)
            trait Keyword
            trait Name = requires { … }; Snippet (a trait)
            type Keyword
            type Name = struct { … }; Snippet (a record type)
            type Name = enum { … }; Snippet (an enum type)
            type Name = struct { … } with { … }; Snippet (a record type with members)
            type Name = struct::<T> { … }; Snippet (a generic record type)
            use Keyword
            use file::name; Snippet (an import)
            use file::{a, b}; Snippet (several imports)
        "#]],
    );
}

#[test]
fn completions_bare_fn_at_item_position_writes_the_whole_static() {
    // The function shapes filter on `fn` too, so a bare `fn` reaches them.
    let (analysis, _file, pos) = fixture("fn$0");
    let item = analysis
        .completions(pos)
        .into_iter()
        .find(|c| c.label == "static name = fn(…) -> … { … };")
        .expect("the function shape");
    assert_eq!(item.filter_text, "static fn");
    assert_eq!(item.kind, crate::CompletionItemKind::Snippet);
    let crate::InsertText::Snippet { snippet, .. } = item.text_edit.insert else {
        panic!("a shape is a snippet");
    };
    assert_eq!(
        snippet,
        r#"static ${1:name} = fn(${2:param}: ${3:Type}) -> ${4:()} {
    $0
};"#
    );
}

#[test]
fn completions_struct_and_enum_at_item_position_reach_the_type_shapes() {
    let (analysis, _file, pos) = fixture("struct$0");
    let item = analysis
        .completions(pos)
        .into_iter()
        .find(|c| c.label == "type Name = struct { … };")
        .expect("the record type shape");
    assert_eq!(item.filter_text, "type struct");
}

#[test]
fn completions_item_shapes_follow_their_keyword_most_likely_first() {
    // Typing `st` keeps the bare keyword first, then its shapes in the
    // order a `static` is most often written.
    let (analysis, _file, pos) = fixture("st$0");
    let statics: Vec<_> = analysis
        .completions(pos)
        .into_iter()
        .filter(|c| c.filter_text.starts_with("static"))
        .map(|c| c.label)
        .collect();
    assert_eq!(
        statics,
        [
            "static",
            "static name = fn(…) -> … { … };",
            "static name = value;",
            "static name: Type = value;",
            "static name = fn { … };",
        ]
    );
}

#[test]
fn completions_item_shapes_indent_from_the_items_line() {
    // The body line and the closing `};` carry the item line's own indentation.
    let crate::InsertText::Snippet { snippet, .. } =
        completion_insert("  stat$0", "static name = fn { … };")
    else {
        panic!("a shape is a snippet");
    };
    assert_eq!(
        snippet,
        r#"static ${1:name} = fn {
      $0
  };"#
    );
}

#[test]
fn completions_item_shapes_keep_a_hard_tab_indentation() {
    // A hard-tab line keeps its tab; only the added level is spaces. The
    // expectation escapes its tabs, which a raw string would hide.
    let crate::InsertText::Snippet { snippet, .. } =
        completion_insert("\tstat$0", "static name = fn { … };")
    else {
        panic!("a shape is a snippet");
    };
    assert_eq!(snippet, "static ${1:name} = fn {\n\t    $0\n\t};");
}

#[test]
fn completions_after_markers_no_shape_starts_with_offer_only_static() {
    // `extern unsafe` is refused and no shape's rest can mend it, so only the
    // bare keyword is offered. The same goes for a second marker.
    for text in [
        r#"extern(struct { lib = "c" }) unsafe $0"#,
        r#"unsafe extern(struct { lib = "c" }) export $0"#,
        r#"unsafe extern(struct { lib = "c" }) extern $0"#,
    ] {
        check_completions(
            text,
            expect_test::expect![[r#"
                static Keyword
            "#]],
        );
    }
}

#[test]
fn completions_after_a_marker_offer_the_rest_of_its_shape() {
    // Typed word by word, a marked item still shows its template: the
    // marker already written is left out.
    assert_eq!(
        completion_insert(
            "unsafe $0",
            r#"extern(struct { lib = "…" }) static name: fn(…) -> …;"#
        ),
        crate::InsertText::Snippet {
            snippet: r#"extern(struct { lib = "${1:lib}" }) static ${2:name}: fn(${3:Type}) -> ${4:()};$0"#
                .to_owned(),
            plain: r#"extern(struct { lib = "lib" }) static name: fn(Type) -> ();"#.to_owned(),
        }
    );
    assert_eq!(
        completion_insert(
            r#"unsafe extern(struct { lib = "c" }) $0"#,
            "static name: fn(…) -> …;"
        ),
        crate::InsertText::Snippet {
            snippet: "static ${2:name}: fn(${3:Type}) -> ${4:()};$0".to_owned(),
            plain: "static name: fn(Type) -> ();".to_owned(),
        }
    );
    check_completions(
        r#"unsafe export("run") $0"#,
        expect_test::expect![[r#"
            static Keyword
            static name = fn { … }; Snippet (an exported function)
        "#]],
    );
}

#[test]
fn completions_after_extern_offer_the_one_keyword_that_may_follow() {
    // `extern` is a marker on a `static`, not an item kind of its own, so
    // there is exactly one thing that can come next. Its shape's rest would
    // leave the marker without its list, so it is not offered.
    for text in ["extern $0", "unsafe extern $0", "unsafe export $0"] {
        check_completions(
            text,
            expect_test::expect![[r#"
                static Keyword
            "#]],
        );
    }
}

#[test]
fn completions_after_the_vouch_marker_offer_the_items_it_vouches_for() {
    // After `unsafe` at item position, only `extern` and `export` are offered.
    check_completions(
        "unsafe $0",
        expect_test::expect![[r#"
            export Keyword
            export("…") static name = fn { … }; Snippet (an exported function)
            extern Keyword
            extern(struct { lib = "…" }) static name: fn(…) -> …; Snippet (an extern function)
        "#]],
    );
}

#[test]
fn completing_extern_writes_the_provider_list_but_never_the_vouch() {
    // Every `extern` item names its provider, so the marker comes with the
    // parentheses to write it in. The `unsafe` vouch stays the user's.
    let extern_snippet = crate::InsertText::Snippet {
        snippet: "extern(struct { lib = \"$1\" }) static $0".to_owned(),
        plain: "extern".to_owned(),
    };
    assert_eq!(completion_insert("unsafe $0", "extern"), extern_snippet);
    assert_eq!(completion_insert("$0", "extern"), extern_snippet);
}

#[test]
fn completions_typed_prefix_still_classifies_and_edit_covers_the_prefix() {
    let (analysis, _file, pos) = fixture(
        r#"
static main = fn {
    let price = 1;
    pri$0
};
"#,
    );
    let items = analysis.completions(pos);
    let local = items
        .iter()
        .find(|c| c.label == "price")
        .expect("`price` offered even though only `pri` was typed — filtering is client-side");
    // `pri` sits right before the cursor; the edit replaces exactly that,
    // not the identifier that would follow it if there were one.
    let prefix_start = pos.offset - syntax::TextSize::new(3);
    assert_eq!(local.text_edit.range.start(), prefix_start);
    assert_eq!(local.text_edit.range.end(), pos.offset);
}

#[test]
fn completions_cursor_mid_identifier_of_an_existing_name() {
    let (analysis, _file, pos) = fixture(
        r#"
static main = fn {
    let abc = 1;
    print(ab$0c);
};
"#,
    );
    let items = analysis.completions(pos);
    assert!(
        items.iter().any(|c| c.label == "abc"),
        "still classifies as expression position and offers the shadowed-over local"
    );
    let edited = items.iter().find(|c| c.label == "abc").unwrap();
    // Only `ab` (the part before the cursor) is replaced; the `c` that
    // follows is left alone.
    let prefix_start = pos.offset - syntax::TextSize::new(2);
    assert_eq!(edited.text_edit.range.start(), prefix_start);
    assert_eq!(edited.text_edit.range.end(), pos.offset);
}

#[test]
fn completions_inside_a_string_literal_is_empty() {
    let (analysis, _file, pos) = fixture(r#"static main = fn { print("hi $0"); };"#);
    assert_eq!(analysis.completions(pos), Vec::new());
}

#[test]
fn completions_inside_a_comment_is_empty() {
    let (analysis, _file, pos) = fixture("// hi $0\nstatic main = fn { 1 };");
    assert_eq!(analysis.completions(pos), Vec::new());
}

#[test]
fn a_block_comment_offers_no_completions_and_no_hover() {
    // `/* */` shares `COMMENT` with `//` (see `highlights_block_comments_as_comments`),
    // so both already inherit their host feature's comment exclusion with
    // no code of their own — completions via the `SyntaxKind::COMMENT`
    // check in `completions.rs`, hover by construction (it only ever
    // looks for an `IDENT` token, which a comment position never is).
    // Pinned so that stays true.
    let (analysis, _file, pos) = fixture("static main = fn { /* hi $0 */ 1 };");
    assert_eq!(analysis.completions(pos), Vec::new());
    assert_eq!(analysis.hover(pos), None);
}

// ---- field access ----

#[test]
fn completions_dot_field_access_on_record_local() {
    check_completions(
        r#"
static f = fn {
    let p: struct { x: usize, y: usize } = struct { x = 1, y = 2 };
    p.$0
};
"#,
        expect_test::expect![[r#"
            x Field (usize)
            y Field (usize)
        "#]],
    );
}

#[test]
fn completions_dot_in_a_field_written_name_colon_value_completes_the_receiver() {
    // `x: p.` is the retired construction spelling. It parses as a value,
    // so the dot completes `p`, not the half-written literal itself.
    check_completions(
        r#"
type Point = struct { x: usize, y: usize };
static f = fn (p: Point) -> Point {
    Point(struct { x: p.$0 })
};
"#,
        expect_test::expect![[r#"
            x Field (usize)
            y Field (usize)
        "#]],
    );
}

#[test]
fn completions_dot_field_access_through_named_type_erasure() {
    check_completions(
        r#"
type Point = struct { x: usize, y: usize };
static f = fn (p: Point) {
    p.$0
};
"#,
        expect_test::expect![[r#"
            x Field (usize)
            y Field (usize)
        "#]],
    );
}

#[test]
fn completions_dot_field_access_chained() {
    check_completions(
        r#"
type Inner = struct { z: usize };
type Outer = struct { inner: Inner };
static f = fn (o: Outer) {
    o.inner.$0
};
"#,
        expect_test::expect![[r#"
            z Field (usize)
        "#]],
    );
}

#[test]
fn completions_dot_field_access_non_record_receiver_is_empty() {
    check_completions(
        r#"
static f = fn (n: usize) {
    n.$0
};
"#,
        expect_test::expect![[r#"
            into Function (fn(usize) -> T)
            try_into Function (fn(usize) -> Result::<T, OutOfRange>)
        "#]],
    );
}

#[test]
fn completions_dot_field_access_unknown_receiver_is_empty() {
    check_completions(
        r#"
static f = fn {
    nope.$0
};
"#,
        expect_test::expect![""],
    );
}

#[test]
fn completions_dot_offers_the_builtin_member_of_str() {
    // `next_char` is reachable only through the dot, so the dot is where
    // it has to be discoverable. Rendered with its real type, `str` last —
    // the dot-callable shape (TR01), the way the call checks.
    check_completions(
        r#"
static f = fn (s: str) {
    s.$0
};
"#,
        expect_test::expect![[r#"
            len Function (fn(str) -> usize)
            next_char Function (fn(str, usize) -> NextChar)
        "#]],
    );
}

#[test]
fn completions_dot_offers_the_builtin_members_of_a_raw_pointer() {
    check_completions(
        r#"
static f = fn (p: u8.&raw) {
    p.$0
};
"#,
        expect_test::expect![[r#"
            cast Function (fn(u8.&raw) -> T.&raw)
            expose Function (fn(u8.&raw) -> usize)
            with_addr Function (unsafe fn(u8.&raw, u8.&raw) -> u8.&raw)
        "#]],
    );
}

#[test]
fn completions_dot_skips_a_builtin_member_a_trait_member_shadows() {
    // `s.next_char(i)` resolves to `Scan::next_char`, so the builtin row would
    // write a call that never reaches it.
    check_completions(
        r#"
trait Scan = requires {
    next_char: fn(Self, usize) -> usize;
} with {
    impl str {
        next_char = fn(_s: Self, i: usize) -> usize { i };
    }
};
static f = fn (s: str) {
    s.$0
};
"#,
        expect_test::expect![[r#"
            next_char Function (fn(str, usize) -> usize)
            len Function (fn(str) -> usize)
        "#]],
    );
}

#[test]
fn completions_dot_keeps_a_builtin_member_the_trait_member_leaves_owned() {
    // `Scan::next_char` borrows `Self`, so the owned `s.next_char(i)` still
    // reaches the builtin; `s.&.next_char(i)` reaches the trait member.
    check_completions_applied(
        r#"
trait Scan = requires {
    next_char: fn::<@a>(Self.&::<@a>, usize) -> usize;
} with {
    impl str {
        next_char = fn::<@a>(_s: Self.&::<@a>, i: usize) -> usize { i };
    }
};
static f = fn (s: str) {
    s.$0
};
"#,
        expect_test::expect![[r#"
            fn(str.&::<@a>, usize) -> usize: s.&.next_char($1)
            fn(str) -> usize: s.len()
            fn(str, usize) -> NextChar: s.next_char($1)
        "#]],
    );
}

#[test]
fn completions_are_suppressed_inside_a_character_literal() {
    // A half-typed `'` is a CHAR token, so without this the list would pop
    // open on the keystroke after the apostrophe — the same suppression a
    // string and a comment get.
    check_completions(
        r#"
static f = fn () {
    let c = '$0';
};
"#,
        expect_test::expect![""],
    );
}

// ---- `::` second segment (member completions) ----

#[test]
fn completions_variant_segment_expression_position() {
    check_completions(
        r#"
type Shape = enum { Circle(usize), Point };
static f = fn {
    Shape::$0
};
"#,
        expect_test::expect![[r#"
            Circle EnumMember (Circle(usize))
            Point EnumMember (Point)
        "#]],
    );
}

#[test]
fn completions_variant_segment_type_position_offers_nothing() {
    // A variant is a value, never a type: nothing to offer after `Shape::`
    // in an annotation.
    check_completions(
        r#"
type Shape = enum { Circle(usize), Point };
static f = fn (s: Shape::$0) {};
"#,
        expect_test::expect![[""]],
    );
}

#[test]
fn completions_variant_segment_after_struct_type_is_empty() {
    check_completions(
        r#"
type Point = struct { x: usize };
static f = fn {
    Point::$0
};
"#,
        expect_test::expect![""],
    );
}

// ---- record-literal field names ----

#[test]
fn completions_record_literal_missing_fields_excludes_already_written() {
    check_completions(
        r#"
type Point = struct { x: usize, y: usize };
static f = fn {
    Point(struct { x = 1, $0 })
};
"#,
        expect_test::expect![[r#"
            y Field (usize)
        "#]],
    );
}

#[test]
fn completions_record_literal_matching_local_ranked_first() {
    check_completions(
        r#"
type Point = struct { x: usize, y: usize };
static f = fn {
    let y = 5;
    Point(struct { x = 1, $0 })
};
"#,
        expect_test::expect![[r#"
            y Variable ({number})
            y Field (usize)
        "#]],
    );
}

#[test]
fn completions_record_literal_annotated_let_context() {
    check_completions(
        r#"
type Point = struct { x: usize, y: usize };
static f = fn {
    let p: Point = struct { $0 };
};
"#,
        expect_test::expect![[r#"
            x Field (usize)
            y Field (usize)
        "#]],
    );
}

#[test]
fn completions_record_literal_no_expectation_fallback_is_expression_position() {
    // No construction head, no type annotation: the record's shape says
    // nothing here, so this falls back to ordinary expression-position
    // candidates rather than going silent.
    check_has_completion(
        r#"
static f = fn {
    let p = struct { $0 };
};
"#,
        "if",
    );
    check_no_completion(
        r#"
static f = fn {
    let p = struct { $0 };
};
"#,
        "let",
    );
}

// ---- `type X = …` RHS ----

#[test]
fn completions_type_item_rhs_offers_exactly_struct_and_enum() {
    check_completions(
        "type X = $0;",
        expect_test::expect![[r#"
            enum Keyword
            struct Keyword
        "#]],
    );
}

// ---- trailing clauses and `trait` RHS ----

#[test]
fn completions_trait_rhs_offers_requires() {
    check_completions(
        "trait Shape = $0",
        expect_test::expect![[r#"
            requires Keyword
        "#]],
    );
    check_completions(
        "trait Shape = req$0",
        expect_test::expect![[r#"
            requires Keyword
        "#]],
    );
    assert_eq!(
        completion_insert("trait Shape = $0", "requires"),
        crate::InsertText::Snippet {
            snippet: "requires $0".to_owned(),
            plain: "requires".to_owned(),
        }
    );
}

#[test]
fn completions_after_a_braced_type_lead_with_its_clauses_on_the_same_line() {
    check_completions(
        "type Point = struct { x: usize } $0",
        expect_test::expect![[r#"
            with Keyword
            with { impl … { … } } Snippet (an impl block)
            only move Keyword
            const Keyword
            const NAME: Type = value; Snippet (an annotated constant)
            const NAME = value; Snippet (a constant)
            export Keyword
            export("…") static name = fn { … }; Snippet (an exported function)
            extern Keyword
            extern(struct { lib = "…" }) static name: fn(…) -> …; Snippet (an extern function)
            static Keyword
            static name = fn(…) -> … { … }; Snippet (a function)
            static name = value; Snippet (a value)
            static name: Type = value; Snippet (an annotated value)
            static name = fn { … }; Snippet (a function without parameters)
            trait Keyword
            trait Name = requires { … }; Snippet (a trait)
            type Keyword
            type Name = struct { … }; Snippet (a record type)
            type Name = enum { … }; Snippet (an enum type)
            type Name = struct { … } with { … }; Snippet (a record type with members)
            type Name = struct::<T> { … }; Snippet (a generic record type)
            use Keyword
            use file::name; Snippet (an import)
            use file::{a, b}; Snippet (several imports)
        "#]],
    );
    assert_eq!(
        completion_insert("type Point = struct { x: usize } w$0", "with"),
        crate::InsertText::Snippet {
            snippet: "with $0".to_owned(),
            plain: "with".to_owned(),
        }
    );
    assert_eq!(
        completion_insert("type Point = struct { x: usize } $0", "only move"),
        crate::InsertText::Plain("only move".to_owned())
    );
}

#[test]
fn completions_after_a_braced_type_on_a_later_line_rank_clauses_as_keywords() {
    check_completions(
        r#"
type Point = struct { x: usize }
$0"#,
        expect_test::expect![[r#"
            const Keyword
            const NAME: Type = value; Snippet (an annotated constant)
            const NAME = value; Snippet (a constant)
            export Keyword
            export("…") static name = fn { … }; Snippet (an exported function)
            extern Keyword
            extern(struct { lib = "…" }) static name: fn(…) -> …; Snippet (an extern function)
            only move Keyword
            static Keyword
            static name = fn(…) -> … { … }; Snippet (a function)
            static name = value; Snippet (a value)
            static name: Type = value; Snippet (an annotated value)
            static name = fn { … }; Snippet (a function without parameters)
            trait Keyword
            trait Name = requires { … }; Snippet (a trait)
            type Keyword
            type Name = struct { … }; Snippet (a record type)
            type Name = enum { … }; Snippet (an enum type)
            type Name = struct { … } with { … }; Snippet (a record type with members)
            type Name = struct::<T> { … }; Snippet (a generic record type)
            use Keyword
            use file::name; Snippet (an import)
            use file::{a, b}; Snippet (several imports)
            with Keyword
            with { impl … { … } } Snippet (an impl block)
        "#]],
    );
}

#[test]
fn completions_after_a_with_group_offer_another() {
    check_completions(
        "type Point = struct { x: usize } with { impl Self { } } $0",
        expect_test::expect![[r#"
            with Keyword
            with { impl … { … } } Snippet (an impl block)
            only move Keyword
            const Keyword
            const NAME: Type = value; Snippet (an annotated constant)
            const NAME = value; Snippet (a constant)
            export Keyword
            export("…") static name = fn { … }; Snippet (an exported function)
            extern Keyword
            extern(struct { lib = "…" }) static name: fn(…) -> …; Snippet (an extern function)
            static Keyword
            static name = fn(…) -> … { … }; Snippet (a function)
            static name = value; Snippet (a value)
            static name: Type = value; Snippet (an annotated value)
            static name = fn { … }; Snippet (a function without parameters)
            trait Keyword
            trait Name = requires { … }; Snippet (a trait)
            type Keyword
            type Name = struct { … }; Snippet (a record type)
            type Name = enum { … }; Snippet (an enum type)
            type Name = struct { … } with { … }; Snippet (a record type with members)
            type Name = struct::<T> { … }; Snippet (a generic record type)
            use Keyword
            use file::name; Snippet (an import)
            use file::{a, b}; Snippet (several imports)
        "#]],
    );
}

#[test]
fn completions_after_a_braced_trait_offer_with_but_not_only() {
    check_completions(
        "trait Shape = requires { area: fn(Self) -> usize } $0",
        expect_test::expect![[r#"
            with Keyword
            with { impl … { … } } Snippet (an impl block)
            const Keyword
            const NAME: Type = value; Snippet (an annotated constant)
            const NAME = value; Snippet (a constant)
            export Keyword
            export("…") static name = fn { … }; Snippet (an exported function)
            extern Keyword
            extern(struct { lib = "…" }) static name: fn(…) -> …; Snippet (an extern function)
            static Keyword
            static name = fn(…) -> … { … }; Snippet (a function)
            static name = value; Snippet (a value)
            static name: Type = value; Snippet (an annotated value)
            static name = fn { … }; Snippet (a function without parameters)
            trait Keyword
            trait Name = requires { … }; Snippet (a trait)
            type Keyword
            type Name = struct { … }; Snippet (a record type)
            type Name = enum { … }; Snippet (an enum type)
            type Name = struct { … } with { … }; Snippet (a record type with members)
            type Name = struct::<T> { … }; Snippet (a generic record type)
            use Keyword
            use file::name; Snippet (an import)
            use file::{a, b}; Snippet (several imports)
        "#]],
    );
}

#[test]
fn completions_after_a_closed_item_offer_no_clauses() {
    check_no_completion(
        r#"
type Point = struct { x: usize };
$0"#,
        "with",
    );
    check_no_completion(
        r#"
static n = 1;
$0"#,
        "with",
    );
    check_no_completion("static f = fn { } $0", "with");
}

#[test]
fn completions_in_a_with_group_offer_impl() {
    check_completions(
        "type Point = struct { x: usize } with { $0 }",
        expect_test::expect![[r#"
            impl Self { … } Snippet
            impl Keyword
        "#]],
    );
    check_completions(
        "type Point = struct { x: usize } with { impl Self { } i$0 }",
        expect_test::expect![[r#"
            impl Self { … } Snippet
            impl Keyword
        "#]],
    );
}

#[test]
fn completions_in_a_with_group_offer_an_impl_block_per_head() {
    // On a type: `impl Self` and each implementable trait, as whole blocks.
    check_completions(
        r#"
trait Shape = requires { }
type Point = struct { x: usize } with { $0 }
"#,
        expect_test::expect![[r#"
            impl Self { … } Snippet
            impl Shape { … } Snippet
            impl Keyword
        "#]],
    );
}

#[test]
fn completions_in_a_trait_with_group_offer_a_block_per_implementing_type() {
    // The blocks are exactly the heads `impl ` would offer, each wrapped.
    let blocks = |text: &str| -> Vec<String> {
        let (analysis, _file, pos) = fixture(text);
        analysis
            .completions(pos)
            .into_iter()
            .filter(|c| c.kind == crate::CompletionItemKind::Snippet)
            .map(|c| c.label)
            .collect()
    };
    let heads = |text: &str| -> Vec<String> {
        let (analysis, _file, pos) = fixture(text);
        analysis
            .completions(pos)
            .into_iter()
            .map(|c| format!("impl {} {{ … }}", c.label))
            .collect()
    };
    let in_group = r#"
type Point = struct { x: usize };
trait Shape = requires { } with { $0 }
"#;
    let after_impl = r#"
type Point = struct { x: usize };
trait Shape = requires { } with { impl $0 }
"#;
    let blocks = blocks(in_group);
    assert!(
        blocks.contains(&"impl Point { … }".to_owned()),
        "{blocks:?}"
    );
    assert_eq!(blocks, heads(after_impl));
}

#[test]
fn completions_in_a_reserved_with_group_offer_nothing() {
    // A generic trait's chain is reserved: every impl in it is refused.
    check_completions(
        "trait Shape = requires::<T> { } with { $0 }",
        expect_test::expect![""],
    );
}

#[test]
fn completions_in_a_binder_group_offer_nothing() {
    // `with::<U> { … }` is itself refused, so no `impl` goes in it either.
    check_completions(
        "type Point = struct { x: usize } with::<U> { $0 };",
        expect_test::expect![""],
    );
}

#[test]
fn completions_impl_block_indents_from_the_slots_line() {
    let insert = completion_insert(
        r#"
trait Shape = requires { }
type Point = struct { x: usize } with {
    $0
}
"#,
        "impl Shape { … }",
    );
    let crate::InsertText::Snippet { snippet, .. } = insert else {
        panic!("an impl block is a snippet");
    };
    assert_eq!(
        snippet,
        r#"impl Shape {
        $0
    }"#
    );
}

/// The `with` shape completed at the fixture's cursor; its plain spelling,
/// followed by `;`, must complete the item into one that parses.
fn with_shape(fixture: &str) -> String {
    let crate::InsertText::Snippet { snippet, plain } =
        completion_insert(fixture, "with { impl … { … } }")
    else {
        panic!("the with shape is a snippet");
    };
    let item = fixture.replace("$0", &plain) + ";";
    let errors: Vec<_> = syntax::parse(&item)
        .errors()
        .iter()
        .map(|e| e.message.clone())
        .collect();
    assert!(errors.is_empty(), "`{item}`: {errors:?}");
    snippet
}

#[test]
fn completions_with_shape_on_a_type_writes_one_impl_self_member() {
    assert_eq!(
        with_shape("type Point = struct { x: usize } $0"),
        r#"with {
    impl Self {
        ${1:member} = fn(${2:s}: Self) -> ${3:()} {
            $0
        };
    }
}"#
    );
    // Indented: every continuation line carries the item line's indentation.
    assert_eq!(
        with_shape("  type Point = struct { x: usize } $0"),
        r#"with {
      impl Self {
          ${1:member} = fn(${2:s}: Self) -> ${3:()} {
              $0
          };
      }
  }"#
    );
}

#[test]
fn completions_with_shape_on_a_trait_writes_an_empty_impl() {
    // The trait names the members, so none is made up.
    assert_eq!(
        with_shape("trait Shape = requires { area: fn(Self) -> usize; } $0"),
        r#"with {
    impl ${1:Type} {
        $0
    }
}"#
    );
}

#[test]
fn completions_after_a_generic_trait_offer_no_with() {
    // Its `with` chain is reserved: a group there could only stay empty.
    check_no_completion("trait Conv = requires::<T> { } $0", "with { impl … { … } }");
    check_no_completion("trait Conv = requires::<T> { } $0", "with");
    check_has_completion("trait Conv = requires::<T> { } $0", "static");
}

#[test]
fn completions_impl_head_on_a_type_offers_self_then_traits() {
    // `impl Self` (own members) or `impl Trait`: no other type can head an
    // impl in a type's group. A generic trait is reserved, so `Conv` is not
    // offered.
    check_completions(
        r#"
trait Shape = requires { }
trait Conv = requires::<T> { }
type Point = struct { x: usize } with { impl $0 }
"#,
        expect_test::expect![[r#"
            Self Keyword
            Shape Trait
        "#]],
    );
}

#[test]
fn completions_impl_head_on_a_generic_type_offers_only_self() {
    // Trait impls on a generic type are reserved.
    check_completions(
        r#"
trait Shape = requires { }
type Wrap = struct::<T> { x: T } with { impl $0 }
"#,
        expect_test::expect![[r#"
            Self Keyword
        "#]],
    );
}

#[test]
fn completions_impl_head_on_a_trait_offers_named_types() {
    // The head names the implementer: a builtin scalar or a non-generic
    // type. No `Self`, no type keywords, and no generic type (`Wrap`,
    // `AllocResult`): impls for those are reserved.
    check_completions(
        r#"
type Point = struct { x: usize }
type Wrap = struct::<T> { x: T }
trait Shape = requires { } with { impl $0 }
"#,
        expect_test::expect![[r#"
            NextChar Enum (enum { Char(char, usize), End })
            OutOfRange Struct (struct {})
            Point Struct (struct { x: usize })
            ReadLineResult Enum (enum { Line(str), End })
            Utf8Result Enum (enum { Ok(str), Err })
            bool Struct
            char Struct
            i16 Struct
            i32 Struct
            i64 Struct
            i8 Struct
            isize Struct
            str Struct
            string Struct
            u16 Struct
            u32 Struct
            u64 Struct
            u8 Struct
            usize Struct
        "#]],
    );
}

#[test]
fn completions_impl_head_in_reserved_territory_offers_nothing() {
    // A generic trait's chain is reserved: no head is valid there, so no
    // type keywords either.
    check_completions(
        "trait Shape = requires::<T> { } with { impl $0 }",
        expect_test::expect![""],
    );
}

#[test]
fn completions_bound_offers_traits_then_forget() {
    // A bound is a bare trait name or the `forget` capability: no types,
    // no builtins, no type keywords. A generic trait is reserved, so
    // `Conv` is not offered.
    check_completions(
        r#"
trait Show = requires { }
trait Conv = requires::<T> { }
type Point = struct { x: usize }
static f = fn::<T: $0>(x: T) -> usize { 1 };
"#,
        expect_test::expect![[r#"
            Show Trait
            Fn Keyword
            forget Keyword
        "#]],
    );
}

#[test]
fn completions_bound_with_a_prefix_offers_traits() {
    check_completions(
        r#"
trait Show = requires { }
static f = fn::<T: Sh$0>(x: T) -> usize { 1 };
"#,
        expect_test::expect![[r#"
            Show Trait
            Fn Keyword
            forget Keyword
        "#]],
    );
}

#[test]
fn completions_bound_after_plus_skips_bounds_already_written() {
    check_completions(
        r#"
trait Show = requires { }
trait Eq = requires { }
static f = fn::<T: Show + forget + $0>(x: T) -> usize { 1 };
"#,
        expect_test::expect![[r#"
            Eq Trait
            Fn Keyword
        "#]],
    );
}

#[test]
fn completions_bound_in_a_second_param_offers_traits() {
    check_completions(
        r#"
trait Show = requires { }
static f = fn::<T: Show, U: $0>(x: T, y: U) -> usize { 1 };
"#,
        expect_test::expect![[r#"
            Show Trait
            Fn Keyword
            forget Keyword
        "#]],
    );
}

#[test]
fn completions_bound_in_a_struct_binder_offers_nothing() {
    // A `type` declaration's binder: bounded type declarations are reserved.
    check_completions(
        r#"
trait Show = requires { }
type Wrap = struct::<T: $0> { x: T }
"#,
        expect_test::expect![""],
    );
}

#[test]
fn completions_bound_in_an_enum_binder_offers_nothing() {
    // A `type` declaration's binder: bounded type declarations are reserved.
    check_completions(
        r#"
trait Show = requires { }
type Opt = enum::<T: $0> { Some(T), None }
"#,
        expect_test::expect![""],
    );
}

#[test]
fn completions_bound_in_a_supertrait_clause_offers_nothing() {
    // Supertrait clauses are reserved.
    check_completions(
        r#"
trait Show = requires { }
trait Ord = requires Self: $0 { }
"#,
        expect_test::expect![""],
    );
}

#[test]
fn completions_bound_in_a_requires_binder_offers_nothing() {
    // Generic traits are reserved.
    check_completions(
        r#"
trait Show = requires { }
trait Ord = requires::<T: $0> { }
"#,
        expect_test::expect![""],
    );
}

#[test]
fn completions_bound_in_a_with_binder_offers_nothing() {
    // `with::<…>` binders are reserved.
    check_completions(
        r#"
trait Show = requires { }
type Point = struct { x: usize } with::<T: $0> { }
"#,
        expect_test::expect![""],
    );
}

#[test]
fn completions_bound_in_a_with_clause_offers_nothing() {
    // `with` clauses are reserved.
    check_completions(
        r#"
trait Show = requires { }
type Point = struct { x: usize } with T: $0 { }
"#,
        expect_test::expect![""],
    );
}

#[test]
fn completions_after_a_ceiling_offer_with_but_no_second_ceiling() {
    check_completions(
        "type Res = struct { n: usize } only move $0",
        expect_test::expect![[r#"
            with Keyword
            with { impl … { … } } Snippet (an impl block)
            const Keyword
            const NAME: Type = value; Snippet (an annotated constant)
            const NAME = value; Snippet (a constant)
            export Keyword
            export("…") static name = fn { … }; Snippet (an exported function)
            extern Keyword
            extern(struct { lib = "…" }) static name: fn(…) -> …; Snippet (an extern function)
            static Keyword
            static name = fn(…) -> … { … }; Snippet (a function)
            static name = value; Snippet (a value)
            static name: Type = value; Snippet (an annotated value)
            static name = fn { … }; Snippet (a function without parameters)
            trait Keyword
            trait Name = requires { … }; Snippet (a trait)
            type Keyword
            type Name = struct { … }; Snippet (a record type)
            type Name = enum { … }; Snippet (an enum type)
            type Name = struct { … } with { … }; Snippet (a record type with members)
            type Name = struct::<T> { … }; Snippet (a generic record type)
            use Keyword
            use file::name; Snippet (an import)
            use file::{a, b}; Snippet (several imports)
        "#]],
    );
    check_no_completion(
        "type Res = struct { n: usize } only move with { impl Self { } } $0",
        "only move",
    );
}

// ---- type-directed ranking ----

#[test]
fn completions_type_ranking_exact_local_above_mismatched_local() {
    // The typed prefix `s` sits in an annotated `let`'s initializer, so
    // the position expects `str`: the `str` local ranks tier 0, `panic`
    // (returns `!`) tier 1 via its return type, everything else tier 2 in
    // the usual provenance order — the mismatched `usize` local included.
    check_completions_head(
        r#"
static main = fn (s: str, n: usize) {
    let want: str = s$0;
};
"#,
        4,
        expect_test::expect![[r#"
            s Variable (str)
            panic Function (fn(str) -> !)
            str_from_utf8_unchecked Function (unsafe fn(u8.&raw, usize) -> str)
            n Variable (usize)
        "#]],
    );
}

#[test]
fn completions_type_ranking_matching_return_type_above_mismatched() {
    // `g` resolves to nothing, but the *position* (an annotated `let`'s
    // initializer) still expects `str`: `get_s`'s call would satisfy it
    // (tier 1, like `panic`), `get_n`'s wouldn't (tier 2).
    check_completions_head(
        r#"
static get_s: fn() -> str = fn () -> str { "s" };
static get_n: fn() -> usize = fn () -> usize { 1 };
static main = fn {
    let x: str = g$0;
};
"#,
        4,
        expect_test::expect![[r#"
            get_s Function (fn() -> str)
            panic Function (fn(str) -> !)
            str_from_utf8_unchecked Function (unsafe fn(u8.&raw, usize) -> str)
            get_n Function (fn() -> usize)
        "#]],
    );
}

#[test]
fn completions_rank_a_safe_fn_under_an_unsafe_fn_expectation() {
    // The THIRD consumer of the convertibility question, after the two
    // check sites. A safe `fn` is legal in an `unsafe fn` position, so the
    // ranker must say so — `hir::widens_to` is the one home it asks, which
    // is why that edge was added there and not re-derived here.
    check_completions_head(
        r#"
static helper: fn(usize) -> usize = fn (n: usize) -> usize { n };
static other: fn(usize) -> str = fn (n: usize) -> str { "s" };
static main = fn {
    let f: unsafe fn(usize) -> usize = $0;
};
"#,
        4,
        expect_test::expect![[r#"
            helper Function (fn(usize) -> usize)
            panic Function (fn(str) -> !)
            main Function (fn())
            other Function (fn(usize) -> str)
        "#]],
    );
}

#[test]
fn completions_type_ranking_fn_typed_expectation_ranks_the_fn_itself_exact() {
    // Under a `fn`-typed expectation the matching function is tier 0 as a
    // *value* (passing it, not calling it); `panic` still reaches tier 1
    // through its `!` return, everything else stays tier 2.
    check_completions_head(
        r#"
static helper: fn() -> usize = fn () -> usize { 1 };
static main = fn {
    let f: fn() -> usize = h$0;
};
"#,
        3,
        expect_test::expect![[r#"
            helper Function (fn() -> usize)
            panic Function (fn(str) -> !)
            main Function (fn())
        "#]],
    );
}

#[test]
fn completions_type_ranking_fresh_hole_after_annotated_let_eq() {
    // No prefix at all: `let x: Foo = |` lowers the absent initializer as
    // a `Missing` expression checked against the annotation — the one
    // no-prefix shape `expected_type_at` can prove. The `Point`-typed
    // local ranks tier 0 over the `usize` one.
    check_completions_head(
        r#"
type Point = struct { x: usize };
static main = fn (p: Point, n: usize) {
    let q: Point = $0;
};
"#,
        5,
        expect_test::expect![[r#"
            p Variable (Point)
            Point Struct (struct { x: usize })
            panic Function (fn(str) -> !)
            n Variable (usize)
            main Function (fn(Point, usize))
        "#]],
    );
}

#[test]
fn completions_type_ranking_variant_under_enum_expectation() {
    // A variant candidate under its own enum's expectation: a payload-less
    // one IS a value of the enum (tier 0), a payload-carrying one is a
    // constructor whose call produces one (tier 1). Both outrank every
    // unrankable/mismatching (tier 2) item.
    let (analysis, _file, pos) = fixture(
        r#"
type Shape = enum { Circle(usize), Square };
static main = fn {
    let s: Shape = Shape::C$0;
};
"#,
    );
    let items = analysis.completions(pos);
    let circle = items
        .iter()
        .find(|c| c.label == "Circle")
        .expect("Circle is offered");
    assert_eq!(circle.sort_text, "1_20_Circle");
    assert!(
        circle.sort_text.as_str() < "2_00_",
        "outranks any tier-2 item"
    );
    let square = items
        .iter()
        .find(|c| c.label == "Square")
        .expect("Square is offered");
    assert_eq!(square.sort_text, "0_20_Square");

    // Control: under a non-matching expectation the same variant is
    // tier 2 — type ranking is the expectation's doing, not the context's.
    let (analysis, _file, pos) = fixture(
        r#"
type Shape = enum { Circle(usize), Square };
static main = fn {
    let n: usize = Shape::C$0;
};
"#,
    );
    let items = analysis.completions(pos);
    let circle = items
        .iter()
        .find(|c| c.label == "Circle")
        .expect("Circle is offered");
    assert_eq!(circle.sort_text, "2_20_Circle");
}

#[test]
fn completions_type_ranking_match_arm_variants_share_one_tier() {
    // Match-arm variant candidates all share one tier (1), with
    // gold-before-covered preserved inside it and `_` staying an unranked
    // keyword.
    let (analysis, _file, pos) = fixture(
        r#"
type Shape = enum { Circle(usize), Square };
static f = fn (s: Shape) -> usize {
    match s { ::Square => 2, $0 }
};
"#,
    );
    let items = analysis.completions(pos);
    let sort_text = |label: &str| {
        items
            .iter()
            .find(|c| c.label == label)
            .unwrap_or_else(|| panic!("{label} is offered"))
            .sort_text
            .clone()
    };
    assert_eq!(sort_text("::Circle"), "1_00_::Circle", "uncovered: gold");
    assert_eq!(sort_text("::Square"), "1_20_::Square", "covered: item");
    assert_eq!(sort_text("_"), "2_40__");
}

#[test]
fn completions_type_ranking_statement_start_without_prefix_keeps_untyped_ordering() {
    // A fresh statement slot with no prefix has no provable expectation:
    // the provenance ordering (locals, items, builtins, keywords) is
    // untouched. The slot has no `ExprId` of its own, so seeing `s`
    // exercises the block walk in `locals_in_block`; `let` is offered,
    // `break` (no loop) is not.
    check_completions(
        r#"
static main = fn {
    let s = "hi";
    $0
};
"#,
        expect_test::expect![[r#"
            s Variable (str)
            main Function (fn())
            AllocResult::Err EnumMember (Err)
            AllocResult::Ok EnumMember (Ok(T.&raw))
            NextChar::Char EnumMember (Char(char, usize))
            NextChar::End EnumMember (End)
            ReadLineResult::End EnumMember (End)
            ReadLineResult::Line EnumMember (Line(str))
            Result::Err EnumMember (Err(E))
            Result::Ok EnumMember (Ok(T))
            Utf8Result::Err EnumMember (Err)
            Utf8Result::Ok EnumMember (Ok(str))
            OutOfRange Struct (struct {})
            add Function (unsafe fn::<T>(T.&raw, usize) -> T.&raw)
            alloc_array Function (fn::<T>(usize) -> AllocResult::<T>)
            copy Function (unsafe fn::<T>(T.&raw, T.&raw, usize))
            dangling Function (fn::<T>() -> T.&raw)
            dealloc_array Function (unsafe fn::<T>(T.&raw, usize))
            index Function (fn([T; N].&::<@a>, usize) -> T.&::<@a>)
            index_mut Function (fn([T; N].&mut::<@a>, usize) -> T.&mut::<@a>)
            offset Function (unsafe fn::<T>(T.&raw, isize) -> T.&raw)
            panic Function (fn(str) -> !)
            print Function (fn(str))
            read_line Function (fn() -> ReadLineResult)
            str_from_utf8 Function (unsafe fn(u8.&raw, usize) -> Utf8Result)
            str_from_utf8_unchecked Function (unsafe fn(u8.&raw, usize) -> str)
            const Keyword
            false Keyword
            fn Keyword
            if Keyword
            let Keyword
            loop Keyword
            match Keyword
            struct Keyword
            true Keyword
        "#]],
    );
}

#[test]
fn completions_borrow_type_in_a_parameter_ranks_an_unnamed_region_first() {
    check_completions(
        "static f = fn::<@a, @b>(x: usize.&::<@a>, y: usize.&::$0) -> usize { 0 };",
        expect_test::expect![[r#"
            ::<@b> Region (region declared in the binder `@b`)
            ::<@c> Region (new region, declared in the binder `@c`)
            ::<@a> Region (region declared in the binder `@a`)
        "#]],
    );
    // A region only the return type names is unnamed by the parameters.
    check_completions(
        "static f = fn::<@a>(x: usize.&::$0) -> usize.&::<@a> { x };",
        expect_test::expect![[r#"
            ::<@a> Region (region declared in the binder `@a`)
            ::<@b> Region (new region, declared in the binder `@b`)
        "#]],
    );
}

#[test]
fn completions_borrow_type_in_a_return_type_ranks_a_parameter_region_first() {
    check_completions(
        "static f = fn::<@a, @b>(x: usize.&::<@a>) -> usize.&::$0 { x };",
        expect_test::expect![[r#"
            ::<@a> Region (region declared in the binder `@a`)
            ::<@b> Region (region declared in the binder `@b`)
            ::<@c> Region (new region, declared in the binder `@c`)
        "#]],
    );
}

#[test]
fn completions_borrow_type_after_the_dot_offers_whole_pointers() {
    check_completions(
        "static f = fn::<@a>(x: usize.$0) -> usize { 0 };",
        expect_test::expect![[r#"
            &::<@a> Region (region declared in the binder `@a`)
            &mut::<@a> Region (region declared in the binder `@a`)
            &::<@b> Region (new region, declared in the binder `@b`)
            &mut::<@b> Region (new region, declared in the binder `@b`)
            &raw Keyword (raw pointer, which takes no region)
        "#]],
    );
    assert_eq!(
        accept_completion(
            "static f = fn::<@a>(x: usize.$0) -> usize { 0 };",
            "&mut::<@a>"
        ),
        "static f = fn::<@a>(x: usize.&mut::<@a>) -> usize { 0 };",
    );
    assert_eq!(
        accept_completion("static f = fn(x: usize.$0) -> usize { 0 };", "&::<@a>"),
        "static f = fn::<@a>(x: usize.&::<@a>) -> usize { 0 };",
    );
}

#[test]
fn completions_borrow_type_after_a_partial_head_offers_its_pointers() {
    check_completions(
        "static f = fn::<@a>(x: usize.&m$0) -> usize { 0 };",
        expect_test::expect![[r#"
            &mut::<@a> Region (region declared in the binder `@a`)
            &mut::<@b> Region (new region, declared in the binder `@b`)
        "#]],
    );
    check_completions(
        "static f = fn::<@a>(x: usize.&r$0) -> usize { 0 };",
        expect_test::expect![[r#"
            &raw Keyword (raw pointer, which takes no region)
        "#]],
    );
}

#[test]
fn completions_borrow_type_in_a_body_after_the_dot_offers_the_wildcard() {
    check_completions(
        "static a = { let n = 1; let r: usize.$0 = n.&; r.* };",
        expect_test::expect![[r#"
            &::<@_> Region (infer the region)
            &mut::<@_> Region (infer the region)
            &raw Keyword (raw pointer, which takes no region)
        "#]],
    );
}

#[test]
fn completions_after_a_binary_ampersand_offer_nothing() {
    let (analysis, _file, pos) = fixture("static f = fn(a: bool, b: bool) -> bool { a &$0 };");
    assert_eq!(analysis.completions(pos), Vec::new());
}

#[test]
fn completions_after_an_expression_dot_offer_no_turbofish_pointers() {
    for typed in ["", "&", "&m"] {
        let fixture = format!("static f = fn {{ let n = 1; let r = n.{typed}$0; }};");
        check_no_completion(&fixture, "&::<@_>");
        check_no_completion(&fixture, "&mut::<@_>");
    }
}

#[test]
fn completions_borrow_expression_offers_its_heads_without_a_turbofish() {
    check_completions(
        "static f = fn { let mut n = 1; let r = n.&$0; };",
        expect_test::expect![[r#"
            & Keyword (shared borrow)
            &mut Keyword (mutable borrow)
            &raw Keyword (raw pointer)
        "#]],
    );
    check_completions(
        "static f = fn { let mut n = 1; let r = n.&m$0; };",
        expect_test::expect![[r#"
            &mut Keyword (mutable borrow)
        "#]],
    );
    assert_eq!(
        accept_completion("static f = fn { let mut n = 1; let r = n.&m$0; };", "&mut"),
        "static f = fn { let mut n = 1; let r = n.&mut; };",
    );
    assert_eq!(
        accept_completion("static f = fn { let n = 1; let r = n.&r$0; };", "&raw"),
        "static f = fn { let n = 1; let r = n.&raw; };",
    );
}

#[test]
fn completions_borrow_type_heads_in_field_annotations() {
    // A `type` item's field and a construction field with a value both
    // annotate a type.
    check_completions(
        "type S = struct { p: usize.&r$0 };",
        expect_test::expect![[r#"
            &raw Keyword (raw pointer, which takes no region)
        "#]],
    );
    check_completions(
        "static a = { let n = 1; let s = struct { r: usize.$0 = n.& }; 0 };",
        expect_test::expect![[r#"
            &::<@_> Region (infer the region)
            &mut::<@_> Region (infer the region)
            &raw Keyword (raw pointer, which takes no region)
        "#]],
    );
}

#[test]
fn completions_dot_after_a_value_in_a_construction_field_completes_its_fields() {
    // `x: p.` with no value is the retired construction spelling: `p` is
    // the value, so its fields come, not the borrow heads.
    for typed in ["", "&"] {
        let fixture = format!(
            r#"
type Point = struct {{ x: usize, y: usize }};
static f = fn (p: Point) -> Point {{
    Point(struct {{ x: p.{typed}$0 }})
}};
"#
        );
        check_no_completion(&fixture, "&mut");
        check_no_completion(&fixture, "&raw");
        check_no_completion(&fixture, "&mut::<@_>");
        if typed.is_empty() {
            check_has_completion(&fixture, "x");
            check_has_completion(&fixture, "y");
        }
    }
}

#[test]
fn completions_dot_after_a_type_in_a_construction_field_offers_heads() {
    // The deciding name decides, as in inference: `usize.` with no value
    // written yet is a type annotation on its way to `= value`.
    for typed in ["", "&", "&m"] {
        let fixture = format!("static a = {{ let s = struct {{ r: usize.{typed}$0 }}; 0 }};");
        check_has_completion(&fixture, "&mut::<@_>");
    }
    check_has_completion(
        r#"
type P = struct { x: usize };
static a = { let s = struct { r: P.$0 }; 0 };
"#,
        "&::<@_>",
    );
}

#[test]
fn completions_borrow_type_raw_head_replaces_from_the_dot() {
    assert_eq!(
        accept_completion("static f = fn(x: usize.&r$0) -> usize { 0 };", "&raw"),
        "static f = fn(x: usize.&raw) -> usize { 0 };",
    );
}

#[test]
fn completions_borrow_type_heads_follow_the_return_type_ranking() {
    check_completions(
        "static f = fn::<@a, @b>(x: usize.&::<@a>) -> usize.$0 { x };",
        expect_test::expect![[r#"
            &::<@a> Region (region declared in the binder `@a`)
            &mut::<@a> Region (region declared in the binder `@a`)
            &::<@b> Region (region declared in the binder `@b`)
            &mut::<@b> Region (region declared in the binder `@b`)
            &::<@c> Region (new region, declared in the binder `@c`)
            &mut::<@c> Region (new region, declared in the binder `@c`)
            &raw Keyword (raw pointer, which takes no region)
        "#]],
    );
}

#[test]
fn completions_borrow_type_heads_in_a_member_signature() {
    check_completions(
        "trait Shape = requires { area: fn(Self.$0) -> usize; };",
        expect_test::expect![[r#"
            &::<@a> Region (new region, declared in the binder `@a`)
            &mut::<@a> Region (new region, declared in the binder `@a`)
            &raw Keyword (raw pointer, which takes no region)
        "#]],
    );
}

#[test]
fn completions_borrow_type_answers_every_prefix_of_the_turbofish() {
    for head in ["&", "&mut"] {
        for typed in ["", ":", "::", "::<", "::<@", "::<@a"] {
            let fixture =
                format!("static f = fn::<@a>(x: usize.{head}{typed}$0) -> usize {{ 0 }};");
            // Before the turbofish starts, the candidate rewrites the head.
            let label = match typed {
                "" => format!("{head}::<@a>"),
                _ => "::<@a>".to_owned(),
            };
            assert_eq!(
                accept_completion(&fixture, &label),
                format!("static f = fn::<@a>(x: usize.{head}::<@a>) -> usize {{ 0 }};"),
                "after {head}{typed:?}"
            );
        }
    }
}

#[test]
fn completions_borrow_type_replaces_an_editor_closed_angle() {
    for typed in ["::<", "::<@", "::<@a"] {
        let fixture = format!("static f = fn::<@a>(x: usize.&{typed}$0>) -> usize {{ 0 }};");
        assert_eq!(
            accept_completion(&fixture, "::<@a>"),
            "static f = fn::<@a>(x: usize.&::<@a>) -> usize { 0 };",
            "after {typed:?}"
        );
    }
}

#[test]
fn completions_borrow_type_fresh_region_declares_itself_in_the_binder() {
    // No binder: the region brings `::<@a>` after `fn`.
    assert_eq!(
        accept_completion("static f = fn(x: usize.&::$0) -> usize { 0 };", "::<@a>"),
        "static f = fn::<@a>(x: usize.&::<@a>) -> usize { 0 };",
    );
    // After the last region: regions come first in a binder.
    assert_eq!(
        accept_completion(
            "static f = fn::<@a, T>(x: usize.&::<@a>, y: T.&::$0) -> usize { 0 };",
            "::<@b>"
        ),
        "static f = fn::<@a, @b, T>(x: usize.&::<@a>, y: T.&::<@b>) -> usize { 0 };",
    );
    // A binder with no region: at its front.
    assert_eq!(
        accept_completion("static f = fn::<T>(x: T.&::$0) -> usize { 0 };", "::<@a>"),
        "static f = fn::<@a, T>(x: T.&::<@a>) -> usize { 0 };",
    );
}

#[test]
fn completions_borrow_type_in_a_member_signature_declares_in_its_binder() {
    assert_eq!(
        accept_completion(
            "trait Shape = requires { area: fn(Self.&$0) -> usize; };",
            "&::<@a>"
        ),
        "trait Shape = requires { area: fn::<@a>(Self.&::<@a>) -> usize; };",
    );
}

#[test]
fn completions_borrow_type_in_a_fn_typed_parameter_declares_in_the_item() {
    // A fn type other than a member signature has no binder.
    assert_eq!(
        accept_completion(
            "static apply = fn::<@a>(x: usize.&::<@a>, g: fn(usize.&::$0) -> usize) -> usize { 0 };",
            "::<@b>"
        ),
        "static apply = fn::<@a, @b>(x: usize.&::<@a>, g: fn(usize.&::<@b>) -> usize) -> usize { 0 };",
    );
}

#[test]
fn completions_borrow_type_in_a_body_fn_type_offers_only_declared_regions() {
    // A body declares no region, and `@_` is refused in a fn type.
    check_completions(
        r#"
static apply = fn::<@a>(x: usize.&::<@a>) -> usize {
    let h: fn(usize.&::$0) -> usize = fn(y: usize.&::<@_>) -> usize { 0 };
    0
};
"#,
        expect_test::expect![[r#"
            ::<@a> Region (region declared in the binder `@a`)
        "#]],
    );
}

#[test]
fn completions_borrow_type_in_a_body_offers_the_wildcard_first() {
    check_completions(
        r#"
static f = fn::<@a>(x: usize.&::<@a>) -> usize {
    let r: usize.&::$0 = x;
    0
};
"#,
        expect_test::expect![[r#"
            ::<@_> Region (infer the region)
            ::<@a> Region (region declared in the binder `@a`)
        "#]],
    );
}

#[test]
fn completions_borrow_type_in_a_static_block_offers_the_wildcard() {
    check_completions(
        "static a = { let n = 1; let r: usize.&::$0 = n.&; r.* };",
        expect_test::expect![[r#"
            ::<@_> Region (infer the region)
        "#]],
    );
}

#[test]
fn completions_borrow_type_in_a_field_offers_no_wildcard() {
    // Nothing infers a region in a type declaration.
    check_no_completion("type S = struct { r: usize.&::$0 };", "::<@_>");
}

#[test]
fn completions_borrow_type_join_offers_the_regions_it_lacks() {
    check_completions(
        "static f = fn::<@a, @b>(x: usize.&::<@a + @b>, y: usize.&::<@a + @$0>) -> usize { 0 };",
        expect_test::expect![[r#"
            @c Region (new region, declared in the binder `@c`)
            @b Region (region declared in the binder `@b`)
        "#]],
    );
    assert_eq!(
        accept_completion(
            "static f = fn::<@a, @b>(y: usize.&::<@a + $0>) -> usize { 0 };",
            "@b"
        ),
        "static f = fn::<@a, @b>(y: usize.&::<@a + @b>) -> usize { 0 };",
    );
    // The first member, before an existing `+`.
    assert_eq!(
        accept_completion(
            "static f = fn::<@a, @b>(y: usize.&::<@$0 + @b>) -> usize { 0 };",
            "@a"
        ),
        "static f = fn::<@a, @b>(y: usize.&::<@a + @b>) -> usize { 0 };",
    );
    check_no_completion(
        "static f = fn::<@a, @b>(y: usize.&::<@$0 + @b>) -> usize { 0 };",
        "@b",
    );
}

#[test]
fn completions_borrow_expression_offers_no_turbofish() {
    // An operation never carries a region (G11).
    check_no_completion("static f = fn { let n = 1; let r = n.&::$0; };", "::<@_>");
}

#[test]
fn completions_generic_type_in_type_position_opens_its_turbofish() {
    let fixture = r#"
type Buf = struct::<const N: usize> { len: usize };
type Wrap = struct::<T> { x: T };
type Opt = enum::<T> { Some(T), None };
type Point = struct { x: usize };
static f = fn(b: $0) -> usize { 0 };
"#;
    for name in ["Buf", "Wrap", "Opt"] {
        assert_eq!(
            completion_insert(fixture, name),
            crate::InsertText::Plain(format!("{name}::<"))
        );
    }
    assert_eq!(
        completion_insert(fixture, "Point"),
        crate::InsertText::Plain("Point".to_owned())
    );
}

#[test]
fn completions_type_with_only_a_region_param_writes_no_turbofish() {
    assert_eq!(
        completion_insert(
            r#"
type Ref = struct::<@a> { n: usize };
static f = fn(b: $0) -> usize { 0 };
"#,
            "Ref"
        ),
        crate::InsertText::Plain("Ref".to_owned())
    );
}

#[test]
fn completions_generic_type_before_a_written_turbofish_writes_none() {
    assert_eq!(
        completion_insert(
            r#"
type Buf = struct::<const N: usize> { len: usize };
static f = fn(b: B$0::<2>) -> usize { 0 };
"#,
            "Buf"
        ),
        crate::InsertText::Plain("Buf".to_owned())
    );
}

#[test]
fn completions_type_item_rhs_struct_and_enum_insert_the_bare_word() {
    // No space or brace: a turbofish is written flush (`struct::<T> {`).
    let fixture_text = "type X = $0;";
    assert_eq!(
        completion_insert(fixture_text, "struct"),
        crate::InsertText::Plain("struct".to_owned())
    );
    assert_eq!(
        completion_insert(fixture_text, "enum"),
        crate::InsertText::Plain("enum".to_owned())
    );
}

/// Accepting the whole condition of an `if` with no block yet ends in a
/// space.
#[test]
fn completions_brace_less_if_condition_ends_in_a_space() {
    let fixture_text = r#"
static ready = fn () -> bool { true };
static f = fn (b: bool) {
    if $0
};
"#;
    assert_eq!(
        completion_insert(fixture_text, "b"),
        crate::InsertText::Plain("b ".to_owned())
    );
    assert_eq!(
        completion_insert(fixture_text, "ready"),
        crate::InsertText::Plain("ready() ".to_owned())
    );
    // With the block written, the condition gets no space.
    assert_eq!(
        completion_insert(
            r#"
static f = fn (b: bool) {
    if $0 {}
};
"#,
            "b",
        ),
        crate::InsertText::Plain("b".to_owned()),
    );
}

/// An enum name is not a value, so no expression position offers it.
#[test]
fn completions_offer_no_enum_name_as_a_value() {
    for body in ["match Sha$0", "match Sha$0 {}", "let s = Sha$0;"] {
        let text = r#"
type Shape = enum { Circle(usize), Point };
static f = fn () {
    BODY
};
"#
        .replace("BODY", body);
        let (analysis, _file, pos) = fixture(&text);
        let items = analysis.completions(pos);
        assert!(items.iter().any(|c| c.label == "panic"), "{items:?}");
        assert!(items.iter().all(|c| c.label != "Shape"), "{items:?}");
    }
}

/// An enum's variants are values, offered by their full paths: under the
/// enum's expectation they rank with the enum-typed values, below the
/// locals, and above the fns whose call produces one.
#[test]
fn completions_offer_variants_by_path_below_enum_typed_values() {
    let fixture_text = r#"
type Shape = enum { Circle(usize), Point };
static make = fn () -> Shape { Shape::Point };
static f = fn (s: Shape, n: usize) {
    let t: Shape = $0;
};
"#;
    let (analysis, _file, pos) = fixture(fixture_text);
    let labels: Vec<String> = analysis
        .completions(pos)
        .into_iter()
        .map(|item| item.label)
        .collect();
    let at = |label: &str| labels.iter().position(|l| l == label).unwrap();
    assert!(at("s") < at("Shape::Circle"), "{labels:?}");
    assert!(at("Shape::Circle") < at("Shape::Point"), "{labels:?}");
    assert!(at("Shape::Point") < at("make"), "{labels:?}");
    assert!(at("make") < at("n"), "{labels:?}");
    assert_eq!(
        completion_insert(fixture_text, "Shape::Circle"),
        crate::InsertText::Snippet {
            snippet: "Shape::Circle($1)".to_owned(),
            plain: "Shape::Circle".to_owned(),
        }
    );
    assert_eq!(
        completion_insert(fixture_text, "Shape::Point"),
        crate::InsertText::Plain("Shape::Point".to_owned()),
    );
}

#[test]
fn completions_non_scrutinee_expression_adds_no_space() {
    assert_eq!(
        completion_insert(
            r#"
type Shape = enum { Circle(usize), Point };
static f = fn (x: Shape) {
    let y = x$0;
};
"#,
            "x",
        ),
        crate::InsertText::Plain("x".to_owned()),
    );
}

#[test]
fn completions_keywords_without_a_block_stay_plain() {
    let fixture_text = r#"
static main = fn {
    loop {
        $0
    }
};
"#;
    for word in ["break", "continue", "true", "let"] {
        assert_eq!(
            completion_insert(fixture_text, word),
            crate::InsertText::Plain(word.to_owned()),
        );
    }
}

// ---- record-pattern field names ----

#[test]
fn completions_record_pattern_let_destructure_field_names() {
    // A `let struct { … }` destructure completes the field names of the
    // initializer's record type, with the field's own type as detail.
    check_completions(
        r#"static f = fn { let struct { $0 }: struct { x: usize, y: str } = struct { x = 1, y = "s" }; };"#,
        expect_test::expect![[r#"
            x Field (usize)
            y Field (str)
        "#]],
    );
}

#[test]
fn completions_record_pattern_param_destructure_field_names() {
    // A parameter's `struct { … }` pattern completes the field names of its
    // own annotation.
    check_completions(
        "static f = fn (struct { $0 }: struct { m: str, n: usize }) { 1 };",
        expect_test::expect![[r#"
            m Field (str)
            n Field (usize)
        "#]],
    );
}

#[test]
fn completions_record_pattern_nested_in_newtype_pattern() {
    // The genuine "nested record pattern" case in this grammar: a
    // `Name(struct { … })` newtype pattern (match-arm variant payloads only
    // bind names, never nest a `struct { … }`). Completes the newtype's
    // underlying record fields.
    check_completions(
        r#"
type Point = struct { x: usize, y: usize };
static f = fn (p: Point) { let Point(struct { $0 }) = p; 1 };
"#,
        expect_test::expect![[r#"
            x Field (usize)
            y Field (usize)
        "#]],
    );
}

#[test]
fn completions_record_pattern_excludes_already_bound_fields() {
    // A field named earlier in the same pattern is dropped; only the
    // still-unbound fields are offered.
    check_completions(
        r#"static f = fn { let struct { x, $0 }: struct { x: usize, y: usize, z: usize } = struct { x = 1, y = 2, z = 3 }; };"#,
        expect_test::expect![[r#"
            y Field (usize)
            z Field (usize)
        "#]],
    );
}

#[test]
fn completions_record_pattern_partial_prefix_classifies_and_edit_covers_the_prefix() {
    // A half-typed field name still classifies as a record-pattern field
    // slot (filtering is client-side, by `filter_text`); the field slot the
    // cursor sits in does not exclude itself, and the edit replaces exactly
    // the typed prefix.
    let (analysis, _file, pos) =
        fixture(r#"static f = fn { let struct { na$0 } = struct { name = 1, note = 2 }; };"#);
    let items = analysis.completions(pos);
    let field = items
        .iter()
        .find(|c| c.label == "name")
        .expect("`name` offered even though only `na` was typed");
    assert_eq!(field.kind, crate::CompletionItemKind::Field);
    let prefix_start = pos.offset - syntax::TextSize::new(2);
    assert_eq!(field.text_edit.range.start(), prefix_start);
    assert_eq!(field.text_edit.range.end(), pos.offset);
}

#[test]
fn completions_record_pattern_undeterminable_type_offers_no_field_items() {
    // An un-annotated parameter has no determinable record type flowing into
    // the destructure — offer nothing rather than guessing (and a record
    // pattern's field slot has no other generally-valid candidates).
    let (analysis, _file, pos) = fixture("static f = fn (p) { let struct { $0 } = p; 1 };");
    assert_eq!(analysis.completions(pos), Vec::new());
}

#[test]
fn completions_record_pattern_non_record_type_offers_no_field_items() {
    // Destructuring a non-record value is a type error, but completion must
    // not invent field items for it.
    let (analysis, _file, pos) = fixture("static f = fn { let struct { $0 } = 1; };");
    assert!(
        !analysis
            .completions(pos)
            .iter()
            .any(|c| c.kind == crate::CompletionItemKind::Field),
        "no field items for a non-record scrutinee"
    );
}

#[test]
fn completions_record_pattern_value_slot_does_not_offer_the_field() {
    // After `x =` comes the field's own pattern, not a field selector, so `x`
    // is not offered.
    check_no_completion(
        r#"static f = fn { let struct { x = $0 } = struct { x = 1 }; };"#,
        "x",
    );
}

#[test]
fn completions_record_literal_brace_still_offers_fields_not_a_template() {
    // A request landing right after a record literal's own auto-closed
    // brace (however it got here — an explicit invoke, since `{` is not a
    // trigger character; see `must_lsp::server_capabilities`) must not be
    // confused for a match's. Nothing here is a `match`, so
    // `match_awaiting_arms` finds no enclosing `MatchExpr` and declines —
    // the position keeps answering exactly what it always has (the
    // missing-field candidates).
    let fixture_text = r#"
type Point = struct { x: usize, y: usize };
static f = fn {
    let p = Point(struct {$0});
};
"#;
    check_no_completion(fixture_text, "match arms");
    check_has_completion(fixture_text, "x");
    check_has_completion(fixture_text, "y");
}

#[test]
fn completions_block_brace_still_offers_statement_candidates_not_a_template() {
    // A plain block's braces, no `match` anywhere around it: the ordinary
    // statement-start candidates (a visible `let` among them) show up, not
    // a match template.
    let fixture_text = r#"
static f = fn {
    if true {$0}
};
"#;
    check_no_completion(fixture_text, "match arms");
    check_has_completion(fixture_text, "let");
}

// ---- generics: ide smoke + real evaluation ----
//
// The no-panic smoke tests keep their smoke shape: completions/hover with the
// cursor inside turbofish/binder syntax must not blow up; no assertion on
// the exact results.

#[test]
fn completions_and_hover_do_not_panic_in_generic_syntax() {
    for fixture_text in [
        r#"
static f = fn (x: usize) -> usize { x };
static g = fn () -> usize { f::<usize$0>(1) };
"#,
        "static id = fn::<T$0>(x: T) -> T { x };",
        "static id = fn::<T, const N: usize>(x: T) -> T { $0x };",
        // The `T` of `x: T` inside a generic body.
        "static id = fn::<T>(x: T$0) -> T { x };",
    ] {
        let (analysis, _file, pos) = fixture(fixture_text);
        let _ = analysis.completions(pos);
        let _ = analysis.hover(pos);
    }
}

#[test]
fn a_turbofish_never_completes_a_region() {
    // Regions are elided at every call site, so nothing inside `::<` may
    // offer one. Two independent reasons hold it — the candidate sources
    // are the TYPE scope (no region is in it) and the `@` sigil lexes the
    // completion marker into one `REGION_IDENT`, which the request does not
    // survive. The test pins the OUTCOME, so either one moving is caught.
    let (analysis, _file, pos) = fixture(
        "static get = fn::<@a, T>(x: T.&::<@a>) -> T { x.* };\n\
         static main = fn::<@b>(p: usize.&::<@b>) -> usize { get::<$0>(p) };",
    );
    let offered = analysis.completions(pos);
    assert!(
        !offered.iter().any(|item| item.label.starts_with('@')),
        "a turbofish offered a region: {:?}",
        offered.iter().map(|item| &item.label).collect::<Vec<_>>()
    );
    // And after the sigil there is nothing at all to offer.
    let (analysis, _file, pos) = fixture(
        "static get = fn::<@a, T>(x: T.&::<@a>) -> T { x.* };\n\
         static main = fn::<@b>(p: usize.&::<@b>) -> usize { get::<@$0>(p) };",
    );
    assert!(analysis.completions(pos).is_empty());
}

#[test]
fn completions_survive_a_member_turbofish() {
    // The dot's new turbofish position, at the three places a user's
    // cursor lands while typing one: inside the argument list, right after
    // it, and inside the call's arguments. None may panic, and the last
    // must still see the locals in scope.
    for fixture_text in [
        r#"
type Option = enum::<T> { Some(T), None } with {
    impl Self { map_to = fn::<U>(s: Self, f: fn(T) -> U) -> U { panic("x") }; }
};
static main = fn(o: Option::<usize>, w: fn(usize) -> bool) -> bool { o.map_to::<b$0>(w) };
"#,
        r#"
type Option = enum::<T> { Some(T), None } with {
    impl Self { map_to = fn::<U>(s: Self, f: fn(T) -> U) -> U { panic("x") }; }
};
static main = fn(o: Option::<usize>, w: fn(usize) -> bool) -> bool { o.map_to::<bool>$0(w) };
"#,
    ] {
        let (analysis, _file, pos) = fixture(fixture_text);
        let _ = analysis.completions(pos);
    }
    check_completions_head(
        r#"
type Option = enum::<T> { Some(T), None } with {
    impl Self { map_to = fn::<U>(s: Self, f: fn(T) -> U) -> U { panic("x") }; }
};
static main = fn(o: Option::<usize>, wide: fn(usize) -> bool) -> bool {
    o.map_to::<bool>(wid$0)
};
"#,
        4,
        expect_test::expect![[r#"
            wide Variable (fn(usize) -> bool)
            panic Function (fn(str) -> !)
            o Variable (Option::<usize>)
            main Function (fn(Option::<usize>, fn(usize) -> bool) -> bool)
        "#]],
    );
}

#[test]
fn completions_do_not_panic_anywhere_in_a_bound_shaped_document() {
    // A request at EVERY offset of a document full of bound shapes —
    // binders, requirement signatures, borrowed rigid receivers, a
    // capability bound — none of which may panic. The sweep is the point:
    // completion runs on half-typed text, and the offsets a user actually
    // stops at are not the ones a hand-written fixture picks.
    let source = r#"
trait Write = requires {
    push: fn::<@r>(Self.&mut::<@r>, char) -> ();
};
trait Show = requires { show: fn(Self) -> str; };
static fmt_usize = fn::<@a, W: Write>(w: W.&mut::<@a>, n: usize) -> () {
    w.push('x')
};
static both = fn::<@a, T: Show + forget, W: Write>(t: T, w: W.&mut::<@a>) -> str {
    w.push('y');
    t.show()
};
"#;
    let mut host = AnalysisHost::new();
    let file = host.create_file("test.must".to_owned(), source.to_owned());
    let analysis = host.snapshot();
    for offset in 0..=source.len() {
        if !source.is_char_boundary(offset) {
            continue;
        }
        let _ = analysis.completions(FilePosition {
            file,
            offset: TextSize::new(offset as u32),
        });
    }
}

/// Completions in a body that borrows a temporary offer the named locals
/// only.
#[test]
fn completions_never_offer_a_materialized_temporary() {
    let fixture_text = r#"
static get = fn::<@a>(r: usize.&::<@a>) -> usize { r.* };
static mk = fn () -> usize { 7 };
static show = fn (n: usize) -> () { };
static main = fn () -> () {
    let first = get(mk().&);
    let second = get(mk().&);
    show(fi$0);
};
"#;
    let (analysis, _file, pos) = fixture(fixture_text);
    let variables: Vec<_> = analysis
        .completions(pos)
        .into_iter()
        .filter(|item| item.kind == crate::CompletionItemKind::Variable)
        .map(|item| item.label)
        .collect();
    assert_eq!(variables, ["first", "second"]);
}

#[test]
fn completions_let_initializer_sees_earlier_lets_but_not_itself() {
    // An earlier `let` is offered in a later `let`'s initializer; the `let`
    // itself is not.
    let fixture_text = r#"
static f = fn (p: usize) {
    let s: usize = 1;
    let t: usize = $0;
};
"#;
    check_completions_head(
        fixture_text,
        4,
        expect_test::expect![[r#"
            p Variable (usize)
            s Variable (usize)
            panic Function (fn(str) -> !)
            f Function (fn(usize))
        "#]],
    );
    check_no_completion(fixture_text, "t");
}

#[test]
fn completions_unterminated_let_initializer_does_not_see_itself() {
    // A `let` missing its `;` is not offered in its own empty or partial
    // initializer; an earlier `let` is.
    for program in [
        r#"
static f = fn (p: usize) {
    let s: usize = 1;
    let t: usize = $0
};
"#,
        r#"
static f = fn (p: usize) {
    let s: usize = 1;
    let t: usize = s + $0
};
"#,
    ] {
        check_has_completion(program, "s");
        check_no_completion(program, "t");
    }
}

#[test]
fn completions_statement_start_after_unterminated_let_sees_it() {
    // A `let` missing its `;` is offered at the next statement start.
    check_has_completion(
        r#"
static f = fn {
    let s: usize = 1
    $0
};
"#,
        "s",
    );
}

#[test]
fn completions_tail_after_unterminated_let_sees_it() {
    // A `let` missing its `;` is offered in the tail expression after it.
    check_has_completion(
        r#"
static f = fn () -> usize {
    let t: usize = 2
    t + $0
};
"#,
        "t",
    );
}

#[test]
fn completions_arithmetic_operand_ranks_integers_first() {
    // An operand of `+` whose integer type nothing pins ranks integer
    // candidates above the rest.
    check_completions_head(
        r#"
static f = fn {
    let xf = fn(a: usize) {};
    let xtra: usize = 1;
    let y = 11 + x$0;
};
"#,
        4,
        expect_test::expect![[r#"
            xtra Variable (usize)
            panic Function (fn(str) -> !)
            xf Variable (fn(usize))
            f Function (fn())
        "#]],
    );
}

// ---- trait impl members ----

/// Inside a trait impl's body, the members it still lacks are offered by
/// name; the member already written is not.
#[test]
fn impl_body_offers_missing_members() {
    check_completions(
        r#"
type Cmp = enum { Less, Equal, Greater };
trait Ord = requires {
    ord: fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> Cmp;
    min: fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> Self.&::<@a>;
    max: fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> Self.&::<@a>;
} with {
    impl usize {
        max = fn::<@a>(a: Self.&::<@a>, _b: Self.&::<@a>) -> Self.&::<@a> { a };
        o$0
    }
};
"#,
        expect_test::expect![[r#"
            min Function (fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> Self.&::<@a>)
            ord Function (fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> Cmp)
        "#]],
    );
}

/// Accepting a missing member writes it up to its body and stops before
/// the `{`, which the user types.
#[test]
fn impl_member_completion_stops_before_the_body() {
    check_completion_applied(
        r#"
type Cmp = enum { Less, Equal, Greater };
trait Ord = requires {
    ord: fn::<@a>(Self.&::<@a>, Self.&::<@a>) -> Cmp;
} with {
    impl usize {
        o$0
    }
};
"#,
        "ord",
        expect_test::expect![[r#"
            ord = fn::<@a>(a: Self.&::<@a>, b: Self.&::<@a>) -> Cmp
            filter: ord
        "#]],
    );
}

/// A missing member of a trait from another module brings the `use` items
/// its stub's names need as an edit at the top of the file.
#[test]
fn impl_member_completion_imports_what_the_stub_names() {
    let mut db = crate::RootDatabase::default();
    let files = base_db::fixture_files(
        r#"
//- a.must
type Cmp = enum { Less, Equal, Greater };
trait Ord = requires { ord: fn(Self, Self) -> Cmp; };
//- b.must
use a::Ord;
type P = struct { x: usize } with {
    impl Ord {
        o
    }
};
"#,
    );
    let library = base_db::new_library(&mut db, "", files);
    let file = library[1];
    let analysis = crate::Analysis::new(db);
    let offset = analysis.file_text(file).find("o\n").expect("the cursor");
    let items = analysis.completions(FilePosition {
        file,
        offset: TextSize::new(offset as u32 + 1),
    });
    let item = items
        .iter()
        .find(|c| c.label == "ord")
        .unwrap_or_else(|| panic!("no completion labeled \"ord\": {items:?}"));
    expect_test::expect![[r#"
        (
            Plain(
                "ord = fn(a: Self, b: Self) -> Cmp ",
            ),
            [
                TextEdit {
                    range: 0..0,
                    insert: "use a::Cmp;\n",
                },
            ],
        )
    "#]]
    .assert_debug_eq(&(&item.text_edit.insert, &item.additional_edits));
}

/// A trait impl in a type's own chain offers its missing members.
#[test]
fn impl_member_completion_in_a_type_chain() {
    check_has_completion(
        r#"
trait Show = requires { show: fn(Self) -> usize; };
type P = struct { a: usize } with {
    impl Show {
        s$0
    }
};
"#,
        "show",
    );
}

/// An inherent impl offers no trait's members.
#[test]
fn impl_member_completion_not_in_an_inherent_impl() {
    check_no_completion(
        r#"
trait Show = requires { show: fn(Self) -> usize; };
type P = struct { a: usize } with {
    impl Self {
        s$0
    }
};
"#,
        "show",
    );
}

/// A member that already has its `=` gets no member completion.
#[test]
fn impl_member_completion_not_for_a_member_with_its_value() {
    check_no_completion(
        r#"
trait Show = requires { show: fn(Self) -> usize; };
type P = struct { a: usize } with {
    impl Show {
        s$0 = fn(x: Self) -> usize { 1 };
    }
};
"#,
        "show",
    );
}

/// A member the impl already implements is not offered again.
#[test]
fn impl_member_completion_skips_an_implemented_member() {
    check_no_completion(
        r#"
trait Show = requires { show: fn(Self) -> usize; size: fn(Self) -> usize; };
type P = struct { a: usize } with {
    impl Show {
        show = fn(x: Self) -> usize { 1 };
        s$0
    }
};
"#,
        "show",
    );
}

/// A member's whole name typed, with no `=` yet, is still offered.
#[test]
fn impl_member_completion_offers_a_fully_typed_name() {
    check_has_completion(
        r#"
trait Show = requires { show: fn(Self) -> usize; };
type P = struct { a: usize } with {
    impl Show {
        show$0
    }
};
"#,
        "show",
    );
}

/// A requirement that does not spell its full signature (it has its own
/// error at the trait) is offered as `name = `.
#[test]
fn impl_member_completion_writes_just_the_name_for_a_broken_requirement() {
    check_completion_applied(
        r#"
trait Show = requires { show: fn(Self); };
type P = struct { a: usize } with {
    impl Show {
        s$0
    }
};
"#,
        "show",
        expect_test::expect![[r#"
            show =
            filter: show
        "#]],
    );
}
