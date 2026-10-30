//! The item tree: a range-free summary of a file's top-level items.
//!
//! Because it carries no text positions, this value compares equal across
//! edits that only touch bodies or whitespace — salsa then backdates it and
//! nothing downstream of name-level information re-runs.

use base_db::{Db, SourceFile, parse};
use syntax::ast::{self, AstNode as _};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct ItemTree {
    pub items: Vec<ItemData>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ItemData {
    /// Empty string when the name is missing (broken code); the
    /// disambiguator in [`crate::ItemId`] still keeps identity stable.
    pub name: String,
    pub kind: ItemKind,
    /// The item's type contract: a written annotation, or one synthesized
    /// from a self-sufficient fn-literal body. Nothing records which kind
    /// it was — rules that care (e.g. "exported items require *written*
    /// contracts") must not read the synthesized kind as written.
    pub type_ref: Option<TypeRef>,
    /// The generic binder of the item's initializer literal
    /// (`fn::<T, const N: usize>`), read syntactically and range-free —
    /// same firewall discipline as [`type_decl`]. Empty for non-generic
    /// items. For a generic item, [`Self::type_ref`] is *always* the
    /// signature synthesized from the literal's own annotations (TR06: the
    /// binder's fully-annotated signature IS the item's contract; an
    /// explicit item-level annotation cannot name the binder's params and
    /// is ignored here), or `None` when the fully-annotated rule is
    /// violated.
    pub generics: Vec<GenericParamData>,
    /// `type S = struct { ... } only move;` — this DECLARATION's ceiling is
    /// `move`: a value of it may be moved around and nothing more, so it
    /// must be consumed. A name-level fact on purpose: it decides what
    /// every mention of the name may do, so it belongs where arity and
    /// kinds already live rather than in [`type_decl`] — editing the
    /// declaration's fields must not churn it.
    ///
    /// A `bool` because `move` is the only ceiling a declaration can write;
    /// a second live rung, or a second ladder, turns this into a per-ladder
    /// requirement at the same place.
    ///
    /// Only meaningful on a `type` item; `validation` rejects the clause
    /// everywhere else, and the flag stays `false` there.
    pub only_move: bool,
    /// Declared `extern` (`unsafe extern(libc) static name: T;`). False when
    /// the item writes a value.
    pub is_extern: bool,
    /// The name the host calls an `export` item by (`export("_start")`).
    /// `None` on every other item, and on an `export` item whose name is
    /// missing (a syntax error says so).
    pub export_name: Option<String>,
}

/// An `extern` item's identity on the other side (E6): the library that
/// provides it and the name it goes by there. Two declarations of one link
/// are one foreign function, so they must agree on its signature.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ExternLink {
    /// `wasi_snapshot_preview1`, `must`, `c`: a wasm import module, a host
    /// registry key, a native library's logical name.
    pub lib: String,
    /// The foreign name: the written override, else the item's own name.
    pub name: String,
}

impl std::fmt::Display for ExternLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.lib, self.name)
    }
}

/// The name an `export` item gives its value on the other side.
fn export_name(item: &ast::StaticItem) -> Option<String> {
    let name = crate::body::unescape(item.export_name()?.name()?.text());
    (!name.is_empty()).then_some(name)
}

/// One generic parameter of an item's binder, in declaration order — the
/// position in this list is the parameter's identity (see
/// [`crate::ty::ParamTy::index`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GenericParamData {
    /// Empty when the name is missing (broken code).
    pub name: String,
    pub kind: GenericParamKind,
    /// The `T: Display + Write` TRAIT bounds, syntactic and in written
    /// order — trait names stay [`TypeRef`]s here (resolution is a per-file
    /// judgement, see `crate::traits`). Always empty for const and region
    /// params. A CAPABILITY written in the same slot (`T: forget`) is not
    /// one of these: it lands in [`Self::forget`] and never reaches trait
    /// resolution, because a capability is not a trait and there is no
    /// dictionary to pass for one.
    pub bounds: Vec<TypeRef>,
    /// The `@b: @a + @c` OUTLIVES bounds of a region param, as written
    /// region names (sigil included). Always empty for type and const
    /// params — a region's bounds are regions, never traits, so they get
    /// their own field rather than sharing [`Self::bounds`]'s type domain.
    pub outlives: Vec<String>,
    /// `T: forget` — this parameter is REQUIRED to have the `forget`
    /// capability, so the body may let a value of it go out of scope with
    /// nothing done about it. A POSITIVE bound, and the only capability
    /// bound there is: nothing is assumed of a parameter that does not
    /// write it, so an unbounded one is checked RIGIDLY inside the
    /// declaring body — the caller may hand it a linear, and a body that
    /// discards one is refused until it says `T: forget` or consumes it.
    ///
    /// Read out of the written bounds (see [`Self::bounds`]) rather than
    /// riding a clause of its own: what a body needs of its parameter is a
    /// requirement like any other (T22). Always `false` for const and
    /// region params, which never denote a value.
    ///
    /// A `bool` because `forget` is the only capability a bound can ask
    /// for; a second one turns this into a set, at the same place.
    pub forget: bool,
    /// The type param's FN BOUND (`F: Fn(usize) -> ()`, #223): the fn type a
    /// value of the param is called as. Split out of [`Self::bounds`] like
    /// `forget`, so trait readers never meet one. The first one written;
    /// the diagnostics pass refuses a second.
    pub fn_bound: Option<TypeRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GenericParamKind {
    /// `@a` — a rigid REGION parameter, the third binder kind. Regions ride
    /// the same binder slot as types and consts (one list, three kinds) but
    /// are DISTINGUISHED: a region argument is erased, so it never
    /// participates in type identity, never reaches an instance key and
    /// never reaches MIR (the specialization law — lifetimes may reject
    /// programs, never select behaviors).
    Region,
    /// `T` — a rigid type parameter.
    Type,
    /// `const N: usize` — a const parameter; carries its declared type.
    /// Dependent declared types (`const N: T`) are rejected (TR06) — the
    /// `TypeRef` stays syntactic here and lowers without the binder's
    /// param scope, so a type-param mention lowers to `{error}` with the
    /// matching diagnostic in [`crate::file_diagnostics`].
    Const(TypeRef),
}

/// What sort of item this is. Not an extension of [`Constness`]: a `type`
/// item is not a third flavor of value item — it declares no runtime value
/// at all — so the value-only fact (`static` vs `const`) stays its own enum
/// and everything that asks "which constness?" is forced to first decide
/// what a *type* item means for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
    /// `static`/`const` — an item with a value.
    Value(Constness),
    /// `type Name = struct { ... };` — a newtype declaration. Types have no
    /// runtime location (not `static`) and are not copied values (`const`
    /// is reserved for future type *aliases*).
    Type,
    /// An inherent member of a type's `with`-chain. Not a `Value`: a member
    /// carries no item-level `static`/`const` keyword to report (a member's
    /// own `const fn` marker lives on its fn literal), and it is never a
    /// file-scope name, so saying `Value(Static)` here would answer a
    /// question the spelling never asked.
    Member,
    /// `trait Name = requires { ... };` — a trait declaration. Not a type
    /// (a trait classifies types, not values — bare trait names are
    /// rejected in type position) and not a value.
    Trait,
}

