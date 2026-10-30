//! The type representation and the per-item signature query.

use std::ops::ControlFlow;
use std::sync::Arc;

use base_db::{Db, SourceFile};
use ena::unify::{InPlaceUnificationTable, NoError, UnifyKey, UnifyValue};
use rustc_hash::FxHashMap;

use crate::constraint::Cause;
use crate::item_tree::{
    ConstArgRef, GenericArgRef, GenericParamKind, RegionRef, TypeRef, type_decl,
};
use crate::scopes::{Resolution, type_scope};
use crate::{ItemId, ItemLoc};

/// The build target's pointer width, which `usize`/`isize` follow: wasm32's,
/// in the checker, the interpreter and the backend alike (T26). `into`
/// assumes only [`Scalar::MIN_POINTER_BITS`].
// TODO(#328): a second target makes this a per-target parameter
// (the targets listed in `must.toml`), and the `usize`/`isize` carriers of
// `IntValue` with it.
pub const POINTER_BITS: u32 = 32;

// The `usize`/`isize` carriers of `IntValue`, `u32` and `i32`, are this wide.
const _: () = assert!(u32::BITS == POINTER_BITS);

/// One of the integer scalar types: signed/unsigned × 8/16/32/64 bits,
/// plus the pointer-sized pair. `usize` remains the index/count type
/// everywhere (indexing, array lengths, alloc counts); the pair is
/// [`POINTER_BITS`] wide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntKind {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    Usize,
    Isize,
}

impl IntKind {
    pub const ALL: [IntKind; 10] = [
        IntKind::I8,
        IntKind::I16,
        IntKind::I32,
        IntKind::I64,
        IntKind::U8,
        IntKind::U16,
        IntKind::U32,
        IntKind::U64,
        IntKind::Usize,
        IntKind::Isize,
    ];

    pub fn name(self) -> &'static str {
        match self {
            IntKind::I8 => "i8",
            IntKind::I16 => "i16",
            IntKind::I32 => "i32",
            IntKind::I64 => "i64",
            IntKind::U8 => "u8",
            IntKind::U16 => "u16",
            IntKind::U32 => "u32",
            IntKind::U64 => "u64",
            IntKind::Usize => "usize",
            IntKind::Isize => "isize",
        }
    }

    /// The width in bits on the build target: [`POINTER_BITS`] for the
    /// pointer-sized pair.
    pub fn target_bits(self) -> u32 {
        self.bits().unwrap_or(POINTER_BITS)
    }

    /// The width in bits, or `None` for the pointer-sized pair, whose width
    /// is the target's.
    pub fn bits(self) -> Option<u32> {
        match self {
            IntKind::I8 | IntKind::U8 => Some(8),
            IntKind::I16 | IntKind::U16 => Some(16),
            IntKind::I32 | IntKind::U32 => Some(32),
            IntKind::I64 | IntKind::U64 => Some(64),
            IntKind::Usize | IntKind::Isize => None,
        }
    }

    pub fn is_signed(self) -> bool {
        matches!(
            self,
            IntKind::I8 | IntKind::I16 | IntKind::I32 | IntKind::I64 | IntKind::Isize
        )
    }

    pub fn by_name(name: &str) -> Option<IntKind> {
        IntKind::ALL
            .iter()
            .copied()
            .find(|kind| kind.name() == name)
    }
}

/// What `into` and `try_into` convert between: an integer type or `char`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scalar {
    Int(IntKind),
    Char,
}

impl Scalar {
    /// The scalar `ty` is, if it is one.
    pub fn of(ty: &Ty) -> Option<Scalar> {
        match ty {
            Ty::Int(kind) => Some(Scalar::Int(*kind)),
            Ty::Char => Some(Scalar::Char),
            _ => None,
        }
    }

    pub fn ty(self) -> Ty {
        match self {
            Scalar::Int(kind) => Ty::Int(kind),
            Scalar::Char => Ty::Char,
        }
    }

    /// The fewest bits a pointer, so `usize`/`isize`, has on any target.
    pub const MIN_POINTER_BITS: u32 = 16;

    /// The codepoints a `char` cannot hold.
    pub const SURROGATES: std::ops::RangeInclusive<u32> = 0xD800..=0xDFFF;

    /// Whether `x.into::<to>()` is allowed on a `self` value: `to` holds
    /// every value `self` can hold, on every target. Pointers are at least
    /// [`Self::MIN_POINTER_BITS`] wide, with no upper bound promised, so
    /// `u16` converts to `usize` while nothing converts out of `usize` or
    /// `isize` but the type itself. `char` is the codepoints minus
    /// [`Self::SURROGATES`], so of the integers only `u8` stays below them
    /// and converts to it.
    pub fn converts_losslessly_to(self, to: Scalar) -> bool {
        if self == to {
            return true;
        }
        if matches!(self, Scalar::Int(IntKind::Usize | IntKind::Isize)) {
            return false;
        }
        let (from_min, from_max) = self.portable_bounds();
        let (to_min, to_max) = match to {
            Scalar::Char => (0, i128::from(*Self::SURROGATES.start()) - 1),
            Scalar::Int(_) => to.portable_bounds(),
        };
        to_min <= from_min && from_max <= to_max
    }

    /// The least and greatest value of `self` on every target: `usize` and
    /// `isize` count as [`Self::MIN_POINTER_BITS`] wide. For `char` the
    /// range includes [`Self::SURROGATES`], which are not values.
    fn portable_bounds(self) -> (i128, i128) {
        let kind = match self {
            Scalar::Char => return (0, i128::from(u32::from(char::MAX))),
            Scalar::Int(kind) => kind,
        };
        let bits = kind.bits().unwrap_or(Self::MIN_POINTER_BITS);
        if kind.is_signed() {
            (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
        } else {
            (0, (1i128 << bits) - 1)
        }
    }

    pub fn display(self) -> &'static str {
        match self {
            Scalar::Int(kind) => kind.name(),
            Scalar::Char => "char",
        }
    }
}

/// The checked-arithmetic surface an [`IntValue`] variant's carrier must
/// offer — the ONLY way the interpreter touches a typed integer's value, so
/// the "value fits its kind" invariant can never be violated by an
/// operation (every op is a primitive `checked_*`, and every result is a
/// right-sized primitive again). Implemented for the Rust primitives
/// `u8`..`i64` via the macro below; `usize`/`isize` reuse the `u32`/`i32`
/// impls.
pub(crate) trait Number: Copy {
    fn checked_add(self, rhs: Self) -> Option<Self>;
    fn checked_sub(self, rhs: Self) -> Option<Self>;
    fn checked_mul(self, rhs: Self) -> Option<Self>;
    fn checked_div(self, rhs: Self) -> Option<Self>;
    /// Truncated remainder; `None` only for a zero divisor (`MIN % -1` is `Some(0)`: it fits).
    fn checked_rem(self, rhs: Self) -> Option<Self>;
    fn checked_neg(self) -> Option<Self>;
    /// The value widened to the interpreter's `i128` carrier — lossless for
    /// every implementor (all fit in `i128`), used for display and for the
    /// same-kind comparison the machine runs.
    fn to_i128(self) -> i128;
    /// The value's two's-complement bits, extended to 64 by its own
    /// signedness.
    fn to_i64_bits(self) -> i64;
    /// The value narrowed from the `i128` carrier, or `None` when it does
    /// not fit — the range check that makes an out-of-range [`IntValue`]
    /// unrepresentable.
    fn from_i128(value: i128) -> Option<Self>;
}

macro_rules! impl_number {
    ($($t:ty),*) => {$(
        impl Number for $t {
            fn checked_add(self, rhs: Self) -> Option<Self> { <$t>::checked_add(self, rhs) }
            fn checked_sub(self, rhs: Self) -> Option<Self> { <$t>::checked_sub(self, rhs) }
            fn checked_mul(self, rhs: Self) -> Option<Self> { <$t>::checked_mul(self, rhs) }
            fn checked_div(self, rhs: Self) -> Option<Self> { <$t>::checked_div(self, rhs) }
            fn checked_rem(self, rhs: Self) -> Option<Self> {
                if rhs == 0 { None } else { Some(<$t>::wrapping_rem(self, rhs)) }
            }
            fn checked_neg(self) -> Option<Self> { <$t>::checked_neg(self) }
            fn to_i128(self) -> i128 { self as i128 }
            fn to_i64_bits(self) -> i64 { self as i64 }
            fn from_i128(value: i128) -> Option<Self> { <$t>::try_from(value).ok() }
        }
    )*};
}

impl_number!(i8, i16, i32, i64, u8, u16, u32, u64);

/// The ONE canonical `(variant, carrier)` list behind [`IntValue`]: the
/// enum itself and EVERY dispatch over it (kind, construction, widening,
/// negation, the binary ops) are generated from this list, so a future kind
/// (`u128`, `i128`) is added here and nowhere else — the moment it enters
/// the list, every dispatch grows its arm in the same expansion, and
/// [`IntValue::new`]'s generated match on [`IntKind`] refuses to compile
/// until the kind exists there too (and vice versa: a new [`IntKind`]
/// variant makes that match non-exhaustive). No generated dispatch carries
/// a bare `_` arm, so a variant can never silently fall through to a wrong
/// answer.
macro_rules! with_int_value_variants {
    ($m:ident) => {
        $m! {
            (I8, i8),
            (I16, i16),
            (I32, i32),
            (I64, i64),
            (U8, u8),
            (U16, u16),
            (U32, u32),
            (U64, u64),
            (Usize, u32),
            (Isize, i32)
        }
    };
}

macro_rules! declare_int_value {
    ($(($variant:ident, $carrier:ty)),* $(,)?) => {
        /// A typed integer value — the carrier both `mir::Const` and
        /// `eval::Value` use: the machine's typed-memory philosophy applied
        /// to scalars (every runtime integer knows its width). One variant
        /// per [`IntKind`], each holding its right-sized carrier, so "the
        /// value fits its kind" is a STRUCTURAL invariant — an out-of-range
        /// value is simply unrepresentable. `usize`/`isize` map to the
        /// `u32`/`i32` carriers. All
        /// construction from a wide `i128` goes through the one fallible
        /// [`IntValue::new`], and all arithmetic through the checked
        /// `Number` surface, so neither can produce an out-of-range value.
        /// Generated — variants and all dispatch — from the single
        /// `with_int_value_variants` list.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum IntValue {
            $($variant($carrier),)*
        }

        impl IntValue {
            /// The integer type of this value.
            pub fn kind(self) -> IntKind {
                match self {
                    $(IntValue::$variant(_) => IntKind::$variant,)*
                }
            }

            /// The value widened to the interpreter's `i128` carrier —
            /// lossless, for display and same-kind comparison.
            pub fn to_i128(self) -> i128 {
                match self {
                    $(IntValue::$variant(v) => Number::to_i128(v),)*
                }
            }

            /// The value's bits in a 64-bit register: sign-extended for a
            /// signed kind, zero-extended for an unsigned one, so
            /// `u64::MAX` reads as -1.
            pub fn to_i64_bits(self) -> i64 {
                match self {
                    $(IntValue::$variant(v) => Number::to_i64_bits(v),)*
                }
            }

            /// The least value of `kind` on the build target.
            pub fn min_of(kind: IntKind) -> IntValue {
                match kind {
                    $(IntKind::$variant => IntValue::$variant(<$carrier>::MIN),)*
                }
            }

            /// The greatest value of `kind` on the build target.
            pub fn max_of(kind: IntKind) -> IntValue {
                match kind {
                    $(IntKind::$variant => IntValue::$variant(<$carrier>::MAX),)*
                }
            }

            /// The one fallible construction from a wide value: `Some` iff
            /// `value` fits `kind`, otherwise `None` (the value is
            /// unrepresentable at that width). This is where literal range
            /// checking lands.
            pub fn new(kind: IntKind, value: i128) -> Option<IntValue> {
                Some(match kind {
                    $(IntKind::$variant => IntValue::$variant(Number::from_i128(value)?),)*
                })
            }

            /// A written integer literal at `kind`: its magnitude, negated
            /// when a `-` precedes it, or `None` when the signed value does
            /// not fit. Every literal range check and every constant built
            /// from a literal go through here, so a literal that passes the
            /// check always has a constant.
            pub fn from_literal(kind: IntKind, magnitude: u128, negative: bool) -> Option<IntValue> {
                let value = if negative {
                    0i128.checked_sub_unsigned(magnitude)?
                } else {
                    i128::try_from(magnitude).ok()?
                };
                IntValue::new(kind, value)
            }

            /// `-self`, or `None` on overflow (every non-zero unsigned
            /// operand, and the signed minimum) — the checked negation the
            /// machine's unary `-` runs.
            pub fn checked_neg(self) -> Option<IntValue> {
                Some(match self {
                    $(IntValue::$variant(v) => IntValue::$variant(Number::checked_neg(v)?),)*
                })
            }

            declare_int_value_binops! {
                [$(($variant, $carrier)),*]
                checked_add checked_sub checked_mul checked_div checked_rem
            }
        }
    };
}

/// The checked binary ops, each dispatching a `Number` op over two
/// SAME-KIND [`IntValue`]s and re-wrapping the result in that variant.
/// Mixed kinds (impossible in a checked program — the machine traps them
/// ill-typed before calling these) yield `None`. The mismatch arms
/// enumerate every left-hand variant from the same canonical list as the
/// same-kind arms — no bare `_` arm — so a variant added to the list gets
/// its same-kind arm in the same expansion and can never be misreported as
/// a mismatch/overflow.
macro_rules! declare_int_value_binops {
    ([$(($variant:ident, $carrier:ty)),*]) => {};
    ([$(($variant:ident, $carrier:ty)),*] $name:ident $($rest:ident)*) => {
        pub fn $name(self, rhs: IntValue) -> Option<IntValue> {
            Some(match (self, rhs) {
                $(
                    (IntValue::$variant(a), IntValue::$variant(b)) => {
                        IntValue::$variant(Number::$name(a, b)?)
                    }
                )*
                $(
                    (IntValue::$variant(_), _) => return None,
                )*
            })
        }
        declare_int_value_binops! { [$(($variant, $carrier)),*] $($rest)* }
    };
}

with_int_value_variants!(declare_int_value);

impl IntValue {
    // The kind-pinned extractors live OUTSIDE the generated dispatch on
    // purpose: each names exactly one variant, and every other kind —
    // including any future one — must keep answering `None` (the checker
    // pins these argument positions; a wrong kind is deferred-error mode).

