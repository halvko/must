//! The outlives module: region inference and the universal-region check.
//!
//! This is the CFG-free half of the borrow checker — the other half, loan
//! liveness, is `mir::loans` — and it is deliberately the whole of that
//! half rather than a slice of several. Its
//! entire output is a list of diagnostics — nothing it computes is consumed
//! by lowering, layout, selection or identity, because the
//! specialization-soundness law says regions may reject programs and never
//! select behaviors. That makes the pass boundary unusually clean: delete
//! this module and the language still compiles and runs exactly the same
//! programs, minus the rejections. (X07, X18)
//!
//! # What it does
//!
//! Inference has already RECORDED, per body, every outlives obligation the
//! body incurs ([`crate::constraint::RegionConstraint`]) — reborrows,
//! `&mut`→`&` degradations, invariant relations, and the callee bounds
//! instantiated at each call site. This module does not re-derive any of
//! that from a region-erased later IR; it consumes the record (X10:
//! record, don't re-derive).
//!
//! Given those edges it computes each region's VALUE and checks one thing,
//! **the universal-region check.** A signature's regions are UNIVERSAL —
//! parameters, opaque to the body, chosen by the caller. If the body
//! forces `@a` to cover `@b` and the signature never said `@a: @b`, the
//! body is asking the caller for a guarantee it never made. Rejected,
//! blamed at the obligation's origin.
//!
//! # Where the CFG-free half ends
//!
//! Under NLL a region's value is `points ∪ free regions`, propagated by
//! subset — and subset propagation can never turn a point element into a
//! free-region element. So the free-region half of every region's value,
//! which is *exactly* what the check above asks about, is computed here
//! precisely without a point set and without reading the CFG: the check
//! compares signature regions only, so program points cannot change its
//! answer.
//!
//! Points are the OTHER half of borrow checking — how long each loan is
//! live, and therefore which accesses conflict with it. That half is
//! flow-sensitive by nature and lives where the CFG is, in `mir::loans`
//! (X06, X07). The seam between the two is [`region_cover`]: the outlives
//! graph this module builds from the recorded obligations, closed under
//! transitivity, which the MIR pass reads as "a region is live wherever a
//! region it covers is live, and everywhere if it covers a universal".
//! One graph definition ([`build_solver`]), read by both halves.
//!
//! Storage death is MIR's, the frame's included: a block end is a
//! `StorageDead`, the frame's end is `Return`, and `mir::loans` refuses a
//! borrow of a body-local still live at either. A borrow forced to a
//! universal's end is live everywhere after it gets there, so that one rule
//! is also "borrowed value does not live long enough".

use base_db::Db;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::ItemId;
use crate::constraint::{RegionConstraint, RegionConstraintReason};
use crate::item_tree::{GenericParamData, GenericParamKind};
use crate::ty::{Region, RegionVar};

/// One finding. Carries the expression to blame and everything the message
/// needs, so rendering (ranges, related locations) stays in the diagnostics
/// pass and the analysis stays free of spans — the split that keeps a
/// borrow checker from fusing with its own error reporting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutlivesDiagnostic {
    /// A signature's regions were forced into a relation the signature
    /// does not declare.
    UndeclaredOutlives {
        expr: crate::body::ExprId,
        /// The region that would have to be the longer one.
        longer: String,
        /// The region it would have to cover: one, or the members of an
        /// overlap, any one of which would do.
        shorter: Vec<String>,
        reason: RegionConstraintReason,
    },
}

impl OutlivesDiagnostic {
    pub fn expr(&self) -> crate::body::ExprId {
        match self {
            OutlivesDiagnostic::UndeclaredOutlives { expr, .. } => *expr,
        }
    }