impl ItemKind {
    /// The `static`/`const` distinction, when the item has one.
    pub fn constness(self) -> Option<Constness> {
        match self {
            ItemKind::Value(constness) => Some(constness),
            ItemKind::Type | ItemKind::Member | ItemKind::Trait => None,
        }
    }
}

/// Whether an item is a `static` or a `const` — a direct mapping of the
/// item's keyword. Const-ness of a *function* is a property of the fn
/// literal (the upcoming explicit `const fn` marker) and will be a separate
/// item-tree fact, not encoded here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Constness {
    Static,
    Const,
}

/// Syntax-free representation of a type annotation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TypeRef {
    Unit,
    Never,
    /// `fn(...) -> ...`, and its unsafe-to-call twin `unsafe fn(...) ->
    /// ...`. The two are DIFFERENT types (see [`crate::ty::FnTy`]), so the
    /// marker is part of the annotation, not a separate note about it.
    Fn {
        params: Vec<TypeRef>,
        ret: Option<Box<TypeRef>>,
        /// `unsafe fn(...)`: calling a value of this type needs an
        /// `unsafe { ... }` block.
        unsafe_to_call: bool,
    },
    /// `T.&raw` — a raw pointer type.
    RawPtr {
        inner: Box<TypeRef>,
    },
    /// `T.&::<@a>` / `T.&mut::<@a>` — a SAFE borrow type. The region rides
    /// the borrow operator's own turbofish and is REQUIRED in signature
    /// position (no elision at launch); `None` records that none was
    /// written, so the mirror pass can say so instead of guessing.
    Borrow {
        mutable: bool,
        region: Option<RegionRef>,
        inner: Box<TypeRef>,
    },
    Path(String),
    /// `Pair::<usize, 8>` — a generic type mention with its turbofish. The
    /// name stays syntactic (like [`TypeRef::Path`]); arity, kinds and
    /// resolution are judged in lowering against the target's binder.
    Apply {
        name: String,
        args: Vec<GenericArgRef>,
    },
    /// `Shape::Circle` written in type position. A variant is not a type
    /// (T04): lowering reports "is a variant, not a type" against the
    /// enum's [`type_decl`]. The names stay syntactic here (like
    /// [`TypeRef::Path`]) so that diagnostic, hover and goto can resolve them.
    Variant {
        enum_name: String,
        variant: String,
    },
    Hole,
    /// `{ x: T, y: U }` — a structural record type. Fields are sorted by
    /// name (field order is irrelevant to the type, so the canonical order
    /// makes equal types compare equal).
    Record(Vec<(String, TypeRef)>),
    /// `[T; N]` — a fixed-size array type. The length is a const argument
    /// in annotation position, so it stays in the eval-free
    /// [`ConstArgRef`] domain (a `const { ... }` block keeps its
    /// [`ConstArgRef::Block`] shape and is rejected by the mirror pass).
    Array {
        elem: Box<TypeRef>,
        len: ConstArgRef,
    },
    Error,
}

/// One generic argument of a [`TypeRef::Apply`], syntactic and range-free.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GenericArgRef {
    Region(RegionRef),
    Type(TypeRef),
    Const(ConstArgRef),
}

/// A REGION argument, read straight off the syntax and range-free. Regions
/// never carry values and never evaluate, so unlike [`ConstArgRef`] there is
/// no firewall to keep — the whole domain is names.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RegionRef {
    /// `@a` — a named region, resolved against the enclosing binder.
    Named(String),
    /// `@_` — "there is a region here, infer it". A written token resolved
    /// locally, NOT elision: it says a region exists and declines to name
    /// it, which is exactly what a body-local annotation needs and what a
    /// signature may never say.
    Wildcard,
    /// `@a + @b` — the join. Reads as conjunction: the argument is outlived
    /// by every member, i.e. it names their greatest lower bound.
    Join(Vec<RegionRef>),
    /// A written argument that is not a region at all (`T.&::<usize>`), or
    /// broken syntax. The mirror pass carries the diagnostic.
    Error,
}

impl RegionRef {
    /// Read one region argument off its syntax node. A single token is a
    /// name or the wildcard; several are a join.
    pub fn from_ast(arg: &ast::RegionArg) -> RegionRef {
        let mut regions = arg.regions().map(|token| {
            if token.text() == "@_" {
                RegionRef::Wildcard
            } else {
                RegionRef::Named(token.text().to_owned())
            }
        });
        let Some(first) = regions.next() else {
            return RegionRef::Error;
        };
        let rest: Vec<RegionRef> = regions.collect();
        if rest.is_empty() {
            return first;
        }
        let mut all = vec![first];
        all.extend(rest);
        RegionRef::Join(all)
    }
}

/// A const argument in *annotation* position, read straight off the syntax
/// — the annotation firewall: const eval never runs on this path, so only
/// literal-shaped values and (const-param) names are representable. A
/// `const { ... }` block keeps its shape as [`ConstArgRef::Block`] so the
/// diagnostics pass can reject it cleanly; it never lowers to a value.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ConstArgRef {
    Int(u128),
    Str(String),
    Bool(bool),
    Char(char),
    /// `const N` — a name forced to a value reading; resolved against the
    /// enclosing binder's const params during lowering.
    Name(String),
    /// `const { ... }` — rejected in annotation position (the eval-free
    /// path); expression-position turbofish on *functions* still accepts
    /// blocks through the ordinary const-block machinery.
    Block,
    /// Broken source (a parse error covers it) or an overflowing literal
    /// (the diagnostics pass reports it).
    Error,
}

impl TypeRef {
    fn fn_of(
        params: Vec<Option<ast::Type>>,
        ret: Option<ast::RetType>,
        unsafe_to_call: bool,
    ) -> TypeRef {
        TypeRef::Fn {
            params: params
                .into_iter()
                .map(|ty| ty.map_or(TypeRef::Error, TypeRef::from_ast))
                .collect(),
            ret: ret
                .and_then(|rt| rt.ty())
                .map(|t| Box::new(TypeRef::from_ast(t))),
            unsafe_to_call,
        }
    }

