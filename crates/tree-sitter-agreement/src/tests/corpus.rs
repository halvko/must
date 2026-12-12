//! What the agreement tests run over: every program in `examples/`, plus
//! snippets for the syntax those programs do not use.

use super::repo_root;

pub(super) struct Sample {
    pub(super) name: String,
    pub(super) text: String,
}

pub(super) fn samples() -> Vec<Sample> {
    let dir = repo_root().join("examples");
    let mut samples: Vec<Sample> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "must"))
        .map(|path| Sample {
            name: format!("examples/{}", path.file_name().unwrap().to_string_lossy()),
            text: super::read(&path),
        })
        .collect();
    samples.sort_by(|a, b| a.name.cmp(&b.name));
    assert!(!samples.is_empty(), "no examples in {}", dir.display());
    samples.extend(SNIPPETS.iter().map(|&(name, text)| Sample {
        name: format!("snippet `{name}`"),
        text: text.to_owned(),
    }));
    samples
}

const SNIPPETS: &[(&str, &str)] = &[
    (
        "shared mut fields",
        r#"
type Cell = struct::<T> { shared mut value: T, shared: bool };
"#,
    ),
    (
        "fixed layouts",
        r#"
type Iovec = struct(ordered) { buf: u8.&raw, len: usize };
type Errno = enum(ordered, u16) { Success, TooBig };
static size = fn () -> usize { size_of::<Iovec>() + offset_of::<Iovec, "len">() };
"#,
    ),
    (
        "imports",
        r#"
use helpers::double;
use sub::shapes::{Pair, area as size,};
"#,
    ),
    (
        "reserved element and member forms",
        r#"
trait Eq = requires { eq: fn(Self, Self) -> bool; };
trait Ord = Eq + PartialOrd;
trait Iterator = unsafe requires ::<Item> Self: Eq + Ord, {
    type Item;
    const LEN: usize;
    next: unsafe fn(Self) -> Item;
};
type Wrapper = struct::<T> { pub value: T, ... } with ::<U> T: Eq + Ord, U = usize, {
    impl Marker;
    unsafe impl Send {
        send = fn(w: Self) -> () { };
    }
    for T {
        impl Eq {
            eq = fn(b: Self, a: Self) -> bool { true };
        }
        unsafe { impl Sync; }
    }
} only move + copy;
"#,
    ),
    (
        "binding patterns",
        r#"
type Point = struct { x: usize, y: usize };
type Meters = usize;
static norm = fn (Point(struct { x, y = other, .. }): Point, Meters(m): Meters, _: usize) -> usize {
    let struct { mut x, y = renamed } = struct { x = m, y = other };
    let Meters(inner) = Meters(renamed);
    let _ = x;
    x = inner;
    x
};
type Feet = Meters;
type Yards = Feet;
static direct = fn (struct { x, y = other }: Point, mut Yards(Feet(Meters(deep))): Yards) -> usize {
    x + other + deep
};
type Outer = Point;
type Outermost = Outer;
static nested = fn (Outermost(Outer(Point(struct { x = far, y }))): Outermost) -> usize {
    far + y
};
static alias = direct;
"#,
    ),
    (
        "deferred initialization",
        r#"
static pick = fn (c: bool) -> usize {
    let mut x: usize;
    let mut y;
    if c { x = 1; y = 'a'; } else { x = 2; y = 'b'; }
    x
};
"#,
    ),
    (
        "match patterns",
        r#"
type Shape = enum { Circle(usize), Pair(usize, str), Point };
static describe = fn (s: Shape, n: usize, c: char, b: bool) -> usize {
    let a = match s {
        Shape::Circle(r) => r,
        ::Pair(first, _) => first,
        Shape::Point => 0,
    };
    let d = match n {
        0 => 1,
        other => other,
    };
    let e = match c {
        'x' => 1,
        '\n' => 2,
        _ => 3,
    };
    let f = match b {
        true => 1,
        false => 0,
    };
    a + d + e + f
};
"#,
    ),
    (
        "reserved match patterns",
        r#"
type Shape = enum { Pair(usize, str), Point };
static reserved = fn (s: Shape, t: str) -> usize {
    let a = match s {
        ::Pair(first, _) => first,
        ::Point => 0,
    };
    match t {
        "one" => a,
        _ => 0,
    }
};
"#,
    ),
    (
        "generic arguments and regions",
        r#"
trait Show = requires { show: fn(Self) -> str; } with {
    impl usize { show = fn(s: usize) -> str { "n" }; }
};
type Buf = struct::<const N: usize, T> { data: [T; N] };
type Grid = struct::<const W: usize> { cells: [usize; const W], one: [usize; const { 1 }], two: [usize; const 2] };
static longest = fn::<@a, @b: @a, @c: @a + @b, T: Show>(x: T.&::<@a + @b>, y: T.&mut::<@_>) -> T.&::<@a> { x };
static id = fn::<T>(x: T) -> T { x };
static rep = const fn::<const N: usize>(v: usize, b: Buf::<const N, usize>) -> [usize; N] { [v; N] };
static sized = const fn::<const N: usize, const F: bool>() -> usize { N };
static uses = fn () -> usize {
    let a = Show::<Self = usize>::show(1);
    let b = id::<usize>(2);
    let c = sized::<3, true>();
    let d = sized::<const { 1 + 2 }, false>();
    let e = sized::<const 4, const true>();
    let f: Buf::<2, _> = Buf::<2, usize>(struct { data = [0; 2] });
    let g = b.show::<>();
    b + c + d + e
};
"#,
    ),
    (
        "postfix chains and unary minus",
        r#"
type Cell = struct { n: isize, next: isize.&raw };
static chain = fn (mut c: Cell, mut i: isize) -> isize {
    let p = c.&raw;
    let q = c.&raw;
    let r = i.&mut;
    let s = i.&;
    unsafe {
        p.*.n = -1;
        let t = p.*.next.*.&raw.*;
        let u = p.*.n.&raw.*;
    }
    let arr = [[1, 2], [3, 4]];
    let v: isize = -arr[0][1] - -i * (2 / 1) % 3;
    if v <= 0 { v } else if v >= 9 { 9 } else { 0 }
};
"#,
    ),
    (
        "lexical forms",
        r#"
/* a block comment /* nested
   over lines */ still the comment */
static blå_bær = "multi
line \" with \\ escapes \n\t\r\0 and // no comment /* here */";
static quote = '\'';
static backslash = '\\';
static æ = 'æ';
static slash = '/';
static big = 1_000_000;
static _ = true != false;
"#,
    ),
    (
        "loops and jumps",
        r#"
static spin = fn (limit: usize) -> usize {
    let mut i = 0;
    let found = loop {
        i = i + 1;
        if i == 3 { continue; }
        if i > limit { break i; }
        if i == 100 { return 100; }
    };
    loop { break }
    let zeros = [0; 4];
    let none: [usize; 0] = [];
    const { found }
};
static never = fn () -> ! { loop { } };
static apply = fn (f: fn(usize) -> usize, g: unsafe fn(usize, str) -> (), x: usize) -> usize { f(x) };
static closure = unsafe fn () { };
"#,
    ),
    (
        "type declaration forms",
        r#"
type Meters = usize;
type Ptr = usize.&raw;
type Row = [usize; 4];
type Opt = enum::<T> { Some(T), None };
type OnlySome = Opt::<usize>;
type Tagged = struct { which: Opt::Some, row: Row };
type Callback = struct { run: fn(usize) -> usize };
"#,
    ),
    (
        "retired prefix borrows",
        r#"
static old = fn (mut x: usize, r: &usize, m: &mut usize, q: &raw usize) -> () {
    let a = &x;
    let b = &mut x;
    let c = &raw x;
};
"#,
    ),
    (
        "retired field colon value",
        r#"
static old: struct { x: usize, y: isize } = struct { x: 1, y: -2 };
"#,
    ),
    (
        "retired bare angle arguments",
        r#"
type Boxed = struct::<T> { value: T };
static old = fn (b: Boxed<usize>) -> usize { b.value };
"#,
    ),
    (
        "malformed extern statics",
        r#"
extern(struct { lib = "must" }) static valued: unsafe fn(usize) -> usize = fn (n: usize) -> usize { n };
extern(struct { lib = "must" }) static live: unsafe fn(u8.&raw, usize) -> isize;
"#,
    ),
    (
        "extern providers",
        r#"
const libc = struct { lib = "c", abi = "c" };
unsafe extern(libc, "write") static write: unsafe fn(i32, u8.&raw, usize) -> isize;
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static fd_close: fn(u32) -> u16;
"#,
    ),
    (
        "export items",
        r#"
unsafe export("_start") static start = fn () -> () { tick(); };
static tick = fn () -> () {};
"#,
    ),
    (
        "newtype pattern in a match arm",
        r#"
type Shape = enum { Circle(usize), Point };
static old = fn (s: Shape) -> usize {
    match s {
        Circle(r) => r,
        _ => 0,
    }
};
"#,
    ),
    (
        "unit value",
        r#"
static unit: () = ();
static spaced = fn (u: ()) -> () { ( ) };
"#,
    ),
    (
        "unresolved names",
        r#"
static broken = fn () -> usize { missing(nowhere) };
"#,
    ),
    (
        "wrapped lines",
        r#"
type Shape = enum {
    Circle(usize),
    Pair(
        usize,
        str,
    ),
    Point,
};
trait Show = requires {
    show: fn(Self) -> str;
};
type Point = struct {
    x: usize,
    y: usize,
} with {
    impl Show {
        show = fn(p: Self) -> str {
            "point"
        };
        label =
            fn(p: Self) -> str { "p" };
    }
    for usize {
        impl Show;
    }
    unsafe {
        impl Show;
    }
};
static pick = fn::<
    T,
    U,
>(
    first: T,
    second: U,
) -> T {
    first
};
static norm = fn (
    Point(struct {
        x,
        y,
    }): Point,
) -> usize {
    x + y
};
type Meters = usize;
static unwrap = fn (
    Meters(
        m
    ): Meters,
) -> usize { m };
static wrapped =
    fn (s: Shape, mut n: usize) -> usize {
        let total =
            n + 1;
        n =
            total;
        let sum = n
            + total
            + 1;
        let p = Point(struct {
            x = 1,
            y =
                2,
        });
        let width = p
            .x;
        let xs = [
            1,
            2,
        ];
        let first = xs[
            0
        ];
        let grouped = (
            first + 1
        );
        let m = match s {
            ::Circle(r) => {
                r
            },
            ::Pair(
                left,
                _,
            ) => {
                left
            },
            ::Point =>
                0,
        };
        let pt = pick::<
            usize,
            str,
        >(m, "x");
        let called = pick(
            first,
            grouped,
        );
        let q = struct {
            x = 3,
            y = 4,
        };
        let struct {
            x,
            y,
        } = q;
        let chosen = if x == y {
            x
        } else {
            y
        };
        if m == 0 {
            1
        } else {
            sum + width
                + grouped + pt
        }
    };
static field = fn (p: Point) -> usize {
    p
        .x
};
type Grid = struct {
    cells: [
        usize;
        4
    ],
};
"#,
    ),
    (
        "type and trait values on the line after `=`",
        r#"
type Long =
    enum { A, B };
trait Big =
    requires {
        f: fn() -> ();
    };
"#,
    ),
];