    pub fn message(&self) -> String {
        match self {
            OutlivesDiagnostic::UndeclaredOutlives {
                longer,
                shorter,
                reason,
                ..
            } => {
                let because = match reason {
                    // Named as the operation the user performed, not as
                    // the machinery it went through: under
                    // reborrow-at-every-use a plain mention of a borrow IS
                    // a borrow site, and a message about "reborrowing"
                    // would point at code containing no visible borrow.
                    RegionConstraintReason::Reborrow => {
                        "using this borrow where a longer-lived one is expected"
                    }
                    RegionConstraintReason::Degradation => {
                        "using this `.&mut` where a longer-lived `.&` is expected"
                    }
                    RegionConstraintReason::Invariance => {
                        "requiring these two borrows to be the same type"
                    }
                    // Exhaustiveness only: under elision both ends of a
                    // `CalleeBound` edge are the call's own fresh
                    // existentials, so no rigid region ever violates it
                    // here — the blame lands on the reborrow or return
                    // that carried the element across (see the variant's
                    // doc in `constraint.rs`).
                    RegionConstraintReason::CalleeBound => "calling this function",
                    // The user wrote a `match`, not a borrow — name that,
                    // for the same reason `Reborrow` names the use rather
                    // than the machinery.
                    RegionConstraintReason::Projection => {
                        "matching this borrow to bind its payloads"
                    }
                    RegionConstraintReason::ThroughBorrow => {
                        "reaching this borrow through an outer borrow"
                    }
                };
                // A MEET on the shorter side needs only ONE member
                // covered — it is the overlap of its members, so covering
                // any of them covers it. Saying `add @a: @b + @c` would
                // ask for more than the rule does.
                let joined = shorter.join(" + ");
                if shorter.len() > 1 {
                    let options = shorter
                        .iter()
                        .map(|member| format!("`{longer}: {member}`"))
                        .collect::<Vec<_>>()
                        .join(" or ");
                    return format!(
                        "{because} needs `{longer}` to outlive the overlap of \
                         `{joined}`, which this signature does not declare; \
                         declaring {options} would be enough"
                    );
                }
                let shorter = joined;
                format!(
                    "{because} needs `{longer}` to outlive `{shorter}`, \
                     which this signature does not declare; add `{longer}: {shorter}` \
                     to the binder"
                )
            }
        }
    }
}

/// One element a region's value may contain. This solver has exactly one
/// kind: the END of a universal region — the point in the caller past
/// which that region's guarantee no longer holds. The point half of a
/// region's value (which CFG locations it covers) is never materialized
/// here: `mir::loans` answers it by liveness over [`RegionCover`], so no
/// element for it is needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum RegionElement {
    /// `end(@a)`, identified by the universal's binder index.
    End(u32),
}

/// The set of elements a region covers. Grows monotonically; never shrinks.
type RegionValue = FxHashSet<RegionElement>;

/// One edge into a region's value, carrying the obligation it came from —
/// so that when an element turns out to be illegal, the message can point
/// at the expression that PUT IT THERE.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Edge {
    kind: EdgeKind,
    origin: crate::body::ExprId,
    reason: RegionConstraintReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EdgeKind {
    /// `Values(sup) ⊇ Values(sub)` — the ordinary outlives edge.
    From(Node),
    /// `Values(sup) ⊇ ⋂ Values(parts)` — a join in the SHORTER position,
    /// which names the overlap of its members rather than each of them.
    Meet(Vec<Node>),
}

/// A node in the region graph: either one of the signature's universals or
/// one of the body's existential variables. Numbered so a single dense
/// table holds both — universals first, so a node index below
/// `universal_count` IS a universal's binder index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Node(u32);