    pub fn from_ast(ty: ast::Type) -> TypeRef {
        match ty {
            ast::Type::UnitType(_) => TypeRef::Unit,
            ast::Type::NeverType(_) => TypeRef::Never,
            ast::Type::FnType(it) => {
                TypeRef::fn_of(it.params_types(), it.ret_type(), it.is_unsafe())
            }
            // `F: Fn(A) -> R` (#223): the bound is kept as the fn type a
            // value of `F` is called as.
            ast::Type::FnBound(it) => {
                TypeRef::fn_of(it.params_types(), it.ret_type(), it.is_unsafe())
            }
            ast::Type::RawPtrType(it) => match it.ty() {
                Some(inner) => TypeRef::RawPtr {
                    inner: Box::new(TypeRef::from_ast(inner)),
                },
                None => TypeRef::Error,
            },
            // `T.&::<@a>` / `T.&mut::<@a>` — a safe borrow type. Exactly
            // one region argument is meaningful here; the mirror pass
            // reports a wrong count or a wrong KIND (`T.&::<usize>`), which
            // arrives as `RegionRef::Error` so checking still sees a borrow
            // of the right referent.
            ast::Type::BorrowType(it) => match it.ty() {
                Some(inner) => TypeRef::Borrow {
                    mutable: it.is_mut(),
                    region: borrow_region_from_ast(&it),
                    inner: Box::new(TypeRef::from_ast(inner)),
                },
                None => TypeRef::Error,
            },
            ast::Type::PathType(it) => match it.generic_arg_list() {
                Some(list) => match it.name_ref() {
                    Some(name) => TypeRef::Apply {
                        name: name.text(),
                        args: generic_args_from_ast(&list),
                    },
                    None => TypeRef::Error,
                },
                None => match (it.name_ref(), it.variant_name_ref()) {
                    (Some(enum_name), Some(variant)) => TypeRef::Variant {
                        enum_name: enum_name.text(),
                        variant: variant.text(),
                    },
                    (Some(name), None) => TypeRef::Path(name.text()),
                    (None, _) => TypeRef::Error,
                },
            },
            ast::Type::HoleType(_) => TypeRef::Hole,
            ast::Type::RecordType(it) => {
                let mut fields: Vec<(String, TypeRef)> = it
                    .fields()
                    .filter_map(|field| {
                        // A field without a name is broken source (the parse
                        // error covers it); nothing meaningful to keep.
                        let name = field.name()?.text();
                        let ty = field.ty().map(TypeRef::from_ast).unwrap_or(TypeRef::Error);
                        Some((name, ty))
                    })
                    .collect();
                // Canonicalize: sorted by name, so field order in source is
                // irrelevant to the type. Duplicate fields keep the FIRST
                // occurrence (the stable sort preserves source order among
                // equals): validation already errors on the duplicate, this
                // is recovery, not semantics.
                fields.sort_by(|(a, _), (b, _)| a.cmp(b));
                fields.dedup_by(|second, first| second.0 == first.0);
                TypeRef::Record(fields)
            }
            ast::Type::ArrayType(it) => {
                let elem = it.ty().map(TypeRef::from_ast).unwrap_or(TypeRef::Error);
                let len = it
                    .len()
                    .map(|arg| const_arg_ref_from_ast(&arg))
                    .unwrap_or(ConstArgRef::Error);
                TypeRef::Array {
                    elem: Box::new(elem),
                    len,
                }
            }
        }
    }

    pub fn from_opt_ast(ty: Option<ast::Type>) -> Option<TypeRef> {
        ty.map(TypeRef::from_ast)
    }

    /// Whether a `_` is written anywhere inside this reference. Narrower
    /// than `!is_fully_typed()`, which also counts a return-type-less `fn`
    /// type — this asks only about holes the user actually wrote, for
    /// positions that must name a type OUTRIGHT (a named `Self` argument:
    /// it selects the impl, and v1's impls are all ground).
    pub fn contains_hole(&self) -> bool {
        match self {
            TypeRef::Hole => true,
            TypeRef::Unit
            | TypeRef::Never
            | TypeRef::Path(_)
            | TypeRef::Variant { .. }
            | TypeRef::Error => false,
            TypeRef::Fn { params, ret, .. } => {
                params.iter().any(TypeRef::contains_hole)
                    || ret.as_ref().is_some_and(|r| r.contains_hole())
            }
            TypeRef::RawPtr { inner, .. } | TypeRef::Borrow { inner, .. } => inner.contains_hole(),
            TypeRef::Apply { args, .. } => args.iter().any(|arg| match arg {
                GenericArgRef::Type(ty) => ty.contains_hole(),
                // Neither a const arg (never inferred, TR06) nor a region can
                // be a `_` hole in this sense — a region's `@_` is a region
                // question, answered by the outlives module.
                GenericArgRef::Region(_) | GenericArgRef::Const(_) => false,
            }),
            TypeRef::Record(fields) => fields.iter().any(|(_, ty)| ty.contains_hole()),
            TypeRef::Array { elem, .. } => elem.contains_hole(),
        }
    }

    pub fn is_fully_typed(&self) -> bool {
        match self {
            TypeRef::Hole => false,
            TypeRef::Unit
            | TypeRef::Never
            | TypeRef::Path(_)
            | TypeRef::Variant { .. }
            | TypeRef::Error => true,
            TypeRef::Fn { params, ret, .. } => {
                params.iter().all(TypeRef::is_fully_typed)
                    && ret.as_ref().is_some_and(|r| r.is_fully_typed())
            }
            // A borrow's REGION is not part of "fully typed": a missing or
            // wildcard region is a region question, reported as one.
            TypeRef::RawPtr { inner, .. } | TypeRef::Borrow { inner, .. } => inner.is_fully_typed(),
            TypeRef::Apply { args, .. } => args.iter().all(|arg| match arg {
                GenericArgRef::Type(ty) => ty.is_fully_typed(),
                // Const args are never inferred (TR06) — a written one is
                // always "fully typed"; whether it is *legal* is a
                // different question (the diagnostics pass). Regions are
                // outside the type question entirely.
                GenericArgRef::Region(_) | GenericArgRef::Const(_) => true,
            }),
            TypeRef::Record(fields) => fields.iter().all(|(_, ty)| ty.is_fully_typed()),
            // The length is a written const value, never inferred (same
            // reasoning as `Apply`'s const args).
            TypeRef::Array { elem, .. } => elem.is_fully_typed(),
        }
    }

    /// Whether an fn type is written anywhere inside this reference —
    /// syntactic, like everything else on `TypeRef`. Used to keep fn
    /// values out of the const-arg domain at the *declaration*
    /// (TR06: concrete data types only — a const param's type may not
    /// mention one — see
    /// [`crate::diag::FN_CONST_ARG`]). A `Path` naming a `type` item whose
    /// underlying record smuggles an fn field is not seen here; the
    /// mention-side belt in inference shares the same (nominal-opaque)
    /// blind spot — acceptable while nominal types are identity-only.
    pub fn mentions_fn(&self) -> bool {
        match self {
            TypeRef::Fn { .. } => true,
            TypeRef::RawPtr { inner, .. } | TypeRef::Borrow { inner, .. } => inner.mentions_fn(),
            TypeRef::Record(fields) => fields.iter().any(|(_, ty)| ty.mentions_fn()),
            TypeRef::Array { elem, .. } => elem.mentions_fn(),
            TypeRef::Apply { args, .. } => args.iter().any(|arg| match arg {
                GenericArgRef::Type(ty) => ty.mentions_fn(),
                GenericArgRef::Region(_) | GenericArgRef::Const(_) => false,
            }),
            TypeRef::Unit
            | TypeRef::Never
            | TypeRef::Path(_)
            | TypeRef::Variant { .. }
            | TypeRef::Hole
            | TypeRef::Error => false,
        }
    }

