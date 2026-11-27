//! The place chains a dot can write after its receiver (P18): derefs
//! through the receiver's borrow layers, a field, then derefs through the
//! field's own layers or a borrow. Each comes with its type and whether the
//! checker refuses it, so completion ranks and renders what it is handed.

use base_db::Db;

use crate::ItemId;
use crate::body::{ExprId, PlaceRoot};
use crate::infer::{infer, mut_borrow_refused, mut_reborrow_refused};
use crate::scopes::{Resolution, resolutions};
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
    /// The chain reaches the expected type and the checker refuses it
    /// (P16).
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
/// the receiver's layers (`*.x`), always; and where they reach `expected`
/// (a [`value_fit`]), `*` per receiver layer, a field's own layers
/// (`*.r.*`), and the receiver or a field borrowed (`x.&`, `*.x.&mut`) for
/// the region the position asks. Only a chain that reaches `expected` is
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
    let judge = Judge {
        db,
        item,
        place,
        expected,
        shared_step: mut_reborrow_refused(db, item, place),
    };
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
    let borrow = match expected {
        Some(Ty::Borrow {
            mutable, region, ..
        }) => Some((*mutable, region)),
        _ => None,
    };
    if let Some((mutable, region)) = borrow {
        let refused =
            (mutable && mut_borrow_refused(db, item, place)) || judge.loan_too_short(&[], region);
        chains.extend(judge.borrowing(vec![ChainStep::Borrow { mutable }], ty, refused));
    }
    let Some(record) = crate::ty::record_of(db, inner) else {
        return chains;
    };
    // A field borrow's refusal is the same for every field.
    let field_borrow = borrow.map(|(mutable, region)| {
        let unique = match layers.as_slice() {
            [] => !mut_borrow_refused(db, item, place),
            _ => !judge.reborrow_refused(&layers),
        };
        let refused = (mutable && !unique) || judge.loan_too_short(&layers, region);
        (mutable, refused)
    });
    for (name, field_ty) in &record.fields {
        let mut steps = steps.clone();
        steps.push(ChainStep::Field(name.clone()));
        chains.push(
            judge
                .reaching(steps.clone(), field_ty, &layers)
                .unwrap_or(DotChain {
                    steps: steps.clone(),
                    ty: field_ty.clone(),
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
        if let Some((mutable, refused)) = field_borrow {
            steps.push(ChainStep::Borrow { mutable });
            chains.extend(judge.borrowing(steps, field_ty, refused));
        }
    }
    chains
}

/// What a chain's refusal is judged against: the receiver's place and the
/// position's expectation.
struct Judge<'a, 'db> {
    db: &'db dyn Db,
    item: ItemId<'db>,
    place: ExprId,
    expected: Option<&'a Ty>,
    /// The place is read through a shared borrow (`s.*.c` with `s: S.&`).
    shared_step: bool,
}

impl Judge<'_, '_> {
    /// The chain reading `value` out through `layers` (mutability, region),
    /// judged, if `value` reaches the expectation.
    fn reaching(
        &self,
        steps: Vec<ChainStep>,
        value: &Ty,
        layers: &[(bool, Region)],
    ) -> Option<DotChain> {
        let fit = value_fit(value, self.expected?)?;
        let refused = !layers.is_empty() && self.read_refused(value, fit, layers);
        Some(DotChain {
            steps,
            ty: value.clone(),
            refused,
        })
    }

    /// The chain borrowing a place of type `referent` for the position's
    /// region, if that reaches the expectation.
    fn borrowing(&self, steps: Vec<ChainStep>, referent: &Ty, refused: bool) -> Option<DotChain> {
        let Some(Ty::Borrow {
            mutable, region, ..
        }) = self.expected
        else {
            return None;
        };
        let ty = Ty::borrow(*mutable, region.clone(), referent.clone());
        value_fit(&ty, self.expected?)?;
        Some(DotChain { steps, ty, refused })
    }

    /// Reading `value` out of a borrow: a copy, or for a `&mut` a reborrow
    /// through every layer, which needs every layer `&mut` and no shared
    /// step in the place, unless the position degrades it to a shared one
    /// (M07); either way the reborrow lives no longer than the layers.
    fn read_refused(&self, value: &Ty, fit: Fit, layers: &[(bool, Region)]) -> bool {
        let wanted = match self.expected {
            Some(Ty::Borrow { region, .. }) => Some(region),
            _ => None,
        };
        match value {
            Ty::Borrow {
                mutable: true,
                region,
                ..
            } => {
                (fit != Fit::Taken && self.reborrow_refused(layers))
                    || wanted.is_some_and(|wanted| {
                        self.outlives(region, wanted) == Some(false)
                            || self.loan_too_short(layers, wanted)
                    })
            }
            Ty::Borrow { region, .. } => {
                wanted.is_some_and(|wanted| self.outlives(region, wanted) == Some(false))
            }
            _ => !crate::capability::is_copyable(self.db, value),
        }
    }

    /// Whether a `&mut` reborrow through `layers` is refused: a shared
    /// layer, or a shared step in the place.
    fn reborrow_refused(&self, layers: &[(bool, Region)]) -> bool {
        layers.iter().any(|(mutable, _)| !mutable) || self.shared_step
    }

    /// Whether a new borrow through `layers` (after the receiver place's own
    /// derefs) provably can't live as long as `wanted`, a signature region:
    /// it goes through no borrow at all and its root is a local, or through
    /// a borrow whose region the signature doesn't say outlives `wanted`.
    fn loan_too_short(&self, layers: &[(bool, Region)], wanted: &Region) -> bool {
        if !matches!(wanted, Region::Param { .. }) {
            return false;
        }
        let body = crate::body::body(self.db, self.item);
        let types = &infer(self.db, self.item).type_of_expr;
        let mut regions: Vec<Region> = layers.iter().map(|(_, region)| region.clone()).collect();
        let mut place = self.place;
        loop {
            match body.place_root(place) {
                (_, PlaceRoot::Deref { receiver }) => {
                    match types.get(receiver) {
                        Some(Ty::Borrow { region, .. }) => regions.push(region.clone()),
                        _ => return false,
                    }
                    place = receiver;
                }
                (root, PlaceRoot::Name(_)) if regions.is_empty() => {
                    return matches!(
                        resolutions(self.db, self.item).get(root),
                        Some(Resolution::Local(_))
                    );
                }
                (_, PlaceRoot::Temporary(_) | PlaceRoot::Value) if regions.is_empty() => {
                    return true;
                }
                _ => break,
            }
        }
        (regions.iter()).any(|region| self.outlives(region, wanted) == Some(false))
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