/// The region graph of one body, plus the solver.
struct Solver {
    universal_count: u32,
    /// `universal_count + region_count` nodes.
    values: Vec<RegionValue>,
    /// `sup -> sources`: each edge says what `Values(sup)` must contain.
    edges: Vec<Vec<Edge>>,
    /// The declared `@a: @b` relation, transitively closed — what the
    /// signature promises, and therefore what the check measures against.
    declared: Vec<FxHashSet<u32>>,
    /// Per universal node, which obligation first put each element into its
    /// value. Only universals are kept, because they are the only nodes the
    /// check reports on.
    ///
    /// This is what makes blame land on the culprit. Reporting the first
    /// edge that merely HAS this region as its longer side points at
    /// whichever statement happened to come first — routinely an innocent
    /// one — and attributes the culprit's reason to it too, so a reborrow
    /// gets described as an invariance requirement.
    introduced: Vec<FxHashMap<RegionElement, (crate::body::ExprId, RegionConstraintReason)>>,
    /// `sup ⊇ meet(members)` obligations, checked separately — see
    /// [`Solver::add`]'s join arm for why propagation alone cannot carry
    /// them.
    meet_checks: Vec<(Node, Vec<Node>, crate::body::ExprId, RegionConstraintReason)>,
}

impl Solver {
    fn new(declared_bounds: Vec<Vec<u32>>, region_count: u32) -> Self {
        let universal_count = declared_bounds.len() as u32;
        let total = (universal_count + region_count) as usize;
        let mut values = vec![RegionValue::default(); total];
        // A universal covers its own end, and the ends of everything it
        // was DECLARED to outlive. That seeding is what makes the check
        // below a comparison against the signature rather than against
        // nothing.
        let declared = transitive_closure(&declared_bounds);
        for index in 0..universal_count {
            values[index as usize].insert(RegionElement::End(index));
            for &bound in &declared[index as usize] {
                values[index as usize].insert(RegionElement::End(bound));
            }
        }
        Solver {
            universal_count,
            values,
            edges: vec![Vec::new(); total],
            introduced: vec![FxHashMap::default(); universal_count as usize],
            meet_checks: Vec::new(),
            declared,
        }
    }

    /// The graph node a region denotes, or `None` for a region that is not
    /// a single solvable node (an error, or the erased region).
    fn node(&self, region: &Region) -> Option<Node> {
        match region {
            Region::Param { index, .. } if *index < self.universal_count => Some(Node(*index)),
            Region::Var(RegionVar(var)) => Some(Node(self.universal_count + var)),
            _ => None,
        }
    }

    /// Record `sup ⊇ sub`. A JOIN on either side decomposes: `@a + @b` is
    /// outlived by both members, so an obligation against the join is an
    /// obligation against each — which is what makes `+` read as
    /// conjunction rather than as a fresh region needing its own solving.
    fn add(
        &mut self,
        sup: &Region,
        sub: &Region,
        origin: crate::body::ExprId,
        reason: RegionConstraintReason,
    ) {
        match (sup, sub) {
            // A join on the LONGER side decomposes. `@a + @b` names the
            // region both outlive, so covering something means BOTH cover
            // it — which is the join reading as conjunction, applied to
            // the obligation rather than to the spelling.
            (Region::Join(parts), sub) => {
                for part in parts {
                    self.add(part, sub, origin, reason);
                }
            }
            // A join on the SHORTER side is a MEET, and decomposing it
            // there would be wrong in the expensive direction: it would
            // demand `sup` cover each member separately when covering
            // their overlap is all that was asked. One edge carrying the
            // intersection says exactly what was meant.
            (sup, Region::Join(parts)) => {
                let Some(sup_node) = self.node(sup) else {
                    return;
                };
                let nodes: Vec<Node> = parts.iter().filter_map(|part| self.node(part)).collect();
                if nodes.len() != parts.len() {
                    return;
                }
                // Two obligations, because a meet is two things at once.
                //
                // PROPAGATION: `Values(sup) ⊇ ⋂ Values(parts)`, the honest
                // set reading, which grows `sup` by whatever the members
                // genuinely share.
                //
                // And a CHECK the set model cannot express. For two
                // unrelated universals the intersection of the element
                // sets is EMPTY — `{End(@b)} ∩ {End(@c)} = ∅` — so
                // propagation alone demands nothing, while the region
                // `@b + @c` is emphatically not empty: the caller picks
                // both independently and the meet is whatever they overlap
                // in. The only way a universal can be known to cover that
                // overlap is to cover one of its members, which the
                // signature has to have said. So: at least one member must
                // be declared-outlived.
                //
                // Stricter than the set model can express, on a seam the
                // module already owns: the principled fix is a
                // `RegionElement` that can represent a meet, which is a
                // region-value change.
                self.meet_checks
                    .push((sup_node, nodes.clone(), origin, reason));
                self.edges[sup_node.0 as usize].push(Edge {
                    kind: EdgeKind::Meet(nodes),
                    origin,
                    reason,
                });
            }
            (sup, sub) => {
                if let (Some(sup), Some(sub)) = (self.node(sup), self.node(sub)) {
                    self.edges[sup.0 as usize].push(Edge {
                        kind: EdgeKind::From(sub),
                        origin,
                        reason,
                    });
                }
            }
        }
    }