    /// Whether an array type is written anywhere inside this reference —
    /// the array twin of [`TypeRef::mentions_fn`], with the same use: array
    /// VALUES stay outside the const-arg domain for now (the ruled domain
    /// is builtins + records + variants), so a const param whose declared
    /// type mentions one is rejected at the declaration (and, as a belt, at
    /// every mention — both render [`crate::diag::ARRAY_CONST_ARG`]). Same
    /// nominal-opaque blind spot as `mentions_fn`.
    pub fn mentions_array(&self) -> bool {
        match self {
            TypeRef::Array { .. } => true,
            TypeRef::RawPtr { inner, .. } | TypeRef::Borrow { inner, .. } => inner.mentions_array(),
            TypeRef::Record(fields) => fields.iter().any(|(_, ty)| ty.mentions_array()),
            TypeRef::Fn { params, ret, .. } => {
                params.iter().any(TypeRef::mentions_array)
                    || ret.as_ref().is_some_and(|ret| ret.mentions_array())
            }
            TypeRef::Apply { args, .. } => args.iter().any(|arg| match arg {
                GenericArgRef::Type(ty) => ty.mentions_array(),
                GenericArgRef::Region(_) | GenericArgRef::Const(_) => false,
            }),
            TypeRef::Unit
            | TypeRef::Never
            | TypeRef::Path(_)
            | TypeRef::Variant { .. }
            | TypeRef::Hole
            | TypeRef::Error => false,
        }
    }
}

/// The region written on a borrow operator's own turbofish
/// (`T.&mut::<@a>`). `None` when no turbofish was written at all — the
/// no-elision rule makes that an error in signature position, and the
/// mirror pass says so; `Some(RegionRef::Error)` when something was written
/// that is not a region.
fn borrow_region_from_ast(borrow: &ast::BorrowType) -> Option<RegionRef> {
    let list = borrow.generic_arg_list()?;
    let mut args = list.args();
    let first = args.next()?;
    // More than one argument is a wrong-arity mention; keep the first so
    // the referent still checks, and let the mirror pass report the count.
    Some(match first {
        ast::GenericArg::RegionArg(region) => RegionRef::from_ast(&region),
        _ => RegionRef::Error,
    })
}

/// Read a turbofish in *annotation* position, range-free. Const arguments
/// keep only their literal shape ([`ConstArgRef`]) — the firewall: nothing
/// here can require evaluation.
pub(crate) fn generic_args_from_ast(list: &ast::GenericArgList) -> Vec<GenericArgRef> {
    list.args()
        .map(|arg| match arg {
            ast::GenericArg::RegionArg(region) => {
                GenericArgRef::Region(RegionRef::from_ast(&region))
            }
            ast::GenericArg::TypeArg(ty_arg) => {
                GenericArgRef::Type(ty_arg.ty().map(TypeRef::from_ast).unwrap_or(TypeRef::Error))
            }
            ast::GenericArg::ConstArg(const_arg) => {
                GenericArgRef::Const(const_arg_ref_from_ast(&const_arg))
            }
            // TR01's named arguments name a TRAIT's `Self`; no annotation
            // position takes one (the diagnostics pass says so). Range-free
            // lowering keeps the arity, so the argument counts as an
            // unusable type.
            ast::GenericArg::NamedArg(_) => GenericArgRef::Type(TypeRef::Error),
        })
        .collect()
}

pub(crate) fn const_arg_ref_from_ast(arg: &ast::ConstArg) -> ConstArgRef {
    match arg.expr() {
        Some(ast::Expr::Literal(lit)) => match lit.kind() {
            Some(ast::LiteralKind::Int(token)) => {
                match token.text().replace('_', "").parse() {
                    Ok(value) => ConstArgRef::Int(value),
                    // Overflow: the diagnostics pass reports it (same text
                    // as a body literal's overflow).
                    Err(_) => ConstArgRef::Error,
                }
            }
            Some(ast::LiteralKind::Str(token)) => {
                ConstArgRef::Str(crate::body::unescape(token.text()))
            }
            Some(ast::LiteralKind::Bool(value)) => ConstArgRef::Bool(value),
            // A malformed literal (`''`, `'ab'`) has no value; the lexer
            // reported it, so this is the silent broken case.
            Some(ast::LiteralKind::Char(token)) => syntax::char_literal_value(token.text())
                .map_or(ConstArgRef::Error, ConstArgRef::Char),
            None => ConstArgRef::Error,
        },
        Some(ast::Expr::PathExpr(path)) => match path.name_ref() {
            Some(name) => ConstArgRef::Name(name.text()),
            None => ConstArgRef::Error,
        },
        Some(ast::Expr::ConstBlockExpr(_)) => ConstArgRef::Block,
        _ => ConstArgRef::Error,
    }
}

/// What an `extern` item's written type MEANS as a contract (G22) — the one
/// place hir reads an `extern` item's type from, because there is no value to
/// read one off.
///
/// An UNWRITTEN return type means `()`, not an inference variable: there is
/// no body for anything to infer from and no call site may decide it, so
/// the one type a missing return can mean is the one that says "nothing
/// comes back".
///
/// Anything else the declaration might say is NOT A CONTRACT, and is
/// recorded as [`TypeRef::Error`] rather than published to mentions as a
/// type the item's value does not have: `extern` data (a non-fn type) is
/// reserved, and a `_` anywhere inside leaves part of the contract to an
/// inference with nothing to run on. Both are refused where they are
/// written; this is what keeps the refusal from also being a lie to every
/// use site — an `extern` item's value is a host function and nothing else, so a
/// signature no host function can have is no signature at all.
///
/// `extern`-specific on purpose. Every other fn type's elided return is
/// inference's business, and nothing here touches that.
fn extern_contract(type_ref: TypeRef) -> TypeRef {
    if type_ref.contains_hole() {
        return TypeRef::Error;
    }
    match type_ref {
        TypeRef::Fn {
            params,
            ret,
            unsafe_to_call,
        } => TypeRef::Fn {
            params,
            ret: Some(ret.unwrap_or_else(|| Box::new(TypeRef::Unit))),
            unsafe_to_call,
        },
        _ => TypeRef::Error,
    }
}