    /// The payload if this is the `usize` kind, widened for index/count
    /// arithmetic — `None` for every other kind, which the pinning builtins
    /// trap (`add`'s index, the alloc/copy counts, repeat counts, indexing).
    pub fn usize_payload(self) -> Option<u128> {
        match self {
            IntValue::Usize(v) => Some(u128::from(v)),
            _ => None,
        }
    }

    /// The payload if this is the `isize` kind, widened for offset
    /// arithmetic — `None` for every other kind; `offset`'s argument pins
    /// this.
    pub fn isize_payload(self) -> Option<i128> {
        match self {
            IntValue::Isize(v) => Some(i128::from(v)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Ty {
    /// An unresolved inference variable. Appears in [`crate::infer::InferenceResult`]
    /// only when inference couldn't pin the type down (rendered as `_`).
    Infer(TyVar),
    /// An integer literal's NUMBER-CLASS inference variable that no
    /// defining use ever pinned. Appears only in *finished*
    /// [`crate::infer::InferenceResult`]s (during inference the number
    /// flavor lives in the unification table — see
    /// [`TyVarValue::UnknownNumber`]); rendered as `{number}`. Never
    /// defaulted: the unresolved case is a diagnostic, not a silent pick.
    UnresolvedNumber,
    Unit,
    /// `!`: the bottom type; coerces to any expected type.
    Never,
    /// One of the integer scalar types (`usize`, `u8`, `i64`, ...).
    Int(IntKind),
    Str,
    Bool,
    /// `char`: ONE Unicode scalar value — a codepoint that is not a
    /// surrogate. A primitive of its own, never an integer alias: `char`
    /// has equality and nothing else (no ordering, no arithmetic), so the
    /// operations an integer offers are exactly the ones that would let a
    /// program build a value that is not a character.
    ///
    /// Scalar values, not raw codepoints, because UTF-8 cannot encode a
    /// surrogate: admitting them would make every encoder — `str`
    /// construction, `print`, the wasm data segment — fallible for values
    /// no text ever contains. The narrower type pays for itself at the one
    /// place it costs anything — decoding text, which reads from
    /// already-valid UTF-8 and so can never produce one.
    Char,
    Fn(Arc<FnTy>),
    /// `{ x: usize, y: str }`: a structural record. Two record types are the
    /// same type exactly when their field sets are equal (same names, same
    /// types) — no subtyping, no width coercion. Fields are always sorted by
    /// name (see [`Ty::record`]), so plain equality is field-set equality.
    Record(Arc<RecordTy>),
    /// A nominal type declared by a `type` item. Identity is the
    /// declaration (the same range-free scheme as [`ItemLoc`]) plus the
    /// FULL generic-argument list in binder order — applicative: same
    /// declaration + same args = the same type everywhere, and two
    /// `Named`s unify exactly when the declarations match and the args
    /// unify pointwise (no variance of any kind). A `Named` never unifies
    /// with the structurally-identical bare record — no implicit
    /// nominal↔structural coercion in either direction. The declared shape
    /// is *not* carried here; it is projected on demand through
    /// [`type_underlying_for`] (field access, construction) and
    /// [`variant_payloads_for`], which substitute the args for the
    /// declaration's rigid params.
    Named(NamedTy),
    /// `T.&raw`: a raw pointer. Unifies exactly and equationally like everything
    /// else — pointwise pointee — with NO variance (there is no subtyping to be
    /// variant over). It carries no write permission: whether a write through
    /// it is allowed is the provenance of the place it was taken from, judged
    /// by the abstract machine, not by the type.
    RawPtr {
        pointee: Arc<Ty>,
    },
    /// `T.&::<@a>` / `T.&mut::<@a>`: a SAFE borrow. Carries its referent,
    /// its mutability and its [`Region`].
    ///
    /// Regions are related INVARIANTLY: unification of two borrow types
    /// unifies the referents and emits outlives constraints in BOTH
    /// directions (see `Constraints::relate_regions`), never an equality
    /// merge — the one implementation instruction that keeps variance a
    /// later, additive change instead of a rewrite. There is no
    /// `T.&mut` → `T.&` subtyping either: degradation is a REBORROW (the
    /// region shrinks and the parent suspends), which is a checker event,
    /// not a lattice edge.
    ///
    /// The region is part of this type's identity INSIDE hir, and nowhere
    /// else: [`Ty::erase_regions`] runs at the MIR boundary, so MIR,
    /// instance keys and the backend never see one.
    Borrow {
        mutable: bool,
        region: Region,
        referent: Arc<Ty>,
    },
    /// `[T; N]`: a fixed-size array — structural, like [`Ty::Record`]
    /// (never a `Named` declaration). Unifies exactly: element pointwise,
    /// length by plain equality with [`ConstArgValue::Error`] infectious
    /// (mirroring generic const-arg unification) — `[T; 8]` and `[T; 9]`
    /// never unify, and there is no variance and no implicit conversion.
    /// The length lives in the annotation-representable const domain
    /// (literal or rigid const param), never a computed value.
    Array {
        elem: Arc<Ty>,
        len: ConstArgValue,
    },
    /// A rigid type parameter of a generic item (`T` in `fn::<T>`).
    /// Identity is `(item, index)` — the declaring item plus the position
    /// in its binder — the same range-free scheme as [`Ty::Named`].
    /// Rigid: it unifies ONLY with itself (never with a
    /// concrete type, never bound like an inference variable), widens to
    /// nothing and nothing widens to it — inside the generic body the
    /// param is fully opaque (pass/store/return/`==` work; field access,
    /// calls, arithmetic get the ordinary diagnostics). Mentions of the
    /// item *instantiate* the signature, replacing these with fresh
    /// variables — a `Param` never leaks into a non-generic body's types.
    Param(ParamTy),
    /// Type of broken code. Infectious and silent: producing further
    /// diagnostics from an `Error` type would only be noise.
    Error,
}

/// A region: how long a borrow is good for.
///
/// Two populations, and the split is the whole design. A region written in a
/// SIGNATURE is UNIVERSAL — a rigid [`Region::Param`], opaque to the body,
/// which the body is checked *against*. A region arising inside a BODY is
/// EXISTENTIAL — a [`Region::Var`] the outlives module solves for. Nothing
/// infers a signature's regions from a body: that would make callers depend
/// on callee bodies and blame go cross-body, which the server-first
/// architecture forbids.
///
/// Regions never reach MIR. [`Ty::erase_regions`] maps every one to
/// [`Region::Erased`] at that boundary, which is what keeps borrow checking
/// a decl-level query (one check per body, not one per instantiation) and
/// keeps regions out of instance keys.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Region {
    /// `@a` declared by an enclosing binder — rigid and universal. Same
    /// `(item, index)` identity scheme as [`Ty::Param`] and
    /// [`ConstArgValue::Param`]; the name (sigil included) is display-only.
    Param {
        item: ItemLoc,
        index: u32,
        name: std::sync::Arc<str>,
    },
    /// A body-local existential region — an inference variable, identified
    /// by a per-body index. Minted by `@_`, by every borrow expression, and
    /// by every reborrow.
    Var(RegionVar),
    /// `@a + @b` — the join: outlived by every member. Kept structural
    /// rather than solved on sight, so blame can point at the written join.
    Join(Vec<Region>),
    /// The erased region — what every region becomes at the MIR boundary.
    /// Two borrow types differing only in their regions are the SAME type
    /// to MIR, codegen and instance keys.
    Erased,
    /// A region argument that was missing, of the wrong kind, or naming
    /// nothing in scope. Infectious and silent, like [`Ty::Error`].
    Error,
}

/// A body-local region inference variable's identity — its index in the
/// inference context's region table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RegionVar(pub u32);

impl Region {
    pub fn display(&self) -> String {
        match self {
            Region::Param { name, .. } => name.to_string(),
            // Reached only where a region is rendered on its own (never
            // through `Ty::display`, which elides the turbofish instead).
            Region::Var(_) => "@_".to_owned(),
            Region::Join(parts) => parts
                .iter()
                .map(Region::display)
                .collect::<Vec<_>>()
                .join(" + "),
            // Erased regions only exist below the checker, where nothing
            // renders types to users; showing the sigil alone is honest.
            Region::Erased => "@".to_owned(),
            Region::Error => "@{error}".to_owned(),
        }
    }

    /// Every region variable mentioned, including inside a join.
    pub fn vars(&self, out: &mut Vec<RegionVar>) {
        match self {
            Region::Var(var) => out.push(*var),
            Region::Join(parts) => parts.iter().for_each(|part| part.vars(out)),
            _ => {}
        }
    }
}

/// Identity of a rigid type parameter: the declaring item plus the
/// parameter's position in the item's full generic binder (type and const
/// params share one index space). The name is carried for display; it is
/// determined by `(item, index)`, so including it in equality is harmless
/// (same reasoning as [`ResolvedVariant`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ParamTy {
    /// The declaring generic item.
    pub item: ItemLoc,
    /// Position in the item's binder (`ItemData::generics`).
    pub index: u32,
    pub name: std::sync::Arc<str>,
}

/// A function type: its parameters, its result, and whether CALLING a value
/// of it needs an `unsafe { ... }` block.
///
/// Unsafety lives HERE, in the type, and not on the declaration that
/// produced the value. The reason is the hole a declaration-side rule
/// cannot close: once a function is bound to a name, passed as an argument
/// or stored in a field, the call site says only that *something* is being
/// called — so the only thing that can still demand a marker AT THE CALL is
/// the value's own type. `unsafe fn(...)` therefore travels with the value,
/// through let bindings, parameters, returns, record fields and generic
/// instantiation alike.
///
/// The two are DIFFERENT types: they unify only with themselves (see
/// `Constraints::unify`), with ONE directed conversion at check sites — a
/// safe `fn` may be used where an `unsafe fn` is expected (a value that
/// needs no vouching is fine in a position that would accept vouching),
/// never the reverse. That conversion is a no-op at run time; nothing is
/// recorded for MIR.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FnTy {
    pub params: Vec<Ty>,
    pub ret: Ty,
    /// Whether calling a value of this type needs an `unsafe { ... }` block.
    pub safety: Safety,
}

/// The safety of a function type: a constant, or during inference a variable
/// for a function whose shape is known before its safety (#168). How it is
/// solved is T19 in `docs/design/types-and-data.md`. Finished types
/// ([`resolve_finished`]) only carry constants.
///
/// [`resolve_finished`]: crate::constraint::resolve_finished
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Safety {
    Safe,
    Unsafe,
    /// Still being solved: a key in the inference table, bound to
    /// [`TyVarValue::Safety`] once something decides it.
    Infer(TyVar),
}

impl Safety {
    pub fn constant(unsafe_to_call: bool) -> Safety {
        if unsafe_to_call {
            Safety::Unsafe
        } else {
            Safety::Safe
        }
    }
}

impl FnTy {
    /// The same function type with new parts — the rebuild every structural
    /// map over a `Ty` wants (substitution, region erasure, resolution).
    /// It exists so that those maps cannot silently drop the safety:
    /// rebuilding through [`Ty::fn_type`] would turn every `unsafe fn` that
    /// survives a substitution into a safe one, which is precisely the
    /// direction the coercion is not allowed to go.
    pub fn rebuilt(&self, params: Vec<Ty>, ret: Ty) -> Ty {
        Ty::fn_type_safety(self.safety, params, ret)
    }

    /// The same function type with another safety.
    pub fn with_safety(&self, safety: Safety) -> Ty {
        Ty::fn_type_safety(safety, self.params.clone(), self.ret.clone())
    }

    /// `unsafe fn(...)`: a value of this type may only be called inside an
    /// `unsafe { ... }` block. An open safety reads as safe, which is what
    /// it becomes when inference finishes.
    pub fn unsafe_to_call(&self) -> bool {
        self.safety == Safety::Unsafe
    }
}

/// Identity of a nominal type mention: the declaration plus the full
/// generic-argument list in binder order. Non-generic declarations carry an
/// empty list. Range-free by construction (an [`ItemLoc`], types, and
/// literal const values) — nothing position-dependent may ever enter this
/// identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NamedTy {
    pub decl: ItemLoc,
    pub args: Vec<GenericArg>,
}

impl NamedTy {
    /// A mention of a non-generic declaration.
    pub fn plain(decl: ItemLoc) -> NamedTy {
        NamedTy {
            decl,
            args: Vec::new(),
        }
    }
}

/// One generic argument of a [`NamedTy`], in binder order.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GenericArg {
    /// A REGION argument. Only reachable through a region param on a TYPE
    /// declaration, which is reserved for a later arc (variance and
    /// well-formedness are undecided); the variant exists so binder arity
    /// stays honest at such a mention instead of silently shifting the
    /// other arguments' positions.
    Region(Region),
    Ty(Ty),
    Const(ConstArgValue),
}

/// A type-level *const* argument value. This is the annotation-representable
/// const domain — literal values and rigid const params — NOT the full
/// const-eval value domain: const eval never runs on the annotation path
/// (the firewall), so a `const { ... }` block can never parameterize a type
/// and everything here is readable straight off the syntax.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ConstArgValue {
    Int(u128),
    Str(std::sync::Arc<str>),
    Bool(bool),
    Char(char),
    /// A rigid const parameter of an enclosing generic binder (`N` in
    /// `Buf::<N>` inside another generic body) — the const-side sibling of
    /// [`Ty::Param`], with the same `(item, index)` identity scheme (the
    /// name is display-only, determined by the identity).
    Param {
        item: ItemLoc,
        index: u32,
        name: std::sync::Arc<str>,
    },
    /// Broken or unrepresentable (diagnosed at the use site). Infectious
    /// and silent in comparisons, like [`Ty::Error`]: it unifies with any
    /// const value so broken mentions don't cascade.
    Error,
}

impl ConstArgValue {
    pub fn display(&self) -> String {
        match self {
            ConstArgValue::Int(v) => v.to_string(),
            ConstArgValue::Str(s) => format!("{s:?}"),
            ConstArgValue::Bool(b) => b.to_string(),
            ConstArgValue::Char(c) => format!("{c:?}"),
            ConstArgValue::Param { name, .. } => name.to_string(),
            ConstArgValue::Error => "{error}".to_owned(),
        }
    }
}

