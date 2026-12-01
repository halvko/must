//! The place chains a dot can write after its receiver (P18): derefs
//! through the receiver's borrow layers, a field, then derefs through the
//! field's own layers or a borrow. Each comes with its type, how it fits the
//! expected type and whether the checker refuses it, so completion ranks
//! and renders what it is handed.

use std::ops::ControlFlow;

use base_db::Db;

use crate::ItemId;
use crate::body::ExprId;
use crate::infer::{DerefRoot, PlaceDerefs, infer, place_derefs_after_inference};
use crate::ty::{Fit, Region, Ty, value_fit};

/// One step of a [`DotChain`], written `.*`, `.name`, `.&` or `.&mut`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainStep {
    Deref,
    Field(String),
    Borrow { mutable: bool },
}

/// A chain written after a dot's receiver, with the type it has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DotChain {
    pub steps: Vec<ChainStep>,
    /// Its type; a borrow's region is the one the position asks for.
    pub ty: Ty,
    /// How it fits the expected type; `None` for a field read that doesn't,
    /// a place to continue from.
    pub fit: Option<Fit>,
    /// The checker refuses the chain where it fits (P16).
    pub refused: bool,
}

impl DotChain {
    /// The field the chain projects, if any.
    pub fn field(&self) -> Option<&str> {
        self.steps.iter().find_map(|step| match step {
            ChainStep::Field(name) => Some(name.as_str()),
            _ => None,
        })
    }
}

/// The chains a dot after `place` in `item` offers: each field read through
/// the receiver's layers (`*.x`), and the derefs and borrows that reach
/// `expected` (`*.*`, `x.&`, `*.x.&mut`). Only a chain that reaches it is
/// judged: a field read that doesn't is a place to continue from.
// TODO: halvko/must#279: fields of fields (`*.a.x.&`).
// TODO: halvko/must#280: the receiver borrow belongs to P17's `.&` heads.
pub fn dot_chains<'db>(
    db: &'db dyn Db,
    item: ItemId<'db>,
    place: ExprId,
    expected: Option<&Ty>,
) -> Vec<DotChain> {
    let Some(ty) = infer(db, item).type_of_expr.get(place) else {
        return Vec::new();
    };
    let judge = Judge::new(db, item, place, expected);
    let mut chains = Vec::new();
    // The receiver's own layers.
    let mut steps = Vec::new();
    let mut layers = Vec::new();
    let mut inner = ty;
    while let Ty::Borrow {
        mutable,
        region,
        referent,
    } = inner
    {
        steps.push(ChainStep::Deref);
        layers.push((*mutable, region.clone()));
        inner = referent;
        chains.extend(judge.reaching(steps.clone(), inner, &layers));
    }
    chains.extend(judge.borrowing(vec![], ty, &[]));
    let Some(record) = crate::ty::record_of(db, inner) else {
        return chains;
    };
    for (name, field_ty) in &record.fields {
        let mut steps = steps.clone();
        steps.push(ChainStep::Field(name.clone()));
        chains.push(
            judge
                .reaching(steps.clone(), field_ty, &layers)
                .unwrap_or(DotChain {
                    steps: steps.clone(),
                    ty: field_ty.clone(),
                    fit: None,
                    refused: false,
                }),
        );
        // The field's own layers.
        let mut field_steps = steps.clone();
        let mut field_layers = layers.clone();
        let mut referent = field_ty;
        while let Ty::Borrow {
            mutable,
            region,
            referent: next,
        } = referent
        {
            field_steps.push(ChainStep::Deref);
            field_layers.push((*mutable, region.clone()));
            referent = next;
            chains.extend(judge.reaching(field_steps.clone(), referent, &field_layers));
        }
        chains.extend(judge.borrowing(steps, field_ty, &layers));
    }
    chains
}

/// What a chain's refusal is judged against: the receiver's place and the
/// position's expectation.
struct Judge<'a, 'db> {
    db: &'db dyn Db,
    item: ItemId<'db>,
    expected: Option<&'a Ty>,
    /// The expected borrow's mutability, region and referent.
    wanted: Option<(bool, &'a Region, &'a Ty)>,
    /// The borrows the receiver's place is read through (`p`'s in
    /// `p.*.x`) and what they end at.
    place: PlaceDerefs,
}

impl<'a, 'db> Judge<'a, 'db> {
    fn new(db: &'db dyn Db, item: ItemId<'db>, place: ExprId, expected: Option<&'a Ty>) -> Self {
        let wanted = match expected {
            Some(Ty::Borrow {
                mutable,
                region,
                referent,
            }) => Some((*mutable, region, &**referent)),
            _ => None,
        };
        Judge {
            db,
            item,
            expected,
            wanted,
            place: place_derefs_after_inference(db, item, place),
        }
    }