    /// Propagate to a fixpoint: `Values(sup) ∪= Values(sub)` along every
    /// edge until nothing grows.
    ///
    /// A worklist rather than SCC condensation, deliberately. Invariance
    /// emits both directions at every relation site, so the graph is dense
    /// with 2-cycles — and a 2-cycle under set-union propagation simply
    /// converges, at the same answer condensation would give. Keeping the
    /// edges DIRECTED (never merging the two regions into an equivalence
    /// class) is the load-bearing part: the day a relation becomes
    /// one-directional, only which edge is emitted changes. Condensation is
    /// a speed optimization to make when a body is large enough to want
    /// one.
    fn solve(&mut self) {
        let mut changed = true;
        while changed {
            changed = false;
            for sup in 0..self.edges.len() {
                for index in 0..self.edges[sup].len() {
                    let (origin, reason) =
                        (self.edges[sup][index].origin, self.edges[sup][index].reason);
                    let source: RegionValue = match &self.edges[sup][index].kind {
                        EdgeKind::From(sub) => self.values[sub.0 as usize].clone(),
                        EdgeKind::Meet(nodes) => {
                            let mut iter = nodes.iter();
                            match iter.next() {
                                None => RegionValue::default(),
                                Some(first) => {
                                    iter.fold(self.values[first.0 as usize].clone(), |acc, node| {
                                        acc.intersection(&self.values[node.0 as usize])
                                            .copied()
                                            .collect()
                                    })
                                }
                            }
                        }
                    };
                    let additions: Vec<RegionElement> = source
                        .iter()
                        .filter(|elem| !self.values[sup].contains(*elem))
                        .copied()
                        .collect();
                    if additions.is_empty() {
                        continue;
                    }
                    if let Some(introduced) = self.introduced.get_mut(sup) {
                        for elem in &additions {
                            // First writer wins: the obligation that actually
                            // put this element here is the one to blame.
                            introduced.entry(*elem).or_insert((origin, reason));
                        }
                    }
                    self.values[sup].extend(additions);
                    changed = true;
                }
            }
        }
    }

    /// Whether the signature declares `longer: shorter` (transitively, and
    /// reflexively).
    fn declares(&self, longer: u32, shorter: u32) -> bool {
        longer == shorter || self.declared[longer as usize].contains(&shorter)
    }

    /// The outlives graph closed under transitivity, as [`RegionCover`]
    /// reads it: per node, every node its value must contain.
    ///
    /// A meet in the shorter position (`sup ⊇ ⋂ parts`) is closed over
    /// EACH part here, where the value solver above intersects them. That
    /// is the refusing direction for the cover's consumer — a loan region
    /// counted as covering more is live at more points — and the meet's
    /// own check stays with [`Solver::solve`]'s `meet_checks`.
    fn cover(&self) -> Vec<Vec<u32>> {
        let mut adjacency: Vec<Vec<u32>> = self
            .edges
            .iter()
            .map(|edges| {
                edges
                    .iter()
                    .flat_map(|edge| match &edge.kind {
                        EdgeKind::From(sub) => vec![sub.0],
                        EdgeKind::Meet(nodes) => nodes.iter().map(|node| node.0).collect(),
                    })
                    .collect()
            })
            .collect();
        for (universal, bounds) in self.declared.iter().enumerate() {
            adjacency[universal].extend(bounds.iter().copied());
        }
        transitive_closure(&adjacency)
            .into_iter()
            .enumerate()
            .map(|(node, reached)| {
                let mut covers: Vec<u32> = reached.into_iter().collect();
                covers.push(node as u32);
                covers.sort_unstable();
                covers.dedup();
                covers
            })
            .collect()
    }
}