impl GenericArg {
    pub fn display(&self) -> String {
        match self {
            GenericArg::Region(region) => region.display(),
            GenericArg::Ty(ty) => ty.display(),
            GenericArg::Const(value) => value.display(),
        }
    }
}

/// One variant of an enum mention, as a constructor path or a pattern
/// resolved it: the enum declaration plus the variant's position in it.
/// Not a type — a variant's value has its enum's type ([`Self::enum_ty`]).
/// The name is carried for display (and for the runtime value's DAP
/// rendering); it is determined by `(decl, index)`, so including it in
/// equality is harmless.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ResolvedVariant {
    /// The declaring `type ... = enum { ... };` item.
    pub decl: ItemLoc,
    /// The enum mention's generic arguments — the same full-list identity
    /// as [`NamedTy::args`], carried so the enum type keeps them and
    /// payload projection can substitute.
    pub args: Vec<GenericArg>,
    /// Position in the declaration's source-order variant list.
    pub index: u32,
    pub name: std::sync::Arc<str>,
}

impl ResolvedVariant {
    /// The variant of `decl` called `name`, with the enum mention's `args`;
    /// `None` if the declaration is broken or has no such variant.
    pub fn named(db: &dyn Db, decl: ItemLoc, args: Vec<GenericArg>, name: &str) -> Option<Self> {
        let index = enum_variants(db, decl.to_id(db))
            .as_ref()?
            .iter()
            .position(|(variant, _)| variant == name)?;
        Some(Self {
            decl,
            args,
            index: index as u32,
            name: Arc::from(name),
        })
    }

    /// The enum this variant belongs to, with the same generic arguments.
    pub fn enum_ty(&self) -> Ty {
        Ty::Named(NamedTy {
            decl: self.decl.clone(),
            args: self.args.clone(),
        })
    }

    /// The type a mention of this variant has as a value: the enum for a
    /// payload-less variant, else its constructor `fn(payload...) -> Enum`.
    /// `Ty::Error` if the declaration has no such variant.
    pub fn value_ty(&self, db: &dyn Db) -> Ty {
        match variant_payloads_for(db, self) {
            Some(payload) if payload.is_empty() => self.enum_ty(),
            Some(payload) => Ty::fn_type(payload, self.enum_ty()),
            None => Ty::Error,
        }
    }
}

/// The implicit-conversion lattice as a PREDICATE — "would a value of
/// `actual` be accepted where `expected` is wanted, other than by being the
/// same type". Two edges, and they are the whole list:
///
/// - `!` converts to everything (divergence produces no value to convert);
/// - a safe `fn` converts to the corresponding `unsafe fn` — no runtime
///   conversion at all, just a permission the position declines to use.
///
/// Only shallowly: no variance through `fn` parameters or results, record
/// fields, or generic arguments. Unification itself stays equational —
/// `unify(fn, unsafe fn)` is false.
///
/// Not the whole judgement at a real check site: two fn types' parameters
/// and results must unify. The check sites (`InferCtx::check` and the join
/// solver) run the OPERATION — `Constraints::relate_fn` — which
/// relates those parts through the table. This predicate exists for the
/// one consumer that has no table and needs no diagnostics: the editor's
/// completion ranker, which must rank a legal candidate as legal, and
/// which is why the list lives in one place instead of being re-derived
/// per consumer.
pub fn widens_to(actual: &Ty, expected: &Ty) -> bool {
    match (actual, expected) {
        (Ty::Never, _) => true,
        // Parameters and result are compared by EQUALITY, not unified:
        // this predicate has no table to unify through, and a candidate
        // whose parameters are merely unifiable is not yet known to belong
        // here. Only the safety marker is allowed to differ.
        (Ty::Fn(a), Ty::Fn(b)) => {
            !a.unsafe_to_call() && b.unsafe_to_call() && a.params == b.params && a.ret == b.ret
        }
        _ => false,
    }
}

/// How a value of `actual` fits where `expected` is wanted, regions left
/// out (whether a region fits is the checker's).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// The same type, or any integer where `expected` is `{number}` (an
    /// arithmetic operand whose integer type nothing pinned).
    Same,
    /// A type the position takes: one that [`widens_to`] it, or a `&mut`
    /// the position degrades to the `&` it expects (M07).
    Taken,
}

/// [`Fit`] of `actual` where `expected` is wanted, if any.
pub fn value_fit(actual: &Ty, expected: &Ty) -> Option<Fit> {
    if actual.eq_up_to_regions(expected)
        || (*expected == Ty::UnresolvedNumber && matches!(actual, Ty::Int(_)))
    {
        return Some(Fit::Same);
    }
    let degrades = match (actual, expected) {
        (
            Ty::Borrow {
                mutable: true,
                referent,
                ..
            },
            Ty::Borrow {
                mutable: false,
                referent: wanted,
                ..
            },
        ) => referent.eq_up_to_regions(wanted),
        _ => false,
    };
    (degrades || widens_to(actual, expected)).then_some(Fit::Taken)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RecordTy {
    /// Sorted by field name — the canonical order for equality, unification
    /// and display. Construct via [`Ty::record`] to keep the invariant.
    pub fields: Vec<(String, Ty)>,
}

impl RecordTy {
    pub fn field_ty(&self, name: &str) -> Option<&Ty> {
        self.fields
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, ty)| ty)
    }
}

impl Ty {
    /// A SAFE `fn(...) -> ...` — callable anywhere. The default
    /// constructor: everything that builds a function type from parts
    /// without a safety question to answer (a literal, a builtin, a
    /// constructor's shape) is safe. A site that KNOWS the answer is
    /// `unsafe` says so with [`Ty::unsafe_fn_type`]; a site that carries
    /// the answer in a variable uses [`Ty::fn_type_with`].
    pub fn fn_type(params: Vec<Ty>, ret: Ty) -> Ty {
        Ty::fn_type_with(false, params, ret)
    }

    /// An `unsafe fn(...) -> ...` — a value of it may only be CALLED inside
    /// an `unsafe { ... }` block.
    pub fn unsafe_fn_type(params: Vec<Ty>, ret: Ty) -> Ty {
        Ty::fn_type_with(true, params, ret)
    }

    /// A function type with a constant safety: a written type reference, or
    /// an `extern` item's inferred signature. Use [`Ty::fn_type_safety`]
    /// when the safety may still be open.
    pub fn fn_type_with(unsafe_to_call: bool, params: Vec<Ty>, ret: Ty) -> Ty {
        Ty::fn_type_safety(Safety::constant(unsafe_to_call), params, ret)
    }

    /// A function type whose safety may still be an inference variable.
    pub fn fn_type_safety(safety: Safety, params: Vec<Ty>, ret: Ty) -> Ty {
        Ty::Fn(Arc::new(FnTy {
            params,
            ret,
            safety,
        }))
    }

    pub fn raw_ptr(pointee: Ty) -> Ty {
        Ty::RawPtr {
            pointee: Arc::new(pointee),
        }
    }

    pub fn borrow(mutable: bool, region: Region, referent: Ty) -> Ty {
        Ty::Borrow {
            mutable,
            region,
            referent: Arc::new(referent),
        }
    }

    /// This type with EVERY region replaced by [`Region::Erased`] — the MIR
    /// boundary, and the reason borrow checking is a decl-level query.
    /// Applied to every type on its way out of hir into `mir`, so nothing
    /// below can accidentally observe a region.
    pub fn erase_regions(&self) -> Ty {
        self.erased(false)
    }

    /// Whether `self` and `other` are the same type once regions are left
    /// out: [`Self::erase_regions`] equality, without building either.
    pub fn eq_up_to_regions(&self, other: &Ty) -> bool {
        match (self, other) {
            (
                Ty::Borrow {
                    mutable, referent, ..
                },
                Ty::Borrow {
                    mutable: other_mutable,
                    referent: other_referent,
                    ..
                },
            ) => mutable == other_mutable && referent.eq_up_to_regions(other_referent),
            (Ty::RawPtr { pointee }, Ty::RawPtr { pointee: other }) => {
                pointee.eq_up_to_regions(other)
            }
            (
                Ty::Array { elem, len },
                Ty::Array {
                    elem: other,
                    len: other_len,
                },
            ) => len == other_len && elem.eq_up_to_regions(other),
            (Ty::Fn(f), Ty::Fn(g)) => {
                f.safety == g.safety
                    && f.params.len() == g.params.len()
                    && f.ret.eq_up_to_regions(&g.ret)
                    && (f.params.iter().zip(&g.params)).all(|(p, q)| p.eq_up_to_regions(q))
            }
            (Ty::Record(a), Ty::Record(b)) => {
                a.fields.len() == b.fields.len()
                    && (a.fields.iter().zip(&b.fields))
                        .all(|((n, t), (m, u))| n == m && t.eq_up_to_regions(u))
            }
            (Ty::Named(a), Ty::Named(b)) => {
                a.decl == b.decl
                    && a.args.len() == b.args.len()
                    && (a.args.iter().zip(&b.args)).all(|pair| match pair {
                        (GenericArg::Ty(t), GenericArg::Ty(u)) => t.eq_up_to_regions(u),
                        (GenericArg::Region(_), GenericArg::Region(_)) => true,
                        (t, u) => t == u,
                    })
            }
            _ => self == other,
        }
    }

    /// [`Self::erase_regions`], and every function's safety `Safe` too, at
    /// any depth: the type's shape alone.
    pub fn erase_regions_and_safety(&self) -> Ty {
        self.erased(true)
    }

    fn erased(&self, safety: bool) -> Ty {
        match self {
            Ty::Borrow {
                mutable,
                referent,
                region: _,
            } => Ty::borrow(*mutable, Region::Erased, referent.erased(safety)),
            Ty::RawPtr { pointee } => Ty::raw_ptr(pointee.erased(safety)),
            Ty::Array { elem, len } => Ty::array(elem.erased(safety), len.clone()),
            Ty::Fn(f) => Ty::fn_type_safety(
                if safety { Safety::Safe } else { f.safety },
                f.params.iter().map(|p| p.erased(safety)).collect(),
                f.ret.erased(safety),
            ),
            Ty::Record(rec) => Ty::record(
                rec.fields
                    .iter()
                    .map(|(name, ty)| (name.clone(), ty.erased(safety)))
                    .collect(),
            ),
            Ty::Named(named) => Ty::Named(NamedTy {
                decl: named.decl.clone(),
                args: named
                    .args
                    .iter()
                    .map(|arg| match arg {
                        GenericArg::Ty(ty) => GenericArg::Ty(ty.erased(safety)),
                        GenericArg::Region(_) => GenericArg::Region(Region::Erased),
                        GenericArg::Const(value) => GenericArg::Const(value.clone()),
                    })
                    .collect(),
            }),
            other => other.clone(),
        }
    }

    /// Whether any function type in this type still has an open (undecided)
    /// safety.
    pub fn has_open_safety(&self) -> bool {
        match self {
            Ty::Fn(f) => {
                matches!(f.safety, Safety::Infer(_))
                    || f.ret.has_open_safety()
                    || f.params.iter().any(Ty::has_open_safety)
            }
            Ty::RawPtr { pointee, .. } => pointee.has_open_safety(),
            Ty::Borrow { referent, .. } => referent.has_open_safety(),
            Ty::Array { elem, .. } => elem.has_open_safety(),
            Ty::Record(rec) => rec.fields.iter().any(|(_, ty)| ty.has_open_safety()),
            Ty::Named(named) => named.args.iter().any(|arg| match arg {
                GenericArg::Ty(ty) => ty.has_open_safety(),
                GenericArg::Region(_) | GenericArg::Const(_) => false,
            }),
            _ => false,
        }
    }

    pub fn array(elem: Ty, len: ConstArgValue) -> Ty {
        Ty::Array {
            elem: Arc::new(elem),
            len,
        }
    }

    /// A record type in canonical form: fields sorted by name. Duplicate
    /// names keep the FIRST occurrence (the stable sort preserves source
    /// order among equals) — validation already errors on the duplicate, so
    /// this is recovery, not semantics.
    pub fn record(mut fields: Vec<(String, Ty)>) -> Ty {
        fields.sort_by(|(a, _), (b, _)| a.cmp(b));
        fields.dedup_by(|second, first| second.0 == first.0);
        Ty::Record(Arc::new(RecordTy { fields }))
    }

    /// Whether any part of the type is an inference variable — after
    /// `resolve_fully`, an *unbound* one. `Named` is
    /// identity-only for the declared SHAPE (not carried here), but its
    /// generic args ARE the identity, so the traversal recurses into them
    /// (`Pair::<_>` is undetermined until the arg resolves).
    pub fn contains_infer(&self) -> bool {
        match self {
            Ty::Infer(_) | Ty::UnresolvedNumber => true,
            Ty::Fn(f) => f.ret.contains_infer() || f.params.iter().any(Ty::contains_infer),
            Ty::RawPtr { pointee, .. } => pointee.contains_infer(),
            // A borrow's REGION is never "undetermined" in this sense: an
            // unsolved region is the outlives module's business, never a
            // reason to demand a type annotation.
            Ty::Borrow { referent, .. } => referent.contains_infer(),
            // The length is never an inference variable (const args are
            // never inferred, TR06) — only the element can be undetermined.
            Ty::Array { elem, .. } => elem.contains_infer(),
            Ty::Record(rec) => rec.fields.iter().any(|(_, ty)| ty.contains_infer()),
            Ty::Named(NamedTy { args, .. }) => args.iter().any(GenericArg::contains_infer),
            _ => false,
        }
    }

    /// Collect the inference variables [`Self::contains_infer`] finds; after
    /// `resolve_fully` each is an unbound root.
    pub(crate) fn open_vars(&self, out: &mut rustc_hash::FxHashSet<TyVar>) {
        self.collect_vars(true, false, out);
    }

    /// The [`Self::open_vars`] and every function's open safety.
    pub(crate) fn table_vars(&self, out: &mut rustc_hash::FxHashSet<TyVar>) {
        self.collect_vars(true, true, out);
    }

    /// The [`Self::open_vars`] in what a value of this type produces: every
    /// one except those in a function's parameters, at any depth.
    pub(crate) fn produced_vars(&self, out: &mut rustc_hash::FxHashSet<TyVar>) {
        self.collect_vars(false, false, out);
    }

