//! Moving a call's operands into `let`s: the quick fix for an operand
//! that changes a place an earlier operand borrows, and the assist that
//! spells out a call's evaluation order so the user can reorder it.
//!
//! The call becomes a block, `{ let arg = ..; f(n.&mut, arg) }`, so the
//! `let`s run exactly where and when the call did. The borrow operands
//! stay in the call: their places are evaluated after the `let`s, which
//! is the reordering the fix is for. That is offered only where it cannot
//! change what a borrowed place names, or which function is called.
//!
//! A borrowed place's address is read from its index names and from the
//! names its derefs' pointers are stored under; the callee is read from
//! its name when it is a local. A moved operand may not write or mutably
//! borrow one of those names. Pointer copies are not tracked (M07), so
//! where a borrowed place goes through a deref, a moved operand also may
//! not write a place behind any deref that can hold a pointer, nor give a
//! call a value it could write a pointer through. If a borrowed place goes
//! through a deref or reads a name, a moved operand may not touch a raw
//! pointer or contain an `unsafe` block either, since a raw pointer may
//! alias anything. A borrowed place that goes through a raw pointer gets
//! no fix.
//!
//! Known gap: a call that writes through a raw pointer stored inside a
//! value passed to it (an M18 handle) is not seen.

use base_db::Db;
use hir::body::{Body, BodySourceMap, ExprData, PlaceRoot};
use hir::infer::InferenceResult;
use hir::scopes::Resolution;
use hir::{ExprId, ItemId, Ty};
use syntax::{SyntaxKind, SyntaxNode, SyntaxNodePtr, TextRange};

use crate::lower::{CallShape, call_operands};

/// The label of every fix and assist this module builds.
pub const LABEL: &str = "Move the arguments into `let`s before the call";

/// The quick fix for an operand holding `access` that changes the place
/// `borrow`, an earlier operand of the same call, names: the operands up
/// to it move into `let`s, except the borrows (see [`hoist`]).
pub(crate) fn hoist_through(
    db: &dyn Db,
    item: ItemId<'_>,
    borrow: ExprId,
    access: ExprId,
) -> Option<syntax::Fix> {
    let (body, source_map) = hir::body_with_source_map(db, item);
    let infer = hir::infer::infer(db, item);
    let access = source_map.node_for_expr(access)?.text_range();
    // The call `borrow` is an operand of: the error path's one scan.
    let (call, shape) = body.exprs.iter().find_map(|(call, data)| {
        if !matches!(data, ExprData::Call { .. }) {
            return None;
        }
        let shape = call_operands(body, infer, call);
        let found = shape.operands().any(|op| op == borrow);
        found.then_some((call, shape))
    })?;
    let first = shape.operands().position(|op| op == borrow)? + 1;
    let last = shape.operands().position(|op| {
        source_map
            .node_for_expr(op)
            .is_some_and(|node| node.text_range().contains_range(access))
    })?;
    if last < first {
        return None;
    }
    hoist(db, item, call, &shape, &[borrow], last)
}

/// The assist on the innermost call `range` is in: every operand except
/// the `.&mut` borrows moves into a `let`, so the user can reorder their
/// evaluation by reordering the `let`s.
pub fn hoist_arguments(db: &dyn Db, item: ItemId<'_>, range: TextRange) -> Option<syntax::Fix> {
    let (body, source_map) = hir::body_with_source_map(db, item);
    let root = base_db::parse(db, item.file(db)).syntax_node();
    let call = root
        .covering_element(range)
        .ancestors()
        .filter(|node| node.kind() == SyntaxKind::CALL_EXPR)
        .find_map(|node| source_map.expr_for_node(SyntaxNodePtr::new(&node)))?;
    let shape = call_operands(body, hir::infer::infer(db, item), call);
    let last = shape.operands().count().checked_sub(1)?;
    hoist(db, item, call, &shape, &[], last)
}

/// Move `call`'s operands up to `last`, in order, into `let`s of a block
/// replacing the call, except `kept` and the `.&mut` borrows. `None`
/// where that could change what runs: the callee is not a name, a kept
/// operand's place is not a name under fields, safe derefs and indices by
/// literal or name, or a moved operand may change a place that a kept
/// place's address or the callee is read from (see the module doc).
fn hoist(
    db: &dyn Db,
    item: ItemId<'_>,
    call: ExprId,
    shape: &CallShape<'_>,
    kept: &[ExprId],
    last: usize,
) -> Option<syntax::Fix> {
    let (body, source_map) = hir::body_with_source_map(db, item);
    let infer = hir::infer::infer(db, item);
    let mut reads = Reads::default();
    if let Some(callee) = shape.callee {
        match &body.exprs[callee] {
            ExprData::NameRef(name) => {
                // A static cannot be changed; a local can.
                if let Some(Resolution::Local(_)) = hir::scopes::resolutions(db, item).get(callee) {
                    reads.names.push(name.clone());
                }
            }
            ExprData::GenericApp { .. }
            | ExprData::VariantPath { .. }
            | ExprData::ElidedVariant { .. } => {}
            _ => return None,
        }
    }
    let operands: Vec<ExprId> = shape.operands().take(last + 1).collect();
    let stays = |op: &ExprId| kept.contains(op) || is_held(body, infer, *op);
    for &op in operands.iter().filter(|op| stays(op)) {
        match &body.exprs[op] {
            ExprData::Borrow { place, .. } => reads.place(body, infer, *place)?,
            // An inserted reborrow of `op` borrows `op.*`.
            _ => {
                reads.place(body, infer, op)?;
                reads.through_deref = true;
            }
        }
    }
    let moved: Vec<ExprId> = operands.iter().copied().filter(|op| !stays(op)).collect();
    if moved.is_empty() {
        return None;
    }
    let file = item.file(db);
    let text = file.text(db);
    let root = base_db::parse(db, file).syntax_node();
    let node = |expr: ExprId| Some(source_map.node_for_expr(expr)?.to_node(&root));
    for &op in &moved {
        let guard = Guard {
            body,
            source_map,
            infer,
            reads: &reads,
        };
        if guard.may_change(&node(op)?) {
            return None;
        }
    }
    let call_range = node(call)?.text_range();
    let mut names = syntax::fresh_names(text, "arg");
    let mut lets = String::new();
    let mut replaced: Vec<(TextRange, String)> = Vec::new();
    for &op in &moved {
        let range = node(op)?.text_range();
        let name = names.next()?;
        lets.push_str(&format!("let {name} = {}; ", &text[range]));
        replaced.push((range - call_range.start(), name));
    }
    let mut rebuilt = text[call_range].to_owned();
    for (range, name) in replaced.iter().rev() {
        rebuilt.replace_range(std::ops::Range::<usize>::from(*range), name);
    }
    Some(syntax::Fix {
        label: LABEL.to_owned(),
        edits: vec![syntax::TextEdit {
            range: call_range,
            insert: format!("{{ {lets}{rebuilt} }}"),
        }],
        new_files: Vec::new(),
    })
}