#[salsa::tracked(returns(ref))]
pub fn item_tree(db: &dyn Db, file: SourceFile) -> ItemTree {
    let tree = parse(db, file).tree();
    let items = tree
        .items()
        .map(|item| match &item {
            ast::Item::StaticItem(it) => {
                let generics = generics_from_fn_literal(it.body());
                let is_extern = it.declares_extern();
                let type_ref = if generics.is_empty() {
                    TypeRef::from_opt_ast(it.ty())
                        .map(|type_ref| {
                            if is_extern {
                                extern_contract(type_ref)
                            } else {
                                type_ref
                            }
                        })
                        .or_else(|| type_ref_from_fn_literal(it.body()))
                } else {
                    // A generic item's contract is the binder signature —
                    // its literal's own (mandatory, TR06) annotations, which
                    // are the only place the type params are in scope. An
                    // explicit item-level `: Type` annotation cannot
                    // mention them and is not consulted.
                    type_ref_from_fn_literal(it.body())
                };
                let name = item.name().map(|n| n.text()).unwrap_or_default();
                ItemData {
                    name,
                    kind: ItemKind::Value(if it.is_const() {
                        Constness::Const
                    } else {
                        Constness::Static
                    }),
                    type_ref,
                    generics,
                    // Superset-parsed here (validation rejects it); a
                    // value item's ceiling is its type's.
                    only_move: false,
                    // Never where a value is written (see
                    // `ast::StaticItem::declares_extern`).
                    is_extern,
                    // An `extern` item has no value to export; validation
                    // refuses the pair.
                    export_name: if is_extern { None } else { export_name(it) },
                }
            }
            ast::Item::TypeItem(it) => ItemData {
                name: item.name().map(|n| n.text()).unwrap_or_default(),
                // The declared shape lives in [`type_decl`], not here: the
                // item tree only answers name-level questions, and keeping
                // the shape out means editing a declaration's fields never
                // churns the whole file's name-level facts. The generic
                // BINDER is a name-level fact though (arity and kinds gate
                // every mention), so it lives here like a fn item's.
                kind: ItemKind::Type,
                type_ref: None,
                generics: generics_from_type_literal(it.body()),
                // The declared ceiling. Read off the item, not the type
                // literal: the clause trails the whole declaration
                // (`= struct { ... } only move;`), in the same slot `with`
                // groups use.
                only_move: item.only_clauses().any(|c| names_move(&c)),
                // Only a `static` can be `extern` (validation says so); a
                // marker written here is superset-parsed and inert.
                is_extern: false,
                export_name: None,
            },
            ast::Item::TraitItem(it) => ItemData {
                name: item.name().map(|n| n.text()).unwrap_or_default(),
                // The requirement list lives in [`trait_requirements`],
                // mirroring `type_decl`'s split. The reserved
                // `requires::<...>` binder (generic traits) is recorded
                // for arity honesty at mentions.
                kind: ItemKind::Trait,
                type_ref: None,
                generics: generics_from_param_list(
                    it.requires_def().and_then(|def| def.generic_param_list()),
                ),
                is_extern: false,
                export_name: None,
                // Superset-parsed here too: a trait classifies types, so
                // it has no ceiling of its own.
                only_move: false,
            },
        })
        .collect();
    ItemTree { items }
}

/// The declared shape of a `type` item, read *syntactically* — `TypeRef`s,
/// range-free. This is the incrementality firewall for named types: users of
/// a `type Foo` depend on this value (and never on const eval), so an edit
/// elsewhere in the declaring file backdates here and stops.
///
/// `None` when the RHS is neither a `struct` nor an `enum` literal
/// (diagnosed in [`crate::file_diagnostics`]) or the item is not a `type`
/// item at all.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TypeDeclData {
    /// `type Foo = struct { ... };` — a newtype over a record shape.
    Struct {
        /// Sorted by field name (same canonicalization as
        /// [`TypeRef::Record`]).
        fields: Vec<(String, TypeRef)>,
        /// Per field of `fields`, whether it is declared `shared mut`
        /// (#186).
        shared_mut: Vec<bool>,
    },
    /// `type Shape = enum { ... };` — an enum with positional-payload
    /// variants.
    Enum {
        /// In *source* order — a variant's index is its identity at the
        /// type and value level, so no canonicalization happens here.
        /// Duplicate names stay (validation errors on them); lookups by
        /// name find the first.
        variants: Vec<(String, Vec<TypeRef>)>,
    },
}

#[salsa::tracked(returns(ref))]
pub fn type_decl<'db>(db: &'db dyn Db, item: crate::ItemId<'db>) -> Option<TypeDeclData> {
    // A compiler-provided declaration (`scopes::synthetic_decls`): its
    // variants are syntax-shaped data, so everything downstream
    // (`enum_variants`, patterns, construction, match lowering) runs the
    // completely ordinary nominal-enum machinery on it.
    if let Some(decl) = crate::synthetic_decl(db, item) {
        return Some(TypeDeclData::Enum {
            variants: decl.variants.clone(),
        });
    }
    let ast::Item::TypeItem(decl) = item_source(db, item)? else {
        return None;
    };
    match decl.body()? {
        ast::Expr::RecordExpr(record) => {
            let (fields, shared_mut) = record_expr_fields_as_types(&record)
                .into_iter()
                .map(|(name, ty, shared_mut)| ((name, ty), shared_mut))
                .unzip();
            Some(TypeDeclData::Struct { fields, shared_mut })
        }
        ast::Expr::EnumExpr(en) => Some(TypeDeclData::Enum {
            variants: en
                .variants()
                .filter_map(|variant| {
                    // A variant without a name is broken source (the parse
                    // error covers it); nothing meaningful to keep.
                    let name = variant.name()?.text();
                    let payload = variant.payload_types().map(TypeRef::from_ast).collect();
                    Some((name, payload))
                })
                .collect(),
        }),
        _ => None,
    }
}

/// What an `ordered` type declaration fixes beyond its shape.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FixedLayoutDecl {
    /// The field names in declaration order, the order the layout places
    /// them in.
    Struct { field_order: Vec<String> },
    /// The tag type; `None` when the declaration names none (diagnosed in
    /// `syntax::validation`).
    Enum { tag: Option<TypeRef> },
}

/// The [`FixedLayoutDecl`] of an `ordered` type item; `None` for any
/// other item.
#[salsa::tracked(returns(ref))]
pub fn fixed_layout_decl<'db>(
    db: &'db dyn Db,
    item: crate::ItemId<'db>,
) -> Option<FixedLayoutDecl> {
    let ast::Item::TypeItem(decl) = item_source(db, item)? else {
        return None;
    };
    match decl.body()? {
        ast::Expr::RecordExpr(record) => {
            record.layout()?;
            let mut field_order: Vec<String> = Vec::new();
            for name in record.fields().filter_map(|field| field.name_ref()) {
                let name = name.text();
                if !field_order.contains(&name) {
                    field_order.push(name);
                }
            }
            Some(FixedLayoutDecl::Struct { field_order })
        }
        ast::Expr::EnumExpr(en) => Some(FixedLayoutDecl::Enum {
            tag: en.layout()?.tag_type().map(TypeRef::from_ast),
        }),
        _ => None,
    }
}