    /// The one walk behind [`Self::open_vars`], [`Self::table_vars`] and
    /// [`Self::produced_vars`]; `params` says whether a function's
    /// parameters are visited, `safety` whether its open safety is.
    fn collect_vars(&self, params: bool, safety: bool, out: &mut rustc_hash::FxHashSet<TyVar>) {
        match self {
            Ty::Infer(var) => {
                out.insert(*var);
            }
            Ty::Fn(f) => {
                if let (true, Safety::Infer(var)) = (safety, f.safety) {
                    out.insert(var);
                }
                if params {
                    f.params
                        .iter()
                        .for_each(|p| p.collect_vars(params, safety, out));
                }
                f.ret.collect_vars(params, safety, out);
            }
            Ty::RawPtr { pointee: inner, .. }
            | Ty::Borrow {
                referent: inner, ..
            }
            | Ty::Array { elem: inner, .. } => inner.collect_vars(params, safety, out),
            Ty::Record(rec) => rec
                .fields
                .iter()
                .for_each(|(_, ty)| ty.collect_vars(params, safety, out)),
            Ty::Named(NamedTy { args, .. }) => {
                for arg in args {
                    if let GenericArg::Ty(ty) = arg {
                        ty.collect_vars(params, safety, out);
                    }
                }
            }
            _ => {}
        }
    }

    /// Whether an fn type appears anywhere in the type. Same traversal
    /// shape (and the same declared-shape blind spot on `Named`, whose args
    /// are visited) as [`Ty::contains_infer`]. Used by the
    /// mention-side belt that keeps fn values out of the const-arg domain
    /// (TR06) — the declaration-side twin checks the syntactic `TypeRef`
    /// (see `TypeRef::mentions_fn`).
    pub fn mentions_fn(&self) -> bool {
        match self {
            Ty::Fn(_) => true,
            Ty::RawPtr { pointee, .. } => pointee.mentions_fn(),
            Ty::Borrow { referent, .. } => referent.mentions_fn(),
            Ty::Array { elem, .. } => elem.mentions_fn(),
            Ty::Record(rec) => rec.fields.iter().any(|(_, ty)| ty.mentions_fn()),
            Ty::Named(NamedTy { args, .. }) => args.iter().any(|arg| match arg {
                GenericArg::Ty(ty) => ty.mentions_fn(),
                GenericArg::Region(_) | GenericArg::Const(_) => false,
            }),
            _ => false,
        }
    }

    /// Whether an array type appears anywhere in the type — the mention-side
    /// belt keeping array VALUES out of the const-arg domain (the ruled
    /// domain is builtins + records + variants); the declaration-side twin
    /// is [`crate::item_tree::TypeRef::mentions_array`]. Same traversal
    /// shape (and the same nominal-opaque blind spot) as
    /// [`Ty::mentions_fn`].
    pub fn mentions_array(&self) -> bool {
        match self {
            Ty::Array { .. } => true,
            Ty::RawPtr { pointee, .. } => pointee.mentions_array(),
            Ty::Borrow { referent, .. } => referent.mentions_array(),
            Ty::Fn(f) => f.params.iter().any(Ty::mentions_array) || f.ret.mentions_array(),
            Ty::Record(rec) => rec.fields.iter().any(|(_, ty)| ty.mentions_array()),
            Ty::Named(NamedTy { args, .. }) => args.iter().any(|arg| match arg {
                GenericArg::Ty(ty) => ty.mentions_array(),
                GenericArg::Region(_) | GenericArg::Const(_) => false,
            }),
            _ => false,
        }
    }

    /// Whether a value of this type may hold a pointer: a borrow, a raw
    /// pointer, or a part whose type is not known here. Shares
    /// [`Ty::contains_borrow`]'s blind spot: a `Named` type's declaration
    /// is not read, only its args.
    pub fn may_hold_pointer(&self) -> bool {
        self.any_pointer(&|_| true)
    }

    /// Whether a callee given a value of this type may write a pointer
    /// through it: the value holds a `&mut` to something that may hold a
    /// pointer, or a part whose type is not known here.
    pub fn may_write_pointer(&self) -> bool {
        self.any_pointer(&|borrow| {
            matches!(borrow, Ty::Borrow { mutable: true, referent, .. } if referent.may_hold_pointer())
        })
    }

    /// Whether `hit` holds for a borrow in this type, or a part could be
    /// a pointer this walk cannot see into (raw pointers, parameters,
    /// unresolved types).
    fn any_pointer(&self, hit: &dyn Fn(&Ty) -> bool) -> bool {
        match self {
            Ty::Borrow { referent, .. } => hit(self) || referent.any_pointer(hit),
            Ty::Unit | Ty::Never | Ty::Int(_) | Ty::Str | Ty::Bool | Ty::Char | Ty::Fn(_) => false,
            Ty::Array { elem, .. } => elem.any_pointer(hit),
            Ty::Record(record) => record.fields.iter().any(|(_, ty)| ty.any_pointer(hit)),
            Ty::Named(NamedTy { args, .. }) => args.iter().any(|arg| match arg {
                GenericArg::Ty(ty) => ty.any_pointer(hit),
                GenericArg::Region(_) | GenericArg::Const(_) => false,
            }),
            _ => true,
        }
    }

    /// Whether a borrow appears anywhere in this type.
    ///
    /// Asked by exactly one caller, and for a structural reason: any fast
    /// path that agrees two types WITHOUT relating their regions has to
    /// stand aside for a borrow, because `unify` is region-blind by design
    /// and "they agree" is therefore always true of two borrows that
    /// differ only in how long they live.
    pub fn contains_borrow(&self) -> bool {
        match self {
            Ty::Borrow { .. } => true,
            Ty::RawPtr { pointee, .. } => pointee.contains_borrow(),
            Ty::Array { elem, .. } => elem.contains_borrow(),
            Ty::Fn(f) => f.params.iter().any(Ty::contains_borrow) || f.ret.contains_borrow(),
            Ty::Record(rec) => rec.fields.iter().any(|(_, ty)| ty.contains_borrow()),
            // BLIND SPOT, and it is the one that matters the day region
            // parameters on type declarations are un-reserved: this reads
            // a nominal type's generic ARGS, never the fields of its
            // declaration. Today no `type` can name a region, so a
            // declaration cannot hide one — the args are the whole story.
            // The moment `struct::<@a, T>` becomes legal, a `Named` whose
            // declaration stores a borrow will answer `false` here and
            // slip through every guard this predicate protects.
            Ty::Named(NamedTy { args, .. }) => {
                args.iter().any(|arg| match arg {
                    GenericArg::Ty(ty) => ty.contains_borrow(),
                    // A region argument is not a borrow, and a const one
                    // cannot contain one. Exhaustive on purpose (see
                    // `Constraints::freshen_regions_args`): this predicate
                    // guards every region-blind fast path, so the next
                    // argument kind must be decided here, not inherited.
                    GenericArg::Region(_) | GenericArg::Const(_) => false,
                })
            }
            _ => false,
        }
    }

    pub fn contains_error(&self) -> bool {
        match self {
            Ty::Error => true,
            Ty::Fn(f) => f.ret.contains_error() || f.params.iter().any(Ty::contains_error),
            Ty::RawPtr { pointee, .. } => pointee.contains_error(),
            // A broken region is this type's business — a borrow whose
            // region names nothing cannot check.
            Ty::Borrow {
                referent, region, ..
            } => referent.contains_error() || matches!(region, Region::Error),
            // A broken length is this type's business, exactly like a
            // broken generic const ARG on a `Named` mention.
            Ty::Array { elem, len } => elem.contains_error() || matches!(len, ConstArgValue::Error),
            Ty::Record(rec) => rec.fields.iter().any(|(_, ty)| ty.contains_error()),
            // The declared shape stays identity-only: a broken *declaration*
            // carries its own diagnostics at the declaration site; uses of
            // the name must not cascade. But the mention's own ARGS are
            // this type's business — a broken argument (`Pair::<Unknown>`)
            // makes the whole mention broken. A rigid `Param` is
            // identity-only too — and it is *not* an inference variable
            // either (`contains_infer` must stay false for it: a
            // `Param`-typed expectation is a real, concrete expectation,
            // never "no expectation").
            Ty::Named(NamedTy { args, .. }) => args.iter().any(GenericArg::contains_error),
            Ty::Param(_) => false,
            _ => false,
        }
    }

    pub fn display(&self) -> String {
        spell(self, Spelling::Display)
    }

    /// [`Self::display`] with each declared type under its module path
    /// (`a::Cmp`), for telling apart two types that display alike.
    pub fn display_qualified(&self, db: &dyn Db) -> String {
        spell(self, Spelling::Qualified(db))
    }
}

/// An expected and a found type as a message shows them: plainly, or, when
/// the two are unequal but display alike (a file's own `Cmp` against
/// another module's), with module paths ([`Ty::display_qualified`]).
pub fn display_pair(db: &dyn Db, expected: &Ty, found: &Ty) -> (String, String) {
    let (expected_text, found_text) = (expected.display(), found.display());
    if expected_text == found_text && expected != found {
        (expected.display_qualified(db), found.display_qualified(db))
    } else {
        (expected_text, found_text)
    }
}

/// `item`'s name under its module path (`a::Cmp`), or bare when its file
/// has no module path.
pub(crate) fn qualified_name(db: &dyn Db, item: &ItemLoc) -> String {
    let name = item.display_name();
    match crate::library::module_path(db, item.file) {
        Some(module) if !module.is_empty() => format!("{module}::{name}"),
        _ => name.to_owned(),
    }
}

impl GenericArg {
    fn contains_infer(&self) -> bool {
        match self {
            GenericArg::Ty(ty) => ty.contains_infer(),
            GenericArg::Region(_) | GenericArg::Const(_) => false,
        }
    }

