//! Moving a call's operands into `let`s: the quick fix for an operand
//! that changes a place an earlier operand borrows, and the assist that
//! spells out a call's evaluation order so the user can reorder it.
//!
//! The call becomes a block, `{ let arg = ..; f(n.&mut, arg) }`, so the
//! `let`s run exactly where and when the call did. The borrow operands
//! stay in the call: their places are evaluated after the `let`s, which
//! is the reordering the fix is for. That is offered only where it cannot
//! change what a borrowed place names, or which function is called.

use base_db::Db;
use hir::body::{Body, BodySourceMap, ExprData};
use hir::infer::InferenceResult;
use hir::{ExprId, ItemId};
use syntax::{SyntaxKind, SyntaxNode, SyntaxNodePtr, TextRange};

use crate::lower::call_operands;

/// The label of every fix and assist this module builds.
pub const LABEL: &str = "Move the arguments into `let`s before the call";

/// The quick fix for an operand of `call` at index `last` that changes
/// the place `borrow`, an earlier operand, names: every operand up to
/// `last` except the borrows moves into a `let` (see [`hoist`]).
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
    let (call, operands) = body.exprs.iter().find_map(|(call, data)| {
        if !matches!(data, ExprData::Call { .. }) {
            return None;
        }
        let operands: Vec<ExprId> = call_operands(body, infer, call).operands().collect();
        operands.contains(&borrow).then_some((call, operands))
    })?;
    let first = operands.iter().position(|&op| op == borrow)? + 1;
    let last = operands.iter().position(|&op| {
        source_map
            .node_for_expr(op)
            .is_some_and(|node| node.text_range().contains_range(access))
    })?;
    if last < first {
        return None;
    }
    hoist(db, item, call, &[borrow], last)
}

/// The assist on the innermost call `range` is in: every operand except
/// the `.&mut` borrows moves into a `let`, so the user can reorder their
/// evaluation by reordering the `let`s.
pub fn hoist_arguments(db: &dyn Db, item: ItemId<'_>, range: TextRange) -> Option<syntax::Fix> {
    let source_map = &hir::body_with_source_map(db, item).1;
    let root = base_db::parse(db, item.file(db)).syntax_node();
    let call = root
        .covering_element(range)
        .ancestors()
        .filter(|node| node.kind() == SyntaxKind::CALL_EXPR)
        .find_map(|node| source_map.expr_for_node(SyntaxNodePtr::new(&node)))?;
    let infer = hir::infer::infer(db, item);
    let last = call_operands(&hir::body_with_source_map(db, item).0, infer, call)
        .operands()
        .count()
        .checked_sub(1)?;
    hoist(db, item, call, &[], last)
}

/// Move `call`'s operands up to `last`, in order, into `let`s of a block
/// replacing the call, except `kept` and the `.&mut` borrows. `None`
/// where that could change what runs: the callee is not a name, a kept
/// operand's place is not a name under fields, derefs and indices by
/// literal or name, or a moved operand changes a name the place's
/// address or the callee depends on.
fn hoist(
    db: &dyn Db,
    item: ItemId<'_>,
    call: ExprId,
    kept: &[ExprId],
    last: usize,
) -> Option<syntax::Fix> {
    let (body, source_map) = hir::body_with_source_map(db, item);
    let infer = hir::infer::infer(db, item);
    let shape = call_operands(body, infer, call);
    let mut addressed = Vec::new();
    if let Some(callee) = shape.callee {
        match &body.exprs[callee] {
            ExprData::NameRef(name) => addressed.push(name.clone()),
            ExprData::GenericApp { .. }
            | ExprData::VariantPath { .. }
            | ExprData::ElidedVariant { .. } => {}
            _ => return None,
        }
    }
    let operands: Vec<ExprId> = shape.operands().take(last + 1).collect();
    let stays = |op: &ExprId| kept.contains(op) || is_held(body, infer, *op);
    for &op in operands.iter().filter(|op| stays(op)) {
        let named = match &body.exprs[op] {
            ExprData::Borrow { place, .. } => named_place(body, *place, false, &mut addressed),
            // An inserted reborrow: the operand is the reference.
            _ => named_place(body, op, true, &mut addressed),
        };
        if !named {
            return None;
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
        if changes_any(body, source_map, &node(op)?, &addressed) {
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

/// Whether `expr` is a place [`hoist`] may leave in place while operands
/// move before it: a name under fields, derefs and indices by literal or
/// name. Pushes onto `out` the names the place's address depends on:
/// each index name, and each name under a deref (`deref`: already under
/// one). A root name with no deref is not pushed, since writing it does
/// not move the place.
fn named_place(body: &Body, expr: ExprId, deref: bool, out: &mut Vec<String>) -> bool {
    match &body.exprs[expr] {
        ExprData::NameRef(name) => {
            if deref {
                out.push(name.clone());
            }
            true
        }
        ExprData::Field { receiver, .. } => named_place(body, *receiver, deref, out),
        ExprData::Deref { receiver } => named_place(body, *receiver, true, out),
        ExprData::Index { base, index } => {
            let index = match &body.exprs[*index] {
                ExprData::Literal(_) => true,
                ExprData::NameRef(name) => {
                    out.push(name.clone());
                    true
                }
                _ => false,
            };
            index && named_place(body, *base, deref, out)
        }
        _ => false,
    }
}

/// Whether code in `node` may change one of `names`: assign to it (a
/// place rooted at it with no deref between) or borrow it mutably or raw.
/// Reads do not count: the moved operands keep their order, and a read
/// gives the same value before the place is evaluated as after.
fn changes_any(
    body: &Body,
    source_map: &BodySourceMap,
    node: &SyntaxNode,
    names: &[String],
) -> bool {
    let changes = |place: ExprId| root_name(body, place).is_some_and(|name| names.contains(name));
    node.descendants_with_tokens()
        .filter_map(|element| element.into_node())
        .any(|node| {
            if node.kind() == SyntaxKind::ASSIGN_STMT {
                return node
                    .children()
                    .find_map(|child| source_map.expr_for_node(SyntaxNodePtr::new(&child)))
                    .is_some_and(changes);
            }
            let Some(expr) = source_map.expr_for_node(SyntaxNodePtr::new(&node)) else {
                return false;
            };
            match &body.exprs[expr] {
                ExprData::Borrow {
                    mutable: true,
                    place,
                }
                | ExprData::AddrOf { place } => changes(*place),
                _ => false,
            }
        })
}

/// The name a place is rooted at, when nothing but fields and indices
/// lie between: writing the place writes that name's own storage.
fn root_name(body: &Body, mut place: ExprId) -> Option<&String> {
    loop {
        match &body.exprs[place] {
            ExprData::NameRef(name) => return Some(name),
            ExprData::Field { receiver, .. } => place = *receiver,
            ExprData::Index { base, .. } => place = *base,
            _ => return None,
        }
    }
}