/// Close a declared-bounds relation under transitivity — `@a: @b` and
/// `@b: @c` means the caller has already guaranteed `@a: @c`, so the body
/// may use it without saying so again.
fn transitive_closure(bounds: &[Vec<u32>]) -> Vec<FxHashSet<u32>> {
    let mut closed: Vec<FxHashSet<u32>> = bounds
        .iter()
        .map(|list| list.iter().copied().collect())
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for index in 0..closed.len() {
            let reachable: Vec<u32> = closed[index].iter().copied().collect();
            for step in reachable {
                let further: Vec<u32> = closed
                    .get(step as usize)
                    .map(|set| set.iter().copied().collect())
                    .unwrap_or_default();
                for target in further {
                    if closed[index].insert(target) {
                        changed = true;
                    }
                }
            }
        }
    }
    closed
}

/// The region graph of one body, edges recorded and not yet solved: the
/// signature's universals seeded with their declared bounds, plus every
/// obligation inference recorded. Shared by [`outlives_check`] (which
/// solves it for universal ends) and [`region_cover`] (which closes it).
fn build_solver<'db>(
    db: &'db dyn Db,
    item: ItemId<'db>,
    infer: &'db crate::infer::InferenceResult,
) -> Solver {
    let generics = universal_params(db, item);
    // Universals keep their BINDER index, so a `Region::Param`'s index is
    // its node number directly. Non-region params leave a hole, which
    // nothing ever names.
    let mut declared_bounds: Vec<Vec<u32>> = Vec::with_capacity(generics.len());
    let by_name: FxHashMap<&str, u32> = generics
        .iter()
        .enumerate()
        .filter(|(_, param)| matches!(param.kind, GenericParamKind::Region))
        .map(|(index, param)| (param.name.as_str(), index as u32))
        .collect();
    for param in generics {
        declared_bounds.push(
            param
                .outlives
                .iter()
                .filter_map(|name| by_name.get(name.as_str()).copied())
                .collect(),
        );
    }

    let mut solver = Solver::new(declared_bounds, infer.region_count);
    for RegionConstraint {
        sup,
        sub,
        origin,
        reason,
    } in &infer.region_constraints
    {
        solver.add(sup, sub, *origin, *reason);
    }
    solver
}

/// The outlives relation of one body, closed under transitivity: for every
/// region node — the signature's universals first (at their binder index),
/// then the body's existential variables — every node its value must
/// contain, itself included.
///
/// The one region graph the borrow checker has, seen by both of its halves.
/// [`outlives_check`] solves it for universal ends; `mir::loans` reads it
/// as liveness: a region is live at a point wherever a region it covers is
/// live there, and at every point if it covers a universal, because a
/// signature's region outlives the whole body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionCover {
    universal_count: u32,
    covers: Vec<Vec<u32>>,
}

impl RegionCover {
    /// The graph node a region denotes, or `None` for a region that is not
    /// a single solvable node (a join, an error, the erased region).
    pub fn node(&self, region: &Region) -> Option<u32> {
        match region {
            Region::Param { index, .. } if *index < self.universal_count => Some(*index),
            Region::Var(RegionVar(var)) => Some(self.universal_count + var),
            _ => None,
        }
    }

    /// Every node `node`'s value must contain, sorted; reflexive.
    pub fn covers(&self, node: u32) -> &[u32] {
        self.covers.get(node as usize).map_or(&[], Vec::as_slice)
    }

    /// Whether `node` is one of the signature's universals.
    pub fn is_universal(&self, node: u32) -> bool {
        node < self.universal_count
    }
}