    fn contains_error(&self) -> bool {
        match self {
            GenericArg::Ty(ty) => ty.contains_error(),
            GenericArg::Region(region) => matches!(region, Region::Error),
            GenericArg::Const(value) => matches!(value, ConstArgValue::Error),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TyVar(u32);

impl UnifyKey for TyVar {
    type Value = TyVarValue;
    fn index(&self) -> u32 {
        self.0
    }
    fn from_index(i: u32) -> TyVar {
        TyVar(i)
    }
    fn tag() -> &'static str {
        "TyVar"
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TyVarValue {
    /// Bound to a type, with the cause that decided it, if one was given:
    /// read back only to explain a mismatch.
    Known(Ty, Option<Cause>),
    Unknown,
    /// A NUMBER-CLASS variable: still unknown, but restricted to unify
    /// only with integer scalar types ([`Ty::Int`]) and other number
    /// variables — the type an integer literal gets until a defining use
    /// (annotation, parameter type, index position, typed operand, ...)
    /// pins it. The restriction is enforced in `Constraints::unify`; the
    /// flavor survives unions through [`UnifyValue::unify_values`] below.
    UnknownNumber,
    /// A SAFETY variable ([`Safety::Infer`]) decided to `Safe` or `Unsafe`.
    /// Safety variables appear only in [`FnTy::safety`], so this never
    /// meets a type.
    Safety(Safety),
}

impl UnifyValue for TyVarValue {
    type Error = NoError;
    fn unify_values(a: &Self, b: &Self) -> Result<Self, NoError> {
        // Callers resolve variables before unioning, so two `Known`s never
        // meet and at most one cause survives.
        debug_assert!(
            !matches!((a, b), (TyVarValue::Known(..), TyVarValue::Known(..))),
            "two bound type variables are never unioned"
        );
        Ok(match (a, b) {
            (TyVarValue::Known(t, cause), _) | (_, TyVarValue::Known(t, cause)) => {
                TyVarValue::Known(t.clone(), *cause)
            }
            // `Constraints::unify_safety` only unions two decided safety
            // variables after checking they agree.
            (TyVarValue::Safety(s), _) | (_, TyVarValue::Safety(s)) => TyVarValue::Safety(*s),
            // Number-ness is infectious across var↔var merges: a plain
            // variable unified with a number variable is a number variable.
            (TyVarValue::UnknownNumber, _) | (_, TyVarValue::UnknownNumber) => {
                TyVarValue::UnknownNumber
            }
            (TyVarValue::Unknown, TyVarValue::Unknown) => TyVarValue::Unknown,
        })
    }
}

/// The nameable builtin types. Also the authority for "is this type name
/// known?" — diagnostics use `is_none` to report unknown type names.
pub fn builtin_type_by_name(name: &str) -> Option<Ty> {
    if let Some(kind) = IntKind::by_name(name) {
        return Some(Ty::Int(kind));
    }
    match name {
        "str" | "string" => Some(Ty::Str),
        "bool" => Some(Ty::Bool),
        "char" => Some(Ty::Char),
        _ => None,
    }
}

/// The generic binder of a declaration, for lowering to consult arity and
/// kinds. Empty for non-generic (and vanished) items.
fn decl_generics(db: &dyn Db, loc: &ItemLoc) -> Vec<crate::item_tree::GenericParamData> {
    crate::item_data(db, loc.to_id(db))
        .as_ref()
        .map(|data| data.generics.clone())
        .unwrap_or_default()
}

/// Resolve a name in *type* position: a `type` item wins, then the builtin
/// types, and a value item is no type at all (the diagnostics pass in
/// [`crate::file_diagnostics`] mirrors this order exactly — the two must
/// agree so every silent `Ty::Error` here has a diagnostic there).
///
/// A *generic* `type` item mentioned bare (no turbofish) is `Ty::Error`:
/// annotation lowering is syntactic, so the argument list must always be
/// spelled in type position (`Pair::<usize>`, or `Pair::<_>` where
/// inference may fill it) — the mirror pass reports the arity.
///
/// Goes through [`type_scope`] — not [`crate::scopes::file_scope`] — so
/// annotation lowering (and with it `infer`/`signature`) only depends on
/// the type names the file sees (its own and imported) and backdates across
/// value-item edits.
fn lower_type_path(db: &dyn Db, file: SourceFile, name: &str) -> Ty {
    match type_scope(db, file).resolve(name) {
        Some(Resolution::TypeItem(loc)) => {
            if decl_generics(db, &loc).is_empty() {
                Ty::Named(NamedTy::plain(loc))
            } else {
                Ty::Error
            }
        }
        // `type_position_error` reports it at the spelling.
        Some(Resolution::Ambiguous(_)) => Ty::Error,
        // A value item (invisible here) or nothing: only a builtin type
        // name can save it.
        _ => builtin_type_by_name(name).unwrap_or(Ty::Error),
    }
}

/// Whether `ty` can be spelled in front of a postfix `.&raw` or `.&`. An fn
/// type can't: the postfix would extend its return type instead, and types
/// have no parentheses to say otherwise.
pub(crate) fn spells_before_postfix(ty: &Ty) -> bool {
    !matches!(ty, Ty::Fn(_))
}

/// `ty` spelled as an annotation that lowers back to it in `file`, for
/// [`crate::insert_inferred_signature`]. A part with no such spelling is a
/// `_` hole, so the text never claims more than inference found. Fn types
/// always spell their return type, since a missing one is itself a hole.
pub fn annotation_text(db: &dyn Db, file: SourceFile, ty: &Ty) -> String {
    spell(ty, Spelling::Source(db, file))
}

/// Who a [`Ty`] is spelled for: a reader ([`Ty::display`]), a reader who
/// must tell same-named types apart ([`Ty::display_qualified`]), or the
/// source of a file ([`annotation_text`]).
#[derive(Clone, Copy)]
enum Spelling<'a> {
    Display,
    Qualified(&'a dyn Db),
    Source(&'a dyn Db, SourceFile),
}

/// The fn bound of `item`'s binder param `index` as it is declared:
/// `F: Fn(T) -> U`.
pub(crate) fn fn_bound_text(db: &dyn Db, item: ItemId<'_>, index: u32) -> Option<String> {
    let Ty::Fn(bound) = param_fn_bound(db, item, index)? else {
        return None;
    };
    let name = &crate::item_data(db, item)
        .as_ref()?
        .generics
        .get(index as usize)?
        .name;
    let bound = spell_fn(
        &bound,
        syntax::FN_BOUND_NAME,
        Some(&bound.ret),
        Spelling::Display,
    );
    Some(format!("{name}: {bound}"))
}

/// A fn type or fn bound, led by `keyword`; `ret` is `None` to leave the
/// return type out.
fn spell_fn(f: &FnTy, keyword: &str, ret: Option<&Ty>, how: Spelling<'_>) -> String {
    let params = f
        .params
        .iter()
        .map(|param| spell(param, how))
        .collect::<Vec<_>>()
        .join(", ");
    // The marker LEADS, exactly where it is written: a mismatch between
    // the two fn types has to read as the one-token difference it is.
    let marker = if f.unsafe_to_call() { "unsafe " } else { "" };
    let ret = ret
        .map(|ret| format!(" -> {}", spell(ret, how)))
        .unwrap_or_default();
    format!("{marker}{keyword}({params}){ret}")
}

/// The one printer of types. The source spelling writes a `_` for what
/// source can't say (`{number}`, `{error}`, a region, a name `file`
/// resolves elsewhere, a postfix after an fn type) and spells out `-> ()`.
fn spell(ty: &Ty, how: Spelling<'_>) -> String {
    const HOLE: &str = "_";
    let source = match how {
        Spelling::Source(db, file) => Some((db, file)),
        Spelling::Display | Spelling::Qualified(_) => None,
    };
    let display_only = |text: &str| match source {
        Some(_) => HOLE.to_owned(),
        None => text.to_owned(),
    };
    let by_name = |name: &str| match source {
        Some((db, file)) if lower_type_path(db, file, name) != *ty => HOLE.to_owned(),
        _ => name.to_owned(),
    };
    match ty {
        Ty::Infer(_) => HOLE.to_owned(),
        Ty::UnresolvedNumber => display_only("{number}"),
        Ty::Error => display_only("{error}"),
        Ty::Param(param) => display_only(&param.name),
        Ty::Unit => "()".to_owned(),
        Ty::Never => "!".to_owned(),
        Ty::Int(kind) => by_name(kind.name()),
        Ty::Str => by_name("str"),
        Ty::Bool => by_name("bool"),
        Ty::Char => by_name("char"),
        Ty::Fn(f) => {
            let ret = (source.is_some() || f.ret != Ty::Unit).then_some(&f.ret);
            spell_fn(f, "fn", ret, how)
        }
        Ty::RawPtr { pointee } => {
            if source.is_some() && !spells_before_postfix(pointee) {
                return HOLE.to_owned();
            }
            format!("{}.&raw", spell(pointee, how))
        }
        // A non-generic signature can't name a region.
        Ty::Borrow { .. } if source.is_some() => HOLE.to_owned(),
        Ty::Borrow {
            mutable,
            region,
            referent,
        } => {
            let m = if *mutable { "mut" } else { "" };
            let referent = spell(referent, how);
            match region {
                // Below the checker there IS no region, so no
                // turbofish is printed: a MIR snapshot showing one
                // would be advertising information that layer does not
                // have.
                //
                // An unsolved VARIABLE prints bare for a different
                // reason: `@_` is exactly what a signature may not
                // say, so a message rendering one shows the user a
                // type they are forbidden to write — and the mismatch
                // is never about the region anyway.
                Region::Erased | Region::Var(_) => format!("{referent}.&{m}"),
                region => format!("{referent}.&{m}::<{}>", region.display()),
            }
        }
        Ty::Array { elem, len } => match (len, source) {
            (ConstArgValue::Int(_), _) | (_, None) => {
                format!("[{}; {}]", spell(elem, how), len.display())
            }
            (_, Some(_)) => HOLE.to_owned(),
        },
        Ty::Record(rec) => {
            if rec.fields.is_empty() {
                return "struct {}".to_owned();
            }
            let fields = rec
                .fields
                .iter()
                .map(|(name, ty)| format!("{name}: {}", spell(ty, how)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("struct {{ {fields} }}")
        }
        Ty::Named(named) => {
            if let Some((db, file)) = source
                && (named.decl.member.is_some()
                    || type_scope(db, file).resolve(&named.decl.name)
                        != Some(Resolution::TypeItem(named.decl.clone())))
            {
                return HOLE.to_owned();
            }
            let Some(args) = named
                .args
                .iter()
                .map(|arg| spell_arg(arg, how))
                .collect::<Option<Vec<_>>>()
            else {
                return HOLE.to_owned();
            };
            let name = match how {
                Spelling::Qualified(db) => qualified_name(db, &named.decl),
                _ => named.decl.display_name().to_owned(),
            };
            if args.is_empty() {
                name
            } else {
                format!("{name}::<{}>", args.join(", "))
            }
        }
    }
}

/// A generic argument as [`spell`] writes it; `None` when source can't say
/// it. Only a type argument has a `_` hole: a const or region argument
/// without a spelling leaves the whole mention unwritten.
fn spell_arg(arg: &GenericArg, how: Spelling<'_>) -> Option<String> {
    match (arg, how) {
        (GenericArg::Ty(ty), _) => Some(spell(ty, how)),
        (GenericArg::Const(ConstArgValue::Int(_) | ConstArgValue::Bool(_)), _)
        | (_, Spelling::Display | Spelling::Qualified(_)) => Some(arg.display()),
        _ => None,
    }
}

/// Lower a turbofish mention in type position (`Pair::<usize, 8>`) —
/// purely syntactic, the annotation firewall: type args lower recursively
/// (`_` mints an inference variable where a table can fill it), const args
/// are restricted to literal-shaped values and in-scope const-param names.
/// A `const { ... }` block never lowers here (const eval must not run on
/// this path) — it becomes [`ConstArgValue::Error`], and the mirror pass
/// carries the clean diagnostic.
///
/// Recovery shape (load-bearing for the mirror contract): a whole-mention
/// problem (unknown name, non-generic target, arity mismatch) is
/// `Ty::Error`; a per-argument problem (kind mismatch, unrepresentable
/// const value) breaks only that ARGUMENT (`Ty::Error` / `Error` in its
/// slot) so the mention still names the right type family and downstream
/// checking doesn't cascade.
fn lower_apply(
    db: &dyn Db,
    file: SourceFile,
    name: &str,
    written: &[GenericArgRef],
    table: &mut InPlaceUnificationTable<TyVar>,
    scope: &ParamScope,
) -> Ty {
    // A binder param takes no generic arguments (`T::<usize>`).
    if scope.types.contains_key(name) || scope.consts.contains_key(name) {
        return Ty::Error;
    }
    let Some(Resolution::TypeItem(loc)) = type_scope(db, file).resolve(name) else {
        return Ty::Error;
    };
    let generics = decl_generics(db, &loc);
    if generics.is_empty() || written.len() != generics.len() {
        return Ty::Error;
    }
    let args = generics
        .iter()
        .zip(written)
        .map(|(param, arg)| match (&param.kind, arg) {
            // Region params on a TYPE declaration are reserved; the mirror
            // pass carries the story. The slot is still filled so the
            // remaining arguments keep their binder positions.
            (GenericParamKind::Region, _) => GenericArg::Region(Region::Erased),
            (_, GenericArgRef::Region(_)) => GenericArg::Ty(Ty::Error),
            (GenericParamKind::Type, GenericArgRef::Type(type_ref)) => {
                GenericArg::Ty(lower_type_ref_in(db, file, type_ref, table, scope))
            }
            (GenericParamKind::Type, GenericArgRef::Const(_)) => GenericArg::Ty(Ty::Error),
            (GenericParamKind::Const(_), GenericArgRef::Const(value)) => {
                GenericArg::Const(lower_const_arg_ref(value, scope))
            }
            // A bare `N`: a const position whose written argument
            // parsed as a type naming an in-scope const param.
            (GenericParamKind::Const(_), GenericArgRef::Type(TypeRef::Path(path)))
                if scope.consts.contains_key(path.as_str()) =>
            {
                GenericArg::Const(scope.const_param_value(path))
            }
            (GenericParamKind::Const(_), GenericArgRef::Type(_)) => {
                GenericArg::Const(ConstArgValue::Error)
            }
        })
        .collect();
    Ty::Named(NamedTy { decl: loc, args })
}

fn lower_const_arg_ref(value: &ConstArgRef, scope: &ParamScope) -> ConstArgValue {
    match value {
        ConstArgRef::Int(v) => ConstArgValue::Int(*v),
        ConstArgRef::Str(s) => ConstArgValue::Str(std::sync::Arc::from(s.as_str())),
        ConstArgRef::Bool(b) => ConstArgValue::Bool(*b),
        ConstArgRef::Char(c) => ConstArgValue::Char(*c),
        ConstArgRef::Name(name) => scope.const_param_value(name),
        // Blocks are outside the annotation domain (the firewall); the
        // mirror pass carries the diagnostic.
        ConstArgRef::Block | ConstArgRef::Error => ConstArgValue::Error,
    }
}

/// The rigid-param scope a generic binder puts type annotations under:
/// type-param names resolve to rigid [`Ty::Param`]s (TR06), and const-param
/// names are nameable in *const-argument* positions (`Buf::<N>`), where
/// they resolve to rigid [`ConstArgValue::Param`]s. Empty everywhere
/// outside a generic body.
#[derive(Debug, Clone, Default)]
pub(crate) struct ParamScope {
    /// Region-param name (sigil included, `@a`) → its rigid
    /// [`Region::Param`]. Regions are neither values nor types, so they
    /// live in neither the expression namespace (`Resolution`) nor
    /// [`Self::types`]: only REGION-argument positions consult this map,
    /// and the mirror pass reports a region name used anywhere else.
    pub(crate) regions: FxHashMap<String, Region>,
    /// Type-param name → its rigid [`Ty::Param`].
    pub(crate) types: FxHashMap<String, Ty>,
    /// Const-param name → its rigid identity. Const params are *value*
    /// names, not types — in plain type position they resolve to nothing
    /// (the mirror pass reports it); only const-argument positions consult
    /// this map.
    pub(crate) consts: FxHashMap<String, ConstArgValue>,
}

impl ParamScope {
    /// The rigid value of the const param `name`, or `Error` when no such
    /// param is in scope (diagnosed by the mirror pass).
    fn const_param_value(&self, name: &str) -> ConstArgValue {
        self.consts
            .get(name)
            .cloned()
            .unwrap_or(ConstArgValue::Error)
    }

    /// The rigid region `name` denotes, or [`Region::Error`] when the
    /// enclosing binder declares no such region (the mirror pass reports
    /// it).
    fn region_value(&self, name: &str) -> Region {
        self.regions.get(name).cloned().unwrap_or(Region::Error)
    }
}

/// Lower a written region argument under a binder's [`ParamScope`].
///
/// `fresh` mints the existential region a `@_` stands for. Signature
/// lowering has no inference context and passes `None`, which turns a
/// wildcard into [`Region::Error`] — that is the no-elision rule biting
/// exactly where it should: a signature may not decline to name a region.
pub(crate) fn lower_region_ref(
    value: &RegionRef,
    scope: &ParamScope,
    fresh: &mut Option<&mut dyn FnMut() -> Region>,
) -> Region {
    match value {
        RegionRef::Named(name) => scope.region_value(name),
        RegionRef::Wildcard => match fresh {
            Some(mint) => mint(),
            None => Region::Error,
        },
        RegionRef::Join(parts) => Region::Join(
            parts
                .iter()
                .map(|part| lower_region_ref(part, scope, fresh))
                .collect(),
        ),
        RegionRef::Error => Region::Error,
    }
}

/// Lower a syntactic type annotation under a generic binder's
/// [`ParamScope`] (empty outside generic bodies — the binder shadows
/// file-level type items and builtins, so params are consulted first).
pub(crate) fn lower_type_ref_in(
    db: &dyn Db,
    file: SourceFile,
    value: &TypeRef,
    table: &mut InPlaceUnificationTable<TyVar>,
    scope: &ParamScope,
) -> Ty {
    match value {
        TypeRef::Unit => Ty::Unit,
        TypeRef::Never => Ty::Never,
        TypeRef::Fn {
            params,
            ret,
            unsafe_to_call,
        } => {
            let params = params
                .iter()
                .map(|param_ty| lower_type_ref_in(db, file, param_ty, table, scope))
                .collect();

            let ret = ret
                .as_ref()
                .map(|ret_ty| lower_type_ref_in(db, file, ret_ty, table, scope))
                .unwrap_or_else(|| Ty::Infer(table.new_key(TyVarValue::Unknown)));

            Ty::fn_type_with(*unsafe_to_call, params, ret)
        }
        TypeRef::RawPtr { inner } => Ty::raw_ptr(lower_type_ref_in(db, file, inner, table, scope)),
        // `T.&::<@a>` — a safe borrow. The region is resolved against the
        // enclosing binder; a missing turbofish is `Region::Error` (no
        // elision at launch — the mirror pass names the omission), and a
        // wildcard needs an inference context, which this path does not
        // have (see `lower_type_ref_in_body`).
        TypeRef::Borrow {
            mutable,
            region,
            inner,
        } => Ty::borrow(
            *mutable,
            match region {
                Some(region) => lower_region_ref(region, scope, &mut None),
                None => Region::Error,
            },
            lower_type_ref_in(db, file, inner, table, scope),
        ),
        TypeRef::Array { elem, len } => Ty::array(
            lower_type_ref_in(db, file, elem, table, scope),
            lower_const_arg_ref(len, scope),
        ),
        TypeRef::Path(path) => match scope.types.get(path) {
            Some(param) => param.clone(),
            None => lower_type_path(db, file, path),
        },
        TypeRef::Apply { name, args } => lower_apply(db, file, name, args, table, scope),
        // `Enum::Variant` names a value, never a type: a variant has its
        // enum's type. Silently `{error}` here — the diagnostics pass
        // (`variant_position_error`) says so, and so does `T::X` on a type
        // param, which has no variants at all.
        TypeRef::Variant { .. } => Ty::Error,
        TypeRef::Hole => Ty::Infer(table.new_key(TyVarValue::Unknown)),
        TypeRef::Record(fields) => Ty::record(
            fields
                .iter()
                .map(|(name, ty)| (name.clone(), lower_type_ref_in(db, file, ty, table, scope)))
                .collect(),
        ),
        TypeRef::Error => Ty::Error,
    }
}

/// The declared type of `item`'s const param `index` (`usize` for
/// `const N: usize`), lowered eval-free — `{error}` when out of range or
/// not a const param. MIR consults this to type the receiver-supplied
/// const-argument values of a member call on a const-generic type.
pub fn const_param_declared_ty(db: &dyn Db, item: ItemId<'_>, index: u32) -> Ty {
    let declared = crate::item_data(db, item)
        .as_ref()
        .and_then(|data| data.generics.get(index as usize))
        .and_then(|param| match &param.kind {
            GenericParamKind::Const(type_ref) => Some(type_ref.clone()),
            GenericParamKind::Region | GenericParamKind::Type => None,
        });
    match declared {
        Some(type_ref) => lower_decl_ty(db, item.file(db), &type_ref),
        None => Ty::Error,
    }
}

/// Lower a DECLARED type outside any inference context — scope-less
/// (dependent `const N: T` is rejected, TR06; a mention of an enclosing
/// binder's param therefore lowers to `{error}`, which is silent
/// everywhere this is consulted) and hole-free (any minted variable erases
/// to `{error}`; a declaration has nothing to fill one with). Used by the
/// annotation mirror in [`crate::file_diagnostics`], for const-param
/// agreement and for the `forget` bound at annotation-position mentions.
pub(crate) fn lower_decl_ty(db: &dyn Db, file: SourceFile, type_ref: &TypeRef) -> Ty {
    let mut table = InPlaceUnificationTable::new();
    let ty = lower_type_ref_in(db, file, type_ref, &mut table, &ParamScope::default());
    if ty.contains_infer() { Ty::Error } else { ty }
}

/// The FN BOUND of `item`'s type parameter `index` (`F: Fn(usize) -> ()`,
/// #223), lowered under the item's own binder: the type a value of `F` is
/// called as. `None` without one. A bound with a hole lowers to `{error}`;
/// the bound carries the diagnostic.
#[salsa::tracked]
pub(crate) fn param_fn_bound<'db>(db: &'db dyn Db, item: ItemId<'db>, index: u32) -> Option<Ty> {
    let data = crate::item_data(db, item).as_ref()?;
    let bound = data.generics.get(index as usize)?.fn_bound.as_ref()?;
    let scope = generic_param_scope(db, item, &data.generics);
    let mut table = InPlaceUnificationTable::new();
    let ty = lower_type_ref_in(db, item.file(db), bound, &mut table, &scope);
    Some(if ty.contains_infer() { Ty::Error } else { ty })
}

/// The self-type of a MEMBER item: the OWNING type declaration at its full
/// binders — each of the owner's params spelled as the member's own rigid
/// [`Ty::Param`]/[`ConstArgValue::Param`] (member schemes are keyed by the
/// member's [`ItemLoc`], exactly like any generic item's). `None` for
/// non-member ids.
pub fn member_self_ty(db: &dyn Db, item: ItemId<'_>) -> Option<Ty> {
    let owner = crate::member_owner(db, item)?;
    // A TRAIT-side impl member's `Self` is the implementing type its
    // element head names (a builtin scalar or a non-generic `type` item),
    // not the owning trait.
    if let Some((member_name, member_dis)) = item.member(db)
        && crate::item_data(db, owner)
            .as_ref()
            .is_some_and(|data| matches!(data.kind, crate::item_tree::ItemKind::Trait))
    {
        let members = crate::item_tree::type_members(db, owner);
        let data = members
            .iter()
            .find(|m| m.name == member_name && m.disambiguator == member_dis)?;
        let crate::item_tree::MemberHome::TraitImpl { head } = &data.home else {
            return Some(Ty::Error);
        };
        return Some(
            match crate::traits::resolve_self_head(db, item.file(db), head) {
                Some(key) => key.to_ty(),
                // Unresolvable implementer: the impl head carries the
                // diagnostic; the member's Self is broken.
                None => Ty::Error,
            },
        );
    }
    let owner_loc = crate::item_loc(db, owner);
    let member_loc = crate::item_loc(db, item);
    let generics = crate::item_data(db, owner)
        .as_ref()
        .map(|data| data.generics.clone())
        .unwrap_or_default();
    let args = generics
        .iter()
        .enumerate()
        .map(|(index, param)| match param.kind {
            GenericParamKind::Type => GenericArg::Ty(Ty::Param(ParamTy {
                item: member_loc.clone(),
                index: index as u32,
                name: std::sync::Arc::from(param.name.as_str()),
            })),
            GenericParamKind::Region => GenericArg::Region(Region::Param {
                item: member_loc.clone(),
                index: index as u32,
                name: std::sync::Arc::from(param.name.as_str()),
            }),
            GenericParamKind::Const(_) => GenericArg::Const(ConstArgValue::Param {
                item: member_loc.clone(),
                index: index as u32,
                name: std::sync::Arc::from(param.name.as_str()),
            }),
        })
        .collect();
    Some(Ty::Named(NamedTy {
        decl: owner_loc,
        args,
    }))
}

/// Where a dot-callable member's `Self` sits in its FIRST parameter —
/// dot-callability is structural (TR01: there is no `self` token), and this
/// is the whole of the structure it reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelfPosition {
    /// `fn(s: Self, ...)` — the receiver IS the value.
    Value,
    /// `fn::<@b>(s: Self.&::<@b>, ...)` / `Self.&mut::<@b>` — the receiver
    /// is a BORROW of the value.
    Borrow { mutable: bool },
}

/// The shape a dot-call's RECEIVER arrives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiverShape {
    /// The receiver is the value itself.
    Owned,
    /// The receiver is a borrow of the value.
    Borrow { mutable: bool },
}

impl ReceiverShape {
    /// The shape of an already-resolved receiver type.
    pub fn of(ty: &Ty) -> Self {
        match ty {
            Ty::Borrow { mutable, .. } => ReceiverShape::Borrow { mutable: *mutable },
            _ => ReceiverShape::Owned,
        }
    }

    /// Whether the receiver arrived as a borrow.
    pub fn is_borrow(self) -> bool {
        matches!(self, ReceiverShape::Borrow { .. })
    }
}

/// The receiver a dot reaches through written `.*`s.
pub struct DerefReceiver {
    /// The borrow layers above [`Self::receiver`], one `.*` each.
    pub layers: usize,
    /// `ty`'s innermost borrow layer, or `ty` itself when it is no borrow.
    pub receiver: Ty,
    /// Whether every borrow layer, [`Self::receiver`]'s included, is `&mut`;
    /// true when `ty` is no borrow.
    pub layers_exclusive: bool,
}

/// `ty`'s [`DerefReceiver`].
// TODO(#181): raw pointers are not walked.
pub fn deref_receiver(ty: &Ty) -> DerefReceiver {
    let mut layers = 0;
    let mut receiver = ty;
    let mut layers_exclusive = true;
    while let Ty::Borrow {
        mutable, referent, ..
    } = receiver
        && let Ty::Borrow { .. } = &**referent
    {
        layers += 1;
        layers_exclusive &= *mutable;
        receiver = referent;
    }
    if let Ty::Borrow { mutable, .. } = receiver {
        layers_exclusive &= *mutable;
    }
    DerefReceiver {
        layers,
        receiver: receiver.clone(),
        layers_exclusive,
    }
}

/// Where `Self` sits in an already-lowered signature, given the type
/// standing for `Self` — the structural test over a `Ty` rather than over a
/// declaration, so a trait REQUIREMENT's freshly-lowered signature and a
/// member's stored one are judged by one function.
///
/// A raw pointer to `Self` is deliberately NOT a self position: `.&raw` is
/// not a decayed borrow, no raw borrow is ever inserted, and there is no
/// reborrow relation to check it against.
pub fn self_position_of(sig: &Ty, self_ty: &Ty) -> Option<SelfPosition> {
    let Ty::Fn(f) = sig else {
        return None;
    };
    match f.params.first()? {
        first if first == self_ty => Some(SelfPosition::Value),
        Ty::Borrow {
            mutable, referent, ..
        } if &**referent == self_ty => Some(SelfPosition::Borrow { mutable: *mutable }),
        _ => None,
    }
}

/// Where `item` — a member id — takes its receiver, or `None` when it has
/// no dot-callable shape at all.
pub fn member_self_position(db: &dyn Db, item: ItemId<'_>) -> Option<SelfPosition> {
    let self_ty = member_self_ty(db, item)?;
    self_position_of(&signature(db, item), &self_ty)
}

/// Whether a dot-call from a receiver of this shape can take `member`: the
/// carrier test resolution counts candidates by.
pub(crate) fn member_takes(db: &dyn Db, member: ItemId<'_>, receiver: ReceiverShape) -> bool {
    member_self_position(db, member).is_some_and(|position| receiver_takes(receiver, position))
}

/// Whether a receiver of this shape can take a dot-call of a member with
/// this `Self` position. The table is deliberately ASYMMETRIC, and the
/// asymmetry is G14's bounded exception, both clauses:
///
/// - A BORROW receiver meeting a borrow `Self` is licensed by clause 1 —
///   the inserted borrow is of `x.*`, where `x` is already a borrow — and
///   it is the ordinary reborrow every other argument position gets, not a
///   new kind of event. Exclusive may degrade to shared; shared may never
///   sharpen to exclusive.
/// - An OWNED receiver meeting a borrow `Self` is refused by clause 2: the
///   borrow the compiler would have to insert is a borrow of the LOCAL
///   itself, which the exception forbids outright. The user writes
///   `m.&mut.f(...)` — which is a postfix chain whose receiver is then a
///   borrow, so it comes back through the licensed case.
/// - A BORROW receiver meeting a value `Self` would be auto-deref, sealed
///   absolutely. The user writes `m.*.f(...)`.
///
/// Nothing here can insert a borrow, and nothing downstream can either: the
/// only inserter is `Constraints::try_reborrow`, which requires a borrow on
/// BOTH sides before it emits anything.
pub fn receiver_takes(receiver: ReceiverShape, position: SelfPosition) -> bool {
    match (receiver, position) {
        (ReceiverShape::Owned, SelfPosition::Value) => true,
        (
            ReceiverShape::Borrow {
                mutable: receiver_mut,
            },
            SelfPosition::Borrow { mutable },
        ) => receiver_mut || !mutable,
        (ReceiverShape::Owned, SelfPosition::Borrow { .. })
        | (ReceiverShape::Borrow { .. }, SelfPosition::Value) => false,
    }
}

/// How the dot after a receiver of some shape reaches a member: as written,
/// or only once the user spells a borrow first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DotReach {
    /// [`receiver_takes`] admits the call: `c.get()`.
    Direct,
    /// An OWNED receiver meeting a borrow `Self`: never auto-ref'd (G14),
    /// but `c.&.get()` / `c.&mut.get()` is the licensed borrow-receiver case.
    WrittenBorrow { mutable: bool },
}

/// Whether, and how, a receiver of this shape reaches a member with this
/// `Self` position — [`receiver_takes`] plus the one refusal a written
/// borrow turns into an acceptance. A borrow receiver meeting a value
/// `Self` is unreachable: that would take a written deref.
pub fn dot_reach(receiver: ReceiverShape, position: SelfPosition) -> Option<DotReach> {
    match (receiver, position) {
        _ if receiver_takes(receiver, position) => Some(DotReach::Direct),
        (ReceiverShape::Owned, SelfPosition::Borrow { mutable }) => {
            Some(DotReach::WrittenBorrow { mutable })
        }
        _ => None,
    }
}

/// Whether a member with this SIGNATURE takes a dot-call as written from a
/// receiver of this shape, given the type standing for its `Self`. Used
/// where no [`ItemId`] exists for [`member_self_position`], i.e. a trait
/// requirement's freshly-lowered signature.
pub fn dot_callable(sig: &Ty, self_ty: &Ty, receiver: ReceiverShape) -> bool {
    dot_reach_of(sig, self_ty, receiver) == Some(DotReach::Direct)
}

/// What the dot offers for a member with this `Self` position.
pub struct DotOffer {
    pub reach: DotReach,
    /// The position takes `Self.&mut` and the receiver can't provide one:
    /// the call is refused (P16).
    pub refused: bool,
}

/// The dot's [`DotOffer`] for a member with this `Self` position, on a
/// receiver of type `receiver` that can (`exclusive`) or can't provide a
/// `&mut`. Reach depends on owned vs borrow alone, so a member refused for
/// want of `&mut` is offered refused, not hidden.
pub fn dot_offer(receiver: &Ty, exclusive: bool, position: SelfPosition) -> Option<DotOffer> {
    // Any borrow reaches both borrow positions; whether it can give the
    // `&mut` one is `exclusive`'s question.
    let reach_shape = match receiver {
        Ty::Borrow { .. } => ReceiverShape::Borrow { mutable: true },
        _ => ReceiverShape::Owned,
    };
    Some(DotOffer {
        reach: dot_reach(reach_shape, position)?,
        refused: position == (SelfPosition::Borrow { mutable: true }) && !exclusive,
    })
}

/// [`dot_reach`] judged from a SIGNATURE and the type standing for its
/// `Self`, where no [`ItemId`] exists: a trait requirement's signature.
pub fn dot_reach_of(sig: &Ty, self_ty: &Ty, receiver: ReceiverShape) -> Option<DotReach> {
    self_position_of(sig, self_ty).and_then(|position| dot_reach(receiver, position))
}

/// The [`ParamScope`] of `item`'s generic binder. For a MEMBER item the
/// scope additionally binds `Self` to the owning type at its full binders
/// — the one extra name member signatures and bodies resolve.
pub(crate) fn generic_param_scope(
    db: &dyn Db,
    item: ItemId<'_>,
    generics: &[crate::item_tree::GenericParamData],
) -> ParamScope {
    let loc = crate::item_loc(db, item);
    let mut scope = ParamScope::default();
    if let Some(self_ty) = member_self_ty(db, item) {
        scope.types.insert("Self".to_owned(), self_ty);
    }
    for (index, param) in generics.iter().enumerate() {
        if param.name.is_empty() {
            continue;
        }
        match param.kind {
            GenericParamKind::Type => {
                scope.types.insert(
                    param.name.clone(),
                    Ty::Param(ParamTy {
                        item: loc.clone(),
                        index: index as u32,
                        name: std::sync::Arc::from(param.name.as_str()),
                    }),
                );
            }
            GenericParamKind::Region => {
                scope.regions.insert(
                    param.name.clone(),
                    Region::Param {
                        item: loc.clone(),
                        index: index as u32,
                        name: std::sync::Arc::from(param.name.as_str()),
                    },
                );
            }
            GenericParamKind::Const(_) => {
                scope.consts.insert(
                    param.name.clone(),
                    ConstArgValue::Param {
                        item: loc.clone(),
                        index: index as u32,
                        name: std::sync::Arc::from(param.name.as_str()),
                    },
                );
            }
        }
    }
    scope
}

/// The underlying record type a `type` item declares — for a GENERIC
/// declaration, the generic body: the binder's params appear as rigid
/// [`Ty::Param`]s / [`ConstArgValue::Param`]s. `None` when the declaration
/// is broken (RHS not a `struct` literal — diagnosed at the declaration).
/// Field access on a [`Ty::Named`] and construction calls project through
/// [`type_underlying_for`], which substitutes a mention's args into this
/// stored body; MIR uses its sorted field order for projections (the order
/// is arg-independent — names sort the same under any substitution).
///
/// A declaration's `TypeRef`s are mostly `Path`/`Record`/`Error` (see
/// [`crate::item_tree::type_decl`]), but a generic mention's args
/// (`next: Wrap::<_>`) can contain holes that would mint inference
/// variables; a declaration has no inference context to fill them, so any
/// variable-typed leftover is erased to `Ty::Error` here, with the matching
/// diagnostic in [`crate::file_diagnostics`]. Recursive declarations
/// (`type List = struct::<T> { next: List::<T> }`) terminate because
/// lowering a path stops at [`Ty::Named`] — nothing expands, and
/// substitution ([`substitute_args`]) stops at `Named` args the same way.
#[salsa::tracked]
pub fn type_underlying<'db>(db: &'db dyn Db, item: ItemId<'db>) -> Option<Ty> {
    let crate::item_tree::TypeDeclData::Struct { fields, .. } = type_decl(db, item).as_ref()?
    else {
        return None;
    };
    let file = item.file(db);
    let generics = crate::item_data(db, item)
        .as_ref()
        .map(|data| data.generics.clone())
        .unwrap_or_default();
    let scope = generic_param_scope(db, item, &generics);
    let mut table = InPlaceUnificationTable::new();
    Some(Ty::record(
        fields
            .iter()
            .map(|(name, ty)| {
                (
                    name.clone(),
                    erase_infer(&lower_type_ref_in(db, file, ty, &mut table, &scope)),
                )
            })
            .collect(),
    ))
}

/// Whether a `match` on a value of this (shallow-resolved) type dispatches
/// on it — an enum declaration, one of its variants, or a scalar (`char`,
/// the integer types), whose literal patterns dispatch by equality rather
/// than by a tag. Everything else can only be matched by a catch-all.
///
/// The one predicate every pass asks: inference uses it to decide whether
/// a BORROWED scrutinee lifts the projection lens (M13 — `match` projects
/// through a borrow exactly when a `match` on the referent would dispatch
/// on it), mir asks the same question of the same referent when it lowers
/// the match, and ide's scrutinee-side completions ask it behind the same
/// peeled borrow so they offer arms for exactly the scrutinees the checker
/// accepts. The rule moves by design: granting a new pattern kind widens
/// this, and every borrowed scrutinee of that type follows.
pub fn dispatches_on(db: &dyn Db, ty: &Ty) -> bool {
    match ty {
        Ty::Named(named) => enum_variants(db, named.decl.to_id(db)).is_some(),
        Ty::Char | Ty::Int(_) => true,
        _ => false,
    }
}

/// The variants an enum `type` item declares — `(name, payload types)` in
/// source order (a variant's index is its identity) — or `None` when the
/// item declares a struct shape or is broken. The enum-side counterpart of
/// [`type_underlying`], and the same incrementality firewall; for a generic
/// enum the payloads are the generic body (rigid params), substituted per
/// mention by [`variant_payloads_for`].
///
/// Payload `TypeRef`s come from real type syntax, so they *can* contain
/// holes (`_`) or `fn` types without a return — positions that would mint
/// inference variables. A declaration has no inference context to fill
/// them, so any variable-typed leftover is erased to `Ty::Error` here;
/// [`crate::file_diagnostics`] rejects those payloads with a diagnostic.
#[salsa::tracked(returns(ref))]
pub fn enum_variants<'db>(db: &'db dyn Db, item: ItemId<'db>) -> Option<Vec<(String, Vec<Ty>)>> {
    let crate::item_tree::TypeDeclData::Enum { variants } = type_decl(db, item).as_ref()? else {
        return None;
    };
    let file = item.file(db);
    let generics = crate::item_data(db, item)
        .as_ref()
        .map(|data| data.generics.clone())
        .unwrap_or_default();
    let scope = generic_param_scope(db, item, &generics);
    let mut table = InPlaceUnificationTable::new();
    Some(
        variants
            .iter()
            .map(|(name, payload)| {
                (
                    name.clone(),
                    payload
                        .iter()
                        .map(|ty| erase_infer(&lower_type_ref_in(db, file, ty, &mut table, &scope)))
                        .collect(),
                )
            })
            .collect(),
    )
}

/// `Circle(usize)` / `Point`: a variant as its declaration writes it.
pub fn render_variant(name: &str, payload: &[Ty]) -> String {
    if payload.is_empty() {
        return name.to_owned();
    }
    let payload: Vec<String> = payload.iter().map(Ty::display).collect();
    format!("{name}({})", payload.join(", "))
}

/// One variant's stored payload with an enum mention's `args` substituted.
pub(crate) fn substitute_payload(payload: &[Ty], decl: &ItemLoc, args: &[GenericArg]) -> Vec<Ty> {
    payload
        .iter()
        .map(|ty| substitute_args(ty, decl, args))
        .collect()
}

/// `ty` with its region variables erased as [`erase_infer`] erases them
/// and its type variables mapped by `var`: how a type leaves one table for
/// another.
pub(crate) fn export_ty(ty: &Ty, var: &mut impl FnMut(TyVar) -> Ty) -> Ty {
    map_table_vars(ty, var, false)
}

/// Erase dangling inference variables to `Ty::Error` — for lowering done
/// outside any inference context (declarations), and for group signatures
/// leaving the group's table.
pub(crate) fn erase_infer(ty: &Ty) -> Ty {
    map_table_vars(ty, &mut |_| Ty::Error, true)
}

/// The walk behind [`export_ty`] and [`erase_infer`]; `numbers` also
/// erases `Ty::UnresolvedNumber`, as `erase_infer` does.
fn map_table_vars(ty: &Ty, var: &mut impl FnMut(TyVar) -> Ty, numbers: bool) -> Ty {
    match ty {
        Ty::Infer(v) => var(*v),
        Ty::UnresolvedNumber if numbers => Ty::Error,
        Ty::Fn(f) => {
            let params = f
                .params
                .iter()
                .map(|p| map_table_vars(p, var, numbers))
                .collect();
            let ret = map_table_vars(&f.ret, var, numbers);
            // A safety variable moves like a type variable; one the map
            // erases is safe, the value an undecided one ends at.
            let safety = match f.safety {
                Safety::Infer(v) => match var(v) {
                    Ty::Infer(moved) => Safety::Infer(moved),
                    _ => Safety::Safe,
                },
                known => known,
            };
            Ty::fn_type_safety(safety, params, ret)
        }
        Ty::RawPtr { pointee } => Ty::raw_ptr(map_table_vars(pointee, var, numbers)),
        Ty::Borrow {
            mutable,
            region,
            referent,
        } => Ty::borrow(
            *mutable,
            erase_region_vars(region),
            map_table_vars(referent, var, numbers),
        ),
        Ty::Array { elem, len } => Ty::array(map_table_vars(elem, var, numbers), len.clone()),
        Ty::Record(rec) => Ty::record(
            rec.fields
                .iter()
                .map(|(name, ty)| (name.clone(), map_table_vars(ty, var, numbers)))
                .collect(),
        ),
        Ty::Named(named) => Ty::Named(NamedTy {
            decl: named.decl.clone(),
            args: named
                .args
                .iter()
                .map(|arg| match arg {
                    GenericArg::Ty(ty) => GenericArg::Ty(map_table_vars(ty, var, numbers)),
                    GenericArg::Region(region) => GenericArg::Region(erase_region_vars(region)),
                    GenericArg::Const(value) => GenericArg::Const(value.clone()),
                })
                .collect(),
        }),
        other => other.clone(),
    }
}

/// `ty` with each type variable replaced by `var`'s answer, within one
/// table: regions and fn safety are kept as they are.
pub(crate) fn map_infer_vars(ty: &Ty, var: &mut impl FnMut(TyVar) -> Ty) -> Ty {
    match ty {
        Ty::Infer(v) => var(*v),
        Ty::Fn(f) => {
            let params = f.params.iter().map(|p| map_infer_vars(p, var)).collect();
            let ret = map_infer_vars(&f.ret, var);
            Ty::fn_type_safety(f.safety, params, ret)
        }
        Ty::RawPtr { pointee } => Ty::raw_ptr(map_infer_vars(pointee, var)),
        Ty::Borrow {
            mutable,
            region,
            referent,
        } => Ty::borrow(*mutable, region.clone(), map_infer_vars(referent, var)),
        Ty::Array { elem, len } => Ty::array(map_infer_vars(elem, var), len.clone()),
        Ty::Record(rec) => Ty::record(
            rec.fields
                .iter()
                .map(|(name, ty)| (name.clone(), map_infer_vars(ty, var)))
                .collect(),
        ),
        Ty::Named(named) => Ty::Named(NamedTy {
            decl: named.decl.clone(),
            args: named
                .args
                .iter()
                .map(|arg| match arg {
                    GenericArg::Ty(ty) => GenericArg::Ty(map_infer_vars(ty, var)),
                    other => other.clone(),
                })
                .collect(),
        }),
        other => other.clone(),
    }
}

/// A region variable is as local to its table as a type variable: a region
/// containing one becomes [`Region::Error`].
fn erase_region_vars(region: &Region) -> Region {
    fn has_var(region: &Region) -> bool {
        match region {
            Region::Var(_) => true,
            Region::Join(parts) => parts.iter().any(has_var),
            _ => false,
        }
    }
    if has_var(region) {
        Region::Error
    } else {
        region.clone()
    }
}

/// Substitute `decl`'s rigid binder params by `args` throughout `ty` — the
/// on-demand projection that turns a stored generic body ([`type_underlying`],
/// [`enum_variants`]) into a mention's concrete shape. A pure walk keyed by
/// `(item, index)`, exactly like fn-scheme instantiation; `Named`
/// args are substituted but their declared shapes never expand, so
/// self-referential generic types terminate. Out-of-range or kind-crossed
/// substitutions (broken mentions, diagnosed upstream) land on
/// `Ty::Error`/`ConstArgValue::Error`.
pub fn substitute_args(ty: &Ty, decl: &ItemLoc, args: &[GenericArg]) -> Ty {
    if args.is_empty() {
        return ty.clone();
    }
    match ty {
        Ty::Param(param) if param.item == *decl => match args.get(param.index as usize) {
            Some(GenericArg::Ty(ty)) => ty.clone(),
            _ => Ty::Error,
        },
        Ty::Fn(f) => f.rebuilt(
            f.params
                .iter()
                .map(|param| substitute_args(param, decl, args))
                .collect(),
            substitute_args(&f.ret, decl, args),
        ),
        Ty::RawPtr { pointee } => Ty::raw_ptr(substitute_args(pointee, decl, args)),
        Ty::Borrow {
            mutable,
            region,
            referent,
        } => Ty::borrow(
            *mutable,
            substitute_region(region, decl, args),
            substitute_args(referent, decl, args),
        ),
        Ty::Array { elem, len } => {
            let len = match len {
                ConstArgValue::Param { item, index, .. } if item == decl => {
                    match args.get(*index as usize) {
                        Some(GenericArg::Const(value)) => value.clone(),
                        _ => ConstArgValue::Error,
                    }
                }
                other => other.clone(),
            };
            Ty::array(substitute_args(elem, decl, args), len)
        }
        Ty::Record(rec) => Ty::record(
            rec.fields
                .iter()
                .map(|(name, ty)| (name.clone(), substitute_args(ty, decl, args)))
                .collect(),
        ),
        Ty::Named(named) => Ty::Named(NamedTy {
            decl: named.decl.clone(),
            args: named
                .args
                .iter()
                .map(|arg| substitute_generic_arg(arg, decl, args))
                .collect(),
        }),
        other => other.clone(),
    }
}

fn substitute_generic_arg(arg: &GenericArg, decl: &ItemLoc, args: &[GenericArg]) -> GenericArg {
    match arg {
        GenericArg::Ty(ty) => GenericArg::Ty(substitute_args(ty, decl, args)),
        // A region ARGUMENT substitutes exactly as a borrow's region does
        // (`substitute_region` a few arms up) — the same walk, one
        // constructor along. Unreachable until a type declaration may take
        // a region; correct the day it can.
        GenericArg::Region(region) => GenericArg::Region(substitute_region(region, decl, args)),
        GenericArg::Const(ConstArgValue::Param { item, index, .. }) if item == decl => {
            match args.get(*index as usize) {
                Some(GenericArg::Const(value)) => GenericArg::Const(value.clone()),
                _ => GenericArg::Const(ConstArgValue::Error),
            }
        }
        GenericArg::Const(value) => GenericArg::Const(value.clone()),
    }
}

/// The underlying record of a *mention* — [`type_underlying`] with the
/// mention's args substituted for the declaration's rigid params. Memoized
/// per declaration (the salsa query stores the generic body once);
/// substitution is an on-demand walk, cheap and unmemoized.
pub fn type_underlying_for(db: &dyn Db, named: &NamedTy) -> Option<Ty> {
    let ty = type_underlying(db, named.decl.to_id(db))?;
    Some(substitute_args(&ty, &named.decl, &named.args))
}

/// The record `ty` projects fields through: its own (`Ty::Record`) or its
/// declaration's (`Ty::Named`).
pub fn record_of(db: &dyn Db, ty: &Ty) -> Option<std::sync::Arc<RecordTy>> {
    match ty {
        Ty::Record(record) => Some(record.clone()),
        Ty::Named(named) => match type_underlying_for(db, named) {
            Some(Ty::Record(record)) => Some(record),
            _ => None,
        },
        _ => None,
    }
}

/// Whether field `index` (canonical order) of the struct `named` is
/// declared `shared mut` (#186).
pub fn is_shared_mut_field(db: &dyn Db, named: &NamedTy, index: u32) -> bool {
    match crate::item_tree::type_decl(db, named.decl.to_id(db)) {
        Some(crate::item_tree::TypeDeclData::Struct { shared_mut, .. }) => {
            shared_mut.get(index as usize).copied().unwrap_or(false)
        }
        _ => false,
    }
}

/// Whether a value of `ty` holds a `shared mut` field in its own storage
/// (in a field, array element or enum payload, at any depth). A pointer or
/// borrow stops the search.
pub fn holds_shared_mut(db: &dyn Db, ty: &Ty) -> bool {
    /// `open`: the declarations being walked. One met again is not walked
    /// twice; only its type arguments are searched, which may over-answer
    /// (an argument behind a pointer) but never misses a field.
    fn walk(db: &dyn Db, ty: &Ty, open: &mut Vec<ItemLoc>) -> bool {
        match ty {
            Ty::Record(record) => record.fields.iter().any(|(_, field)| walk(db, field, open)),
            Ty::Array { elem, .. } => walk(db, elem, open),
            Ty::Named(named) => {
                if open.contains(&named.decl) {
                    return named.args.iter().any(|arg| match arg {
                        GenericArg::Ty(arg) => walk(db, arg, open),
                        _ => false,
                    });
                }
                open.push(named.decl.clone());
                let decl = named.decl.to_id(db);
                let found = match crate::item_tree::type_decl(db, decl) {
                    Some(crate::item_tree::TypeDeclData::Struct { shared_mut, .. }) => {
                        shared_mut.contains(&true)
                            || type_underlying_for(db, named)
                                .is_some_and(|underlying| walk(db, &underlying, open))
                    }
                    _ => enum_variants(db, decl).as_ref().is_some_and(|variants| {
                        (0..variants.len()).any(|index| {
                            variant_payload_tys(db, &named.decl, &named.args, index as u32)
                                .iter()
                                .any(|payload| walk(db, payload, open))
                        })
                    }),
                };
                open.pop();
                found
            }
            _ => false,
        }
    }
    walk(db, ty, &mut Vec::new())
}

/// The payload types of one variant *mention* — [`enum_variants`]'s stored
/// generic payloads with the variant's enum args substituted. Same
/// memoization split as [`type_underlying_for`].
pub fn variant_payloads_for(db: &dyn Db, variant: &ResolvedVariant) -> Option<Vec<Ty>> {
    let variants = enum_variants(db, variant.decl.to_id(db)).as_ref()?;
    let (_, payload) = variants.get(variant.index as usize)?;
    Some(substitute_payload(payload, &variant.decl, &variant.args))
}

/// The payload types of variant `index` of the enum `decl` at `args`; empty
/// for a broken declaration or index.
pub fn variant_payload_tys(
    db: &dyn Db,
    decl: &ItemLoc,
    args: &[GenericArg],
    index: u32,
) -> Vec<Ty> {
    enum_variants(db, decl.to_id(db))
        .as_ref()
        .and_then(|variants| variants.get(index as usize))
        .map(|(_, payload)| substitute_payload(payload, decl, args))
        .unwrap_or_default()
}

/// The type other items see for `item`. A fully-typed contract is the
/// whole answer (a hard firewall edge: edits to the body never change this
/// signature) — written as an annotation, or synthesized from a
/// self-sufficient fn-literal body (see [`crate::item_tree`]). Such a body
/// fills the holes of the unannotated items it calls (T11), so an edit to
/// it can change *their* signatures. Anything less — no contract, or one
/// with holes — comes from the item's inference group: its own body,
/// inferred together with everything grouped with it (mutual recursion and
/// callers alike — see [`crate::groups`]), where holes join in as
/// unconstrained variables the bodies fill in. The firewall is then salsa
/// early-cutoff: dependents re-run only when the *inferred* signature value
/// changes.
///
/// **Generic items — the scheme.** For a generic item this returns the
/// SCHEME: the `Ty::Fn` lowered from the literal's mandatory annotations
/// (TR06), with the binder's type params appearing as rigid [`Ty::Param`]s.
/// The scheme representation is deliberately just this `Ty` plus
/// `item_data(item).generics` (arity and kinds): every `Ty::Param` carries
/// its declaring item and binder index, so instantiation is a pure
/// walk-and-replace keyed by `(item, index)` with no separate binder
/// structure — see `infer`'s `instantiate_scheme`. `Ty::Error` when the
/// fully-annotated rule is violated (the definition site carries the
/// diagnostic). Generic items never join binding groups, so this never
/// consults [`crate::groups`] for them.
#[salsa::tracked]
pub fn signature<'db>(db: &'db dyn Db, item: ItemId<'db>) -> Ty {
    // A MEMBER's signature is always annotation-derived (dot-call
    // resolution must read heads without inference) and always lowers
    // under its param scope — even with an empty binder, `Self` is in
    // scope. `Ty::Error` when the fully-annotated member rule is violated
    // (the definition site carries the diagnostic).
    if item.member(db).is_some() {
        let Some(data) = crate::item_data(db, item).as_ref() else {
            return Ty::Error;
        };
        let Some(type_ref) = data.type_ref.as_ref() else {
            return Ty::Error;
        };
        let scope = generic_param_scope(db, item, &data.generics);
        let mut table = InPlaceUnificationTable::new();
        return lower_type_ref_in(db, item.file(db), type_ref, &mut table, &scope);
    }
    if let Some(data) = crate::item_data(db, item).as_ref()
        && !data.generics.is_empty()
    {
        let Some(type_ref) = data.type_ref.as_ref() else {
            // The fully-annotated rule is violated; the definition site
            // carries the diagnostic (see `file_diagnostics`).
            return Ty::Error;
        };
        let type_params = generic_param_scope(db, item, &data.generics);
        // The scheme's `TypeRef` is fully typed by construction (see
        // `item_tree::type_ref_from_fn_literal`), so no inference variables
        // are minted and a throwaway table is sound — the same reasoning as
        // [`type_underlying`].
        let mut table = InPlaceUnificationTable::new();
        return lower_type_ref_in(db, item.file(db), type_ref, &mut table, &type_params);
    }
    if let Some(type_ref) = crate::item_data(db, item)
        .as_ref()
        .and_then(|it| it.type_ref.as_ref())
        && type_ref.is_fully_typed()
    {
        // Fully typed: no hole ever creates a variable, so the
        // lowering table stays empty and is thrown away.
        let mut table = InPlaceUnificationTable::new();
        return lower_type_ref_in(
            db,
            item.file(db),
            type_ref,
            &mut table,
            &ParamScope::default(),
        );
    }
    let Some((group, position)) = crate::groups::body_group(db, item) else {
        return Ty::Error;
    };
    crate::groups::infer_group(
        db,
        crate::groups::GroupId::new(db, crate::library::library_of(db, item.file(db)), group),
    )
    .signatures
    .get(position as usize)
    .cloned()
    .unwrap_or(Ty::Error)
}

