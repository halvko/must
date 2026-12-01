//! Which `x.into::<T>()` calls may lose the value. Inference records each
//! conversion's source and target ([`crate::infer::Conversion`]); whether
//! the target holds every value of the source is
//! [`Scalar::converts_losslessly_to`], judged here once the types are
//! known. A refused `into` becomes an editor diagnostic, and MIR lowering
//! plants a trap with the same message.
//!
//! A stopgap while `into` is a builtin: once it is library code, a refusal
//! is that code's own failure, reported like any other.

use base_db::Db;

use crate::ItemId;
use crate::body::ExprId;
use crate::ty::Scalar;

/// Range-free (keyed by HIR ids), like the other per-item checkers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversionCheckDiagnostic {
    /// `x.into::<T>()` where `T` cannot hold every value of `x`'s type:
    /// `try_into` converts it.
    MayNotFit {
        /// The callee, `x.into`.
        callee: ExprId,
        from: Scalar,
        to: Scalar,
    },
}

impl ConversionCheckDiagnostic {
    pub fn expr(&self) -> ExprId {
        match self {
            ConversionCheckDiagnostic::MayNotFit { callee, .. } => *callee,
        }
    }

    pub fn message(&self) -> String {
        match self {
            ConversionCheckDiagnostic::MayNotFit { from, to, .. } => format!(
                "not every `{}` fits in `{}`; use `try_into` and handle `Err`",
                from.display(),
                to.display()
            ),
        }
    }
}

#[salsa::tracked(returns(ref))]
pub fn conversion_check<'db>(db: &'db dyn Db, item: ItemId<'db>) -> Vec<ConversionCheckDiagnostic> {
    let infer = crate::infer::infer(db, item);
    (infer.conversion_of_expr.values())
        .filter(|conversion| {
            !conversion.fallible && !conversion.from.converts_losslessly_to(conversion.to)
        })
        .map(|conversion| ConversionCheckDiagnostic::MayNotFit {
            callee: conversion.callee,
            from: conversion.from,
            to: conversion.to,
        })
        .collect()
}