/// The fields of a `struct` literal used as a type declaration: each
/// field's `: Type` annotation, read as the real type syntax it now is
/// (the equals-defines respell — the colon annotates a TYPE everywhere).
/// A field without an annotation (shorthand, or the retired `name: value`
/// spelling's error recovery) keeps a [`TypeRef::Error`]; the diagnostics
/// pass carries the story. Sorted + deduplicated like
/// [`TypeRef::from_ast`] does for record *types*.
fn record_expr_fields_as_types(record: &ast::RecordExpr) -> Vec<(String, TypeRef, bool)> {
    let mut fields: Vec<(String, TypeRef, bool)> = record
        .fields()
        .filter_map(|field| {
            // A field without a name is broken source (the parse error
            // covers it); nothing meaningful to keep.
            let name = field.name_ref()?.text();
            let ty = field.ty().map(TypeRef::from_ast).unwrap_or(TypeRef::Error);
            Some((name, ty, field.shared_mut().is_some()))
        })
        .collect();
    fields.sort_by(|(a, ..), (b, ..)| a.cmp(b));
    fields.dedup_by(|second, first| second.0 == first.0);
    fields
}

/// The generic binder of `body` when it is a fn literal with one
/// (`fn::<T, const N: usize>`), range-free. Params without a name are
/// kept with an empty name (broken source; the parse error covers it) so
/// indices — a param's identity — stay aligned with what was written.
fn generics_from_fn_literal(body: Option<ast::Expr>) -> Vec<GenericParamData> {
    let Some(ast::Expr::FnLiteral(fn_lit)) = body else {
        return Vec::new();
    };
    generics_from_param_list(fn_lit.generic_param_list())
}

/// The generic binder of a `type` declaration's `struct`/`enum` literal
/// (`type Pair = struct::<T> { ... }`) — the type-declaration sibling of
/// [`generics_from_fn_literal`], same range-free discipline.
fn generics_from_type_literal(body: Option<ast::Expr>) -> Vec<GenericParamData> {
    let list = match body {
        Some(ast::Expr::RecordExpr(record)) => record.generic_param_list(),
        Some(ast::Expr::EnumExpr(en)) => en.generic_param_list(),
        _ => None,
    };
    generics_from_param_list(list)
}

/// Whether an `only ...` clause names `move` — the one ceiling below the
/// top. Unknown capability names are `validation`'s error, not this
/// function's: a ceiling that names nothing the language knows about caps
/// nothing.
fn names_move(clause: &ast::OnlyClause) -> bool {
    clause.capabilities().any(|name| name.text() == "move")
}

/// Whether a written bound names the `forget` CAPABILITY rather than a
/// trait. The capability vocabulary is the language's, not a file's (see
/// `syntax::CAPABILITIES`): a bound spelling one of its words asks for a
/// capability wherever it is written, so no scope lookup can turn `forget`
/// into somebody's trait.
///
/// A BARE path only, which is the same line `syntax::validation` draws:
/// `forget::<usize>` is not this capability wearing arguments, it is a
/// shape validation already refuses as "a bound is a bare trait name", and
/// the two layers have to agree about that or one of them would silently
/// grant a bound the other reported on.
fn bound_is_forget(bound: &TypeRef) -> bool {
    matches!(bound, TypeRef::Path(name) if name == "forget")
}

fn generics_from_param_list(list: Option<ast::GenericParamList>) -> Vec<GenericParamData> {
    let Some(list) = list else {
        return Vec::new();
    };
    list.params()
        .map(|param| match param {
            // A region param's NAME carries its sigil (`@a`), so region and
            // type names live in disjoint spelling spaces and one binder
            // list can hold both without a shadowing question.
            ast::GenericParam::RegionParam(it) => GenericParamData {
                name: it.name().unwrap_or_default(),
                kind: GenericParamKind::Region,
                bounds: Vec::new(),
                outlives: it.bounds().map(|token| token.text().to_owned()).collect(),
                // A region names a duration, never a value, so nothing can
                // be done with one and nothing needs saying about it.
                forget: false,
                fn_bound: None,
            },
            ast::GenericParam::TypeParam(it) => {
                // The written bounds split in two: a capability is the
                // language's own vocabulary and is answered here;
                // everything else is a trait name for `crate::traits` to
                // resolve per file. Splitting at the item tree means no
                // downstream consumer can mistake `forget` for a trait it
                // failed to find.
                // The fn bound is told apart by its node; a fn type or a
                // bare `Fn` in the bounds is validation's to refuse.
                let fn_bound = it.bounds().find_map(|bound| match bound {
                    ast::Type::FnBound(fn_bound) if fn_bound.is_fn() => {
                        Some(TypeRef::from_ast(ast::Type::FnBound(fn_bound)))
                    }
                    _ => None,
                });
                let written: Vec<TypeRef> = it.bounds().map(TypeRef::from_ast).collect();
                let refused = |bound: &TypeRef| match bound {
                    TypeRef::Fn { .. } => true,
                    TypeRef::Path(name) => name == syntax::FN_BOUND_NAME,
                    _ => false,
                };
                GenericParamData {
                    name: it.name().map(|n| n.text()).unwrap_or_default(),
                    kind: GenericParamKind::Type,
                    forget: written.iter().any(bound_is_forget),
                    fn_bound,
                    bounds: written
                        .into_iter()
                        .filter(|bound| !bound_is_forget(bound) && !refused(bound))
                        .collect(),
                    outlives: Vec::new(),
                }
            }
            ast::GenericParam::ConstParam(it) => GenericParamData {
                name: it.name().map(|n| n.text()).unwrap_or_default(),
                kind: GenericParamKind::Const(
                    it.ty().map(TypeRef::from_ast).unwrap_or(TypeRef::Error),
                ),
                bounds: Vec::new(),
                outlives: Vec::new(),
                // A const parameter's values are plain data — always
                // forgettable, never in need of a bound saying so.
                forget: false,
                fn_bound: None,
            },
        })
        .collect()
}

/// If `body` is a fn literal with all params typed and an explicit return type,
/// synthesize a `TypeRef::Fn` so the item acts as a hard inference firewall
/// without requiring a redundant item-level annotation. For a *generic*
/// literal this is the scheme's spelling (TR06 makes it mandatory): the
/// type-param names inside stay syntactic (`TypeRef::Path("T")`) and are
/// bound to rigid [`crate::ty::Ty::Param`]s only during lowering, against
/// [`ItemData::generics`].
fn type_ref_from_fn_literal(body: Option<ast::Expr>) -> Option<TypeRef> {
    let ast::Expr::FnLiteral(fn_lit) = body? else {
        return None;
    };
    let params: Vec<TypeRef> = fn_lit
        .param_list()?
        .params()
        .map(|p| Some(TypeRef::from_ast(p.ty()?)))
        .collect::<Option<_>>()?;
    let ret = fn_lit
        .ret_type()
        .and_then(|rt| rt.ty())
        .map(|t| Box::new(TypeRef::from_ast(t)));
    let type_ref = TypeRef::Fn {
        params,
        ret,
        unsafe_to_call: false,
    };
    type_ref.is_fully_typed().then_some(type_ref)
}