/// Whether uses of `item` should say "add a type annotation": inference
/// couldn't determine its type from the definition (group inference erases
/// undetermined leftovers to `{error}`). A hole-bearing annotation counts
/// as undetermined when the body couldn't fill the holes — a partial
/// contract that stays partial publishes no silent `{error}`.
///
/// Language decision: exported symbols will *always* require a written
/// contract, even with interprocedural inference — once a visibility notion
/// exists, exported items go back to requiring annotations; today every
/// item counts as private.
pub fn signature_needs_annotation<'db>(db: &'db dyn Db, item: ItemId<'db>) -> bool {
    needs_annotation(db, item).is_some()
}

/// [`signature_needs_annotation`], with what the uses that left `item`'s
/// type `{error}` disagree on, when they do: `Some` when it needs one.
pub fn needs_annotation<'db>(
    db: &'db dyn Db,
    item: ItemId<'db>,
) -> Option<Option<crate::groups::Disagreement>> {
    // Members follow the generic-item rule: the definition site carries
    // the unconditional fully-annotated diagnostic; repeating it at uses
    // would be noise.
    if item.member(db).is_some() {
        return None;
    }
    // An `extern` ITEM is nothing BUT its annotation, so "add a type
    // annotation to its definition" is advice that cannot be taken. What is
    // wrong with the contract — a `_` left in it, a type that is not a
    // function — is refused where it is written.
    if crate::is_extern(db, item) {
        return None;
    }
    if let Some(data) = crate::item_data(db, item).as_ref() {
        // A generic item is never "needs annotation": its scheme either is
        // complete (fully-annotated rule) or the *definition* carries the
        // rule's unconditional diagnostic — repeating it at every mention
        // would be noise.
        if !data.generics.is_empty() {
            return None;
        }
        if let Some(type_ref) = data.type_ref.as_ref()
            && type_ref.is_fully_typed()
        {
            return None;
        }
    }
    // No value at all: the parse errors cover it.
    crate::body::body(db, item).root?;
    let (group, position) = crate::groups::body_group(db, item)?;
    let group = crate::groups::infer_group(
        db,
        crate::groups::GroupId::new(db, crate::library::library_of(db, item.file(db)), group),
    );
    let position = position as usize;
    group
        .needs_annotation
        .get(position)
        .copied()?
        .then(|| group.disagreements.get(&position).cloned())
}