    /// The chain reading `value` out through `layers` (mutability, region),
    /// judged, if `value` reaches the expectation.
    fn reaching(
        &self,
        steps: Vec<ChainStep>,
        value: &Ty,
        layers: &[(bool, Region)],
    ) -> Option<DotChain> {
        let fit = value_fit(value, self.expected?)?;
        Some(DotChain {
            steps,
            ty: value.clone(),
            fit: Some(fit),
            refused: self.read_refused(value, fit, layers),
        })
    }

    /// `steps` (reading through `layers`) then a borrow of a place of type
    /// `referent` for the position's region, if that reaches the
    /// expectation. Refused where the place can't give it or the loan can't
    /// live as long as asked.
    fn borrowing(
        &self,
        mut steps: Vec<ChainStep>,
        referent: &Ty,
        layers: &[(bool, Region)],
    ) -> Option<DotChain> {
        let (mutable, region, wanted) = self.wanted?;
        if !referent.eq_up_to_regions(wanted) {
            return None;
        }
        steps.push(ChainStep::Borrow { mutable });
        Some(DotChain {
            steps,
            ty: Ty::borrow(mutable, region.clone(), referent.clone()),
            fit: Some(Fit::Same),
            refused: self.place.borrow_refused(mutable, layers)
                || self.loan_too_short(layers, region)
                || self.inner_regions_differ(referent, wanted),
        })
    }

    /// Whether reading `value` out through `layers` and the place's own is
    /// refused: a non-copyable value read through a borrow, a `&mut`
    /// reborrowed through a shared layer (unless the position degrades it,
    /// M07), a loan or borrow region shorter than the position's, or a
    /// region below the value's own borrow that isn't the position's.
    fn read_refused(&self, value: &Ty, fit: Fit, layers: &[(bool, Region)]) -> bool {
        let through_borrow = !layers.is_empty() || !self.place.layers.is_empty();
        match value {
            Ty::Borrow {
                mutable,
                region,
                referent,
            } => {
                let reborrow = *mutable && through_borrow;
                (reborrow && fit != Fit::Taken && self.place.borrow_refused(true, layers))
                    || self.wanted.is_some_and(|(_, wanted, wanted_referent)| {
                        self.outlives(region, wanted) == Some(false)
                            || (reborrow && self.loan_too_short(layers, wanted))
                            || self.inner_regions_differ(referent, wanted_referent)
                    })
            }
            _ => {
                (through_borrow && !crate::capability::is_copyable(self.db, value))
                    || self
                        .expected
                        .is_some_and(|expected| self.inner_regions_differ(value, expected))
            }
        }
    }

    /// Whether a region inside `value` (below its own borrow) provably isn't
    /// the one at the same spot of `expected` (M09).
    fn inner_regions_differ(&self, value: &Ty, expected: &Ty) -> bool {
        crate::ty::zip_regions(value, expected, &mut Ty::clone, &mut |region, wanted| {
            let differ = self.outlives(region, wanted) == Some(false)
                || self.outlives(wanted, region) == Some(false);
            if differ {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_break()
    }

    /// Whether a loan through `layers` and the place's own provably can't
    /// live as long as `wanted`, a signature region: it goes through no
    /// borrow at all and its root is local, or through a bounding borrow
    /// ([`PlaceDerefs::bounding`]) whose region the signature doesn't say
    /// outlives `wanted`.
    fn loan_too_short(&self, layers: &[(bool, Region)], wanted: &Region) -> bool {
        if !matches!(wanted, Region::Param { .. }) || self.place.root == DerefRoot::Unknown {
            return false;
        }
        let mut regions = self.place.bounding(layers).peekable();
        match regions.peek() {
            None => match self.place.root {
                DerefRoot::Local { .. } | DerefRoot::Temporary => true,
                DerefRoot::Item | DerefRoot::Raw | DerefRoot::Unknown => false,
            },
            Some(_) => regions.any(|(_, region)| self.outlives(region, wanted) == Some(false)),
        }
    }

    /// Whether `longer` outlives the signature region `shorter` by what the
    /// signature declares; `None` when `longer` is no signature region.
    fn outlives(&self, longer: &Region, shorter: &Region) -> Option<bool> {
        let cover = crate::outlives::region_cover(self.db, self.item);
        let (Some(longer), Some(shorter)) = (cover.node(longer), cover.node(shorter)) else {
            return None;
        };
        if !cover.is_universal(longer) || !cover.is_universal(shorter) {
            return None;
        }
        Some(cover.covers(longer).contains(&shorter))
    }
}