/// The syntax node for `item`, looked up by (name, disambiguator). Range
/// information enters here and only here; callers that want to stay in the
/// firewall must not feed this back into range-free queries.
///
/// `None` for MEMBER ids — a member is not an [`ast::Item`]; its syntax is
/// [`member_source`]'s business.
pub fn item_source(db: &dyn Db, item: crate::ItemId<'_>) -> Option<ast::Item> {
    if item.member(db).is_some() {
        return None;
    }
    let file = item.file(db);
    let tree = parse(db, file).tree();
    let name = item.name(db);
    let mut seen = 0;
    for ast_item in tree.items() {
        let item_name = ast_item.name().map(|n| n.text()).unwrap_or_default();
        if item_name == *name {
            if seen == item.disambiguator(db) {
                return Some(ast_item);
            }
            seen += 1;
        }
    }
    None
}

// ---- members ------------------------------------------------------------

/// Which semantic home a minted member belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MemberHome {
    /// An `impl Self { ... }` member of a type's chain.
    Inherent,
    /// A member of a trait-naming/implementer-naming impl element
    /// (`impl Display { ... }` on a type, `impl usize { ... }` on a
    /// trait). `head` is the element's written head name — the member's
    /// item name is qualified `head::name` so members of sibling impls
    /// never collide (name-keyed identity, one extra name segment).
    TraitImpl { head: String },
}

/// One semantically-supported member of a `type`/`trait` item's
/// `with`-chain, range-free. Identity is `(name, disambiguator)` —
/// NAME-KEYED, never positional: inserting a sibling
/// member doesn't change any other member's identity. For a trait-impl
/// member the name is the QUALIFIED `head::member` spelling.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MemberData {
    pub name: String,
    /// Which occurrence of `name` among the item's members (0-based) —
    /// duplicates are diagnosed, the first wins lookups.
    pub disambiguator: u32,
    /// The member's signature, synthesized from its defining fn literal's
    /// own annotations exactly like a generic item's scheme
    /// ([`type_ref_from_fn_literal`]); `None` when the member isn't fully
    /// annotated (the definition site carries the diagnostic — member
    /// signatures are always annotation-derived, so dot-call resolution
    /// never needs inference to read a head).
    pub type_ref: Option<TypeRef>,
    pub home: MemberHome,
    /// The member's OWN generic binder (`fmt = fn::<W: Write>(...)`) —
    /// live in full for trait-impl members (a requirement may be a generic
    /// fn); for an INHERENT member its REGION and TYPE params are live, and
    /// they are APPENDED to the owner's binder by [`crate::item_data`].
    ///
    /// Why not const: a member-own REGION or TYPE parameter is erased —
    /// nothing about the call's identity depends on it (regions vanish
    /// outright, type arguments are recovered by unification at the
    /// monomorphizing backend) — while a CONST parameter *is* instance
    /// identity, and the one place a member's arguments are carried
    /// (`ValueExpr::Instantiate`, whose const-arg list is read off the
    /// receiver's own type at the owner's binder indices) has no slot for
    /// one that the receiver cannot supply. The const half is rejected in
    /// `syntax::validation::reject_nested_generic_binder` and dropped here.
    pub generics: Vec<GenericParamData>,
}

impl MemberData {
    /// The member's bare (unqualified) name — `fmt` for `Display::fmt`.
    pub fn bare_name(&self) -> &str {
        match &self.home {
            MemberHome::Inherent => &self.name,
            MemberHome::TraitImpl { head } => self
                .name
                .strip_prefix(head.as_str())
                .and_then(|rest| rest.strip_prefix("::"))
                .unwrap_or(&self.name),
        }
    }
}

/// The SIGNATURE side of the member query split: range-free member
/// facts, one query per owning `type`/`trait` item — a member BODY edit
/// leaves this value unchanged, so sibling signatures (and every dot-call
/// resolution) backdate behind it. Empty for value items.
#[salsa::tracked(returns(ref))]
pub fn type_members<'db>(db: &'db dyn Db, item: crate::ItemId<'db>) -> Vec<MemberData> {
    let Some(decl) = item_source(db, item) else {
        return Vec::new();
    };
    semantic_member_sources(&decl)
        .into_iter()
        .map(|source| {
            let own = match source.member.value() {
                Some(ast::Expr::FnLiteral(fn_lit)) => {
                    generics_from_param_list(fn_lit.generic_param_list())
                }
                _ => Vec::new(),
            };
            let generics = match &source.home {
                // Regions and types — see [`MemberData::generics`]. A const
                // param here is a reserved spelling with its own
                // diagnostic; dropping it leaves its mentions resolving to
                // the owner's binder (or nothing), exactly as before.
                MemberHome::Inherent => own
                    .into_iter()
                    .filter(|param| !matches!(param.kind, GenericParamKind::Const(_)))
                    .collect(),
                MemberHome::TraitImpl { .. } => own,
            };
            MemberData {
                name: source.name,
                disambiguator: source.disambiguator,
                type_ref: type_ref_from_fn_literal(source.member.value()),
                home: source.home,
                generics,
            }
        })
        .collect()
}

/// One minted member's syntax with its identity — what
/// [`semantic_member_sources`] yields.
pub struct MemberSource {
    /// The member's item name (qualified for trait-impl members).
    pub name: String,
    pub disambiguator: u32,
    pub member: ast::Member,
    pub home: MemberHome,
}

/// Every semantically-live impl element of `decl`'s plain `with`-groups,
/// in source order, with its home — the ONE with-chain element traversal
/// shared by member minting ([`semantic_member_sources`]) and the impl
/// index (`crate::traits::trait_impls` and its syntax lookups), so
/// element identity and order can never disagree between the range-free
/// and the syntax side.
pub(crate) fn semantic_impl_elements(decl: &ast::Item) -> Vec<(ast::ImplElement, MemberHome)> {
    let mut out = Vec::new();
    for group in decl.with_groups() {
        // A group with binders or clauses is reserved wholesale: an
        // `impl Self { ... }` sitting directly in it would otherwise mint
        // an unconditional member even though validation flags the group
        // as unsupported.
        if !group.is_plain() {
            continue;
        }
        for element in group.elements() {
            // `unsafe`/`for` heads wrap their `impl` element in their own
            // node, so this direct-child enumeration already skips them —
            // they are reserved and mint nothing.
            let ast::Element::ImplElement(impl_element) = element else {
                continue;
            };
            let home = match syntax::semantic_member_context(impl_element.syntax()) {
                Some(syntax::MemberContext::Inherent) => MemberHome::Inherent,
                Some(syntax::MemberContext::TraitImpl) => {
                    let Some(head) = syntax::impl_element_bare_head(&impl_element) else {
                        continue;
                    };
                    MemberHome::TraitImpl { head: head.text() }
                }
                None => continue,
            };
            out.push((impl_element, home));
        }
    }
    out
}