/// Substitute a declaration's rigid region params by a mention's args — the
/// region half of [`substitute_args`]. Only reachable once region params on
/// type declarations are un-reserved; written now so the walk is total.
fn substitute_region(region: &Region, decl: &ItemLoc, args: &[GenericArg]) -> Region {
    match region {
        Region::Param { item, index, .. } if item == decl => match args.get(*index as usize) {
            Some(GenericArg::Region(region)) => region.clone(),
            _ => Region::Error,
        },
        Region::Join(parts) => Region::Join(
            parts
                .iter()
                .map(|part| substitute_region(part, decl, args))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Calls `f` with each pair of regions at the same spot in `a` and `b` (a
/// borrow's own region included), stopping at the first `Break`. These are
/// the positions that unifying two types relates invariantly (M09).
/// `resolve` looks through type variables.
pub fn zip_regions(
    a: &Ty,
    b: &Ty,
    resolve: &mut impl FnMut(&Ty) -> Ty,
    f: &mut impl FnMut(&Region, &Region) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let (a, b) = (resolve(a), resolve(b));
    match (&a, &b) {
        (
            Ty::Borrow {
                region: ra,
                referent: ta,
                ..
            },
            Ty::Borrow {
                region: rb,
                referent: tb,
                ..
            },
        ) => {
            f(ra, rb)?;
            zip_regions(ta, tb, resolve, f)
        }
        (Ty::RawPtr { pointee: pa }, Ty::RawPtr { pointee: pb }) => zip_regions(pa, pb, resolve, f),
        (Ty::Array { elem: ea, .. }, Ty::Array { elem: eb, .. }) => zip_regions(ea, eb, resolve, f),
        (Ty::Fn(fa), Ty::Fn(fb)) => {
            for (pa, pb) in fa.params.iter().zip(&fb.params) {
                zip_regions(pa, pb, resolve, f)?;
            }
            zip_regions(&fa.ret, &fb.ret, resolve, f)
        }
        (Ty::Record(ra), Ty::Record(rb)) => {
            for ((_, ta), (_, tb)) in ra.fields.iter().zip(&rb.fields) {
                zip_regions(ta, tb, resolve, f)?;
            }
            ControlFlow::Continue(())
        }
        // A nominal type's generic ARGS are its identity, and a borrow may
        // sit in one (`Option::<V.&mut::<@b>>`). The declared shape stays
        // out of it: no `type` can name a region today (region params on
        // type declarations are reserved), so the args are the whole story.
        // `Ty::contains_borrow` carries the note about the day that changes.
        (Ty::Named(NamedTy { args: aa, .. }), Ty::Named(NamedTy { args: ab, .. })) => {
            for pair in aa.iter().zip(ab) {
                match pair {
                    (GenericArg::Ty(ta), GenericArg::Ty(tb)) => zip_regions(ta, tb, resolve, f)?,
                    // Unreachable until a type declaration may take a
                    // region; exhaustive so the day it can is a compile
                    // error here, not a silent skip.
                    (GenericArg::Region(ra), GenericArg::Region(rb)) => f(ra, rb)?,
                    // A const argument carries no region.
                    (GenericArg::Const(_), GenericArg::Const(_)) => {}
                    // Mismatched kinds: `unify` carries that error.
                    (GenericArg::Ty(_) | GenericArg::Region(_) | GenericArg::Const(_), _) => {}
                }
            }
            ControlFlow::Continue(())
        }
        _ => ControlFlow::Continue(()),
    }
}