/// `item`'s generic parameters, in binder order; a universal's node number
/// is its index here (non-region params leave holes).
fn universal_params<'db>(db: &'db dyn Db, item: ItemId<'db>) -> &'db [GenericParamData] {
    crate::item_data(db, item)
        .as_ref()
        .map_or(&[], |data| data.generics.as_slice())
}

/// A universal's name as `item`'s signature spells it, sigil included.
pub fn universal_name(db: &dyn Db, item: ItemId<'_>, node: u32) -> String {
    param_name(universal_params(db, item), node)
}

/// The name of universal `node` among `params`, sigil included.
fn param_name(params: &[GenericParamData], node: u32) -> String {
    params
        .get(node as usize)
        .map_or_else(String::new, |param| param.name.clone())
}

#[salsa::tracked(returns(ref))]
pub fn region_cover<'db>(db: &'db dyn Db, item: ItemId<'db>) -> RegionCover {
    let solver = build_solver(db, item, crate::infer::infer(db, item));
    RegionCover {
        universal_count: solver.universal_count,
        covers: solver.cover(),
    }
}

/// Borrow-check one body's regions. A pure per-body query: it reads this
/// item's inference result, its binder and its body, and nothing from any
/// other body. That isolation is enforced by the query's signature rather
/// than by convention — no cross-body facts can enter because there is
/// nowhere for them to come from.
#[salsa::tracked(returns(ref))]
pub fn outlives_check<'db>(db: &'db dyn Db, item: ItemId<'db>) -> Vec<OutlivesDiagnostic> {
    let infer = crate::infer::infer(db, item);
    let mut solver = build_solver(db, item, infer);
    solver.solve();

    let mut diagnostics = Vec::new();
    let params = universal_params(db, item);

    // 1. The universal-region check. Read off the constraints rather than
    //    off the solved values, so blame lands on the obligation the user's
    //    code created instead of on a solver fact with no source.
    for universal in 0..solver.universal_count {
        let mut offending: Vec<RegionElement> =
            solver.values[universal as usize].iter().copied().collect();
        offending.sort_unstable();
        for element in offending {
            let RegionElement::End(shorter) = element;
            if solver.declares(universal, shorter) {
                continue;
            }
            // Blamed at the obligation that INTRODUCED this element, with
            // that obligation's reason — not at whichever edge happens to
            // mention this region first, which is routinely an innocent
            // statement and routinely carries the wrong reason with it.
            let Some(&(origin, reason)) = solver.introduced[universal as usize].get(&element)
            else {
                continue;
            };
            diagnostics.push(OutlivesDiagnostic::UndeclaredOutlives {
                expr: origin,
                longer: param_name(params, universal),
                shorter: vec![param_name(params, shorter)],
                reason,
            });
        }
    }

    // 1b. The MEET obligations, which propagation cannot carry (see
    //     `Solver::add`). A universal covering `@b + @c` must be declared
    //     to outlive at least one member — that is the only way it can be
    //     KNOWN to cover their overlap, since the caller picks all three
    //     independently.
    for (sup_node, members, origin, reason) in solver.meet_checks.clone() {
        if sup_node.0 >= solver.universal_count {
            continue;
        }
        if members.iter().any(|member| {
            member.0 < solver.universal_count && solver.declares(sup_node.0, member.0)
        }) {
            continue;
        }
        let longer = param_name(params, sup_node.0);
        let shorter = members
            .iter()
            .filter(|member| member.0 < solver.universal_count)
            .map(|member| param_name(params, member.0))
            .collect::<Vec<_>>();
        if shorter.is_empty() {
            continue;
        }
        let already = diagnostics.iter().any(|diag| {
            matches!(
                diag,
                OutlivesDiagnostic::UndeclaredOutlives { longer: l, shorter: sh, .. }
                    if *l == longer && *sh == shorter
            )
        });
        if already {
            continue;
        }
        diagnostics.push(OutlivesDiagnostic::UndeclaredOutlives {
            expr: origin,
            longer,
            shorter,
            reason,
        });
    }

    diagnostics
}