/// Every member the current semantics MINT an item for, in source
/// order, each with its name-keyed disambiguator: the `=`-defined
/// `fn`-literal members of semantically-live impl elements sitting
/// DIRECTLY in plain `with { ... }` groups — `impl Self` on a type
/// (inherent), `impl Trait` on a NON-generic type, `impl Type` on a
/// non-generic trait (no binders, no clauses, no `unsafe`/`for` heads —
/// everything else is parse-and-reserve and mints nothing).
///
/// The enumeration [`type_members`] and [`member_source`] go through —
/// built on the same element traversal ([`semantic_impl_elements`]) as
/// the impl index, so identity always agrees between the range-free and
/// the syntax side.
pub fn semantic_member_sources(decl: &ast::Item) -> Vec<MemberSource> {
    let mut seen: rustc_hash::FxHashMap<String, u32> = rustc_hash::FxHashMap::default();
    let mut out = Vec::new();
    {
        for (impl_element, home) in semantic_impl_elements(decl) {
            for member in impl_element.members() {
                // Reserved spellings (`type`/`const` members) parse but
                // mint nothing — validation flags them as not supported
                // yet, and minting an item anyway would make that
                // reservation a lie: the member would still dot-call.
                if member.type_token().is_some() || member.const_token().is_some() {
                    continue;
                }
                // Colon-declares and non-fn values mint nothing — they are
                // rejected at the definition site (validation), and a
                // minted item for them would have nothing to check.
                if !matches!(member.value(), Some(ast::Expr::FnLiteral(_))) {
                    continue;
                }
                let Some(name) = member.name() else {
                    continue;
                };
                let name = name.text();
                if name.is_empty() {
                    continue;
                }
                let name = match &home {
                    MemberHome::Inherent => name,
                    MemberHome::TraitImpl { head } => format!("{head}::{name}"),
                };
                let disambiguator = seen.entry(name.clone()).or_insert(0);
                out.push(MemberSource {
                    name: name.clone(),
                    disambiguator: *disambiguator,
                    member,
                    home: home.clone(),
                });
                *disambiguator += 1;
            }
        }
    }
    out
}

/// The syntax node of a MEMBER id — the member-side sibling of
/// [`item_source`]. `None` for top-level ids and vanished members.
pub fn member_source(db: &dyn Db, item: crate::ItemId<'_>) -> Option<ast::Member> {
    let (member_name, member_dis) = item.member(db)?;
    let owner = crate::member_owner(db, item)?;
    let decl = item_source(db, owner)?;
    semantic_member_sources(&decl)
        .into_iter()
        .find(|source| source.name == member_name && source.disambiguator == member_dis)
        .map(|source| source.member)
}

// ---- trait declarations -------------------------------------------------

/// One requirement of a trait declaration (`fmt: fn::<W: Write>(W,
/// Self) -> W;`), range-free. Identity is the position in
/// [`trait_requirements`]'s list AND the name (first occurrence of a
/// duplicated name wins lookups; the duplicate is diagnosed).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TraitRequirement {
    pub name: String,
    /// The requirement's signature, synthesized from the colon-declared
    /// fn signature's annotations ([`type_ref_from_decl_signature`]);
    /// `None` when it isn't fully written (the declaration site carries
    /// the diagnostic).
    pub sig: Option<TypeRef>,
    /// The requirement's own generic binder (`fn::<W: Write>`), bounds
    /// included.
    pub generics: Vec<GenericParamData>,
}

/// The requirements a `trait` item declares, in source order — the
/// trait-side counterpart of [`type_decl`], and the same incrementality
/// firewall. Only live colon-declared fn-signature members enter;
/// reserved spellings (defaults, associated types/consts) are skipped
/// (validation carries their story). Empty for non-trait items.
#[salsa::tracked(returns(ref))]
pub fn trait_requirements<'db>(db: &'db dyn Db, item: crate::ItemId<'db>) -> Vec<TraitRequirement> {
    let Some(ast::Item::TraitItem(decl)) = item_source(db, item) else {
        return Vec::new();
    };
    let Some(requires) = decl.requires_def() else {
        return Vec::new();
    };
    let mut out: Vec<TraitRequirement> = Vec::new();
    for member in requires.members() {
        if member.type_token().is_some()
            || member.const_token().is_some()
            || member.eq_token().is_some()
            || member.colon_token().is_none()
        {
            continue;
        }
        let Some(name) = member.name() else {
            continue;
        };
        let name = name.text();
        if name.is_empty() || out.iter().any(|req| req.name == name) {
            continue;
        }
        let (sig, generics) = match member.ty() {
            Some(ast::Type::FnType(fn_type)) => (
                type_ref_from_decl_signature(&fn_type),
                generics_from_param_list(fn_type.generic_param_list()),
            ),
            _ => (None, Vec::new()),
        };
        out.push(TraitRequirement {
            name,
            sig,
            generics,
        });
    }
    out
}

/// The RESERVED associated-type names a trait declares (`type Item;` in
/// its `requires` block), in source order. Associated types are reserved —
/// nothing lowers them — but a qualified path naming one must say so
/// (`Trait::<Self = T>::Item`) instead of claiming the trait has no such
/// requirement.
#[salsa::tracked(returns(ref))]
pub fn trait_assoc_types<'db>(db: &'db dyn Db, item: crate::ItemId<'db>) -> Vec<String> {
    let Some(ast::Item::TraitItem(decl)) = item_source(db, item) else {
        return Vec::new();
    };
    let Some(requires) = decl.requires_def() else {
        return Vec::new();
    };
    requires
        .members()
        .filter(|member| member.type_token().is_some())
        .filter_map(|member| member.name())
        .map(|name| name.text())
        .filter(|name| !name.is_empty())
        .collect()
}

/// Synthesize a [`TypeRef::Fn`] from a colon-declared member signature
/// (`fn::<W: Write>(W) -> W`). `None` when a parameter type or the return type is
/// missing or holds a hole, or the signature carries the `unsafe` marker.
fn type_ref_from_decl_signature(fn_type: &ast::FnType) -> Option<TypeRef> {
    if fn_type.unsafe_token().is_some() {
        return None;
    }
    let params: Vec<TypeRef> = fn_type
        .param_list()?
        .params()
        .map(|p| Some(TypeRef::from_ast(p.ty()?)))
        .collect::<Option<_>>()?;
    let ret = fn_type
        .ret_type()
        .and_then(|rt| rt.ty())
        .map(|t| Box::new(TypeRef::from_ast(t)));
    let type_ref = TypeRef::Fn {
        params,
        ret,
        // The early return above rules out the `unsafe` marker on this
        // path: an unsafe-to-call REQUIREMENT is still reserved, so
        // nothing here can lower one.
        unsafe_to_call: false,
    };
    type_ref.is_fully_typed().then_some(type_ref)
}