/// Whether lowering holds `op`'s mint until the call: a written `.&mut`,
/// or a `&mut` reborrow the checker inserted.
fn is_held(body: &Body, infer: &InferenceResult, op: ExprId) -> bool {
    matches!(body.exprs[op], ExprData::Borrow { mutable: true, .. })
        || infer.reborrows.get(op).copied() == Some(true)
}

/// What the kept places' addresses, and the callee, are read from.
#[derive(Default)]
struct Reads {
    /// The index names, the root name of each place a kept place derefs
    /// through, and the callee when it is a local.
    names: Vec<String>,
    /// Whether a kept place goes through a deref.
    through_deref: bool,
}

impl Reads {
    /// Records what the place `expr` is read from. `None` unless it is a
    /// name under fields, derefs of safe borrows and indices by literal
    /// or name.
    fn place(&mut self, body: &Body, infer: &InferenceResult, expr: ExprId) -> Option<()> {
        match &body.exprs[expr] {
            ExprData::NameRef(_) => {}
            ExprData::Field { receiver, .. } => self.place(body, infer, *receiver)?,
            ExprData::Deref { receiver } => {
                if !matches!(infer.type_of_expr.get(*receiver), Some(Ty::Borrow { .. })) {
                    return None;
                }
                self.place(body, infer, *receiver)?;
                self.through_deref = true;
                if let PlaceRoot::Name(name) = body.place_root(*receiver).1 {
                    self.names.push(name.to_owned());
                }
            }
            ExprData::Index { base, index } => {
                match &body.exprs[*index] {
                    ExprData::Literal(_) => {}
                    ExprData::NameRef(name) => self.names.push(name.clone()),
                    _ => return None,
                }
                self.place(body, infer, *base)?;
            }
            _ => return None,
        }
        Some(())
    }
}

/// The restrictions on a moved operand (see the module doc).
struct Guard<'a> {
    body: &'a Body,
    source_map: &'a BodySourceMap,
    infer: &'a InferenceResult,
    reads: &'a Reads,
}

impl Guard<'_> {
    /// Whether code in `node` may change where a kept place points, or
    /// which function is called. Reads do not count: the moved operands
    /// keep their order, so a read gives the same value before the kept
    /// places are evaluated as after.
    fn may_change(&self, node: &SyntaxNode) -> bool {
        let (body, infer, reads) = (self.body, self.infer, self.reads);
        let raw_reaches = reads.through_deref || !reads.names.is_empty();
        node.descendants().any(|node| {
            if node.kind() == SyntaxKind::UNSAFE_BLOCK_EXPR {
                return raw_reaches;
            }
            let expr_of =
                |node: &SyntaxNode| self.source_map.expr_for_node(SyntaxNodePtr::new(node));
            if node.kind() == SyntaxKind::ASSIGN_STMT {
                return node
                    .children()
                    .find_map(|child| expr_of(&child))
                    .is_some_and(|target| self.writes(target));
            }
            let Some(expr) = expr_of(&node) else {
                return false;
            };
            if raw_reaches && matches!(infer.type_of_expr.get(expr), Some(Ty::RawPtr { .. })) {
                return true;
            }
            match &body.exprs[expr] {
                ExprData::Borrow {
                    mutable: true,
                    place,
                } => self.writes(*place),
                ExprData::Call { .. } if reads.through_deref => call_operands(body, infer, expr)
                    .operands()
                    .any(|op| infer.type_of_expr.get(op).is_none_or(Ty::may_write_pointer)),
                _ => false,
            }
        })
    }

    /// Whether writing the place `target` may change what a kept place
    /// reads: it is rooted at a name read, or it is behind a deref and may
    /// hold a pointer while a kept place goes through a deref.
    fn writes(&self, target: ExprId) -> bool {
        match self.body.place_root(target).1 {
            PlaceRoot::Name(name) => self.reads.names.iter().any(|read| read == name),
            PlaceRoot::Deref { .. } => {
                self.reads.through_deref
                    && (self.infer.type_of_expr.get(target)).is_none_or(Ty::may_hold_pointer)
            }
            PlaceRoot::Temporary(_) | PlaceRoot::Value => false,
            PlaceRoot::Missing => true,
        }
    }
}
