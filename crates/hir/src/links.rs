//! What an `extern` item links to: its provider record, read and checked,
//! and its foreign name (E1–E6).
//!
//! The provider is a record literal (`struct { lib = "c" }`) or the name of
//! a `const` holding one (`extern(libc)`), so reading it needs name
//! resolution, which is why this is hir's and not the item tree's.
//!
//! The record is read off its SPELLING, not evaluated: hir needs the link
//! (for the clash check, and MIR for the call), and nothing evaluates a
//! const before hir. So a provider const's value must be written as a
//! record literal (or as the plain name of another such const), each field
//! a string literal (G22).
// TODO: halvko/must#321: evaluate a provider const instead of reading its spelling.

use base_db::SourceFile;
use syntax::TextRange;
use syntax::ast::{self, AstNode};

use crate::item_tree::{Constness, ExternLink, ItemKind, item_source};
use crate::scopes::Resolution;
use crate::{Db, ItemId, ItemLoc, RelatedInfo, diag};

/// Why an `extern` item names no link. `range` is in the `extern` item's
/// own file; `related` points into a provider const when the problem lives
/// in its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkProblem {
    pub range: TextRange,
    pub message: String,
    pub related: Vec<RelatedInfo>,
    /// The provider names nothing the file has: this name, so the
    /// diagnostic can offer an import.
    pub unknown_name: Option<String>,
    /// Validation already reports this one (a syntax error), so hir adds
    /// no diagnostic; uses still trap with `message`.
    pub syntax: bool,
    /// An `abi` field in the `extern` item's own file, with its comma
    /// ([`syntax::list_element_range`]): the fix removes it.
    pub remove_abi: Option<TextRange>,
}

impl LinkProblem {
    fn at(range: TextRange, message: String) -> Self {
        LinkProblem {
            range,
            message,
            related: Vec::new(),
            unknown_name: None,
            syntax: false,
            remove_abi: None,
        }
    }

    fn syntax(range: TextRange, message: &str) -> Self {
        LinkProblem {
            syntax: true,
            ..LinkProblem::at(range, message.to_owned())
        }
    }
}

/// The link `item` declares, or why it names none. `None` when `item` is
/// not an `extern` item.
#[salsa::tracked(returns(ref))]
pub fn extern_link_resolution<'db>(
    db: &'db dyn Db,
    item: ItemId<'db>,
) -> Option<Result<ExternLink, LinkProblem>> {
    let ast::Item::StaticItem(it) = item_source(db, item)? else {
        return None;
    };
    if !it.declares_extern() {
        return None;
    }
    let Some(list) = it.extern_provider() else {
        let head = it.syntax().text_range();
        return Some(Err(LinkProblem::syntax(
            head,
            syntax::EXTERN_NEEDS_PROVIDER,
        )));
    };
    let here = list.syntax().text_range();
    let (Some(provider), None) = (list.provider(), list.bare_string()) else {
        return Some(Err(LinkProblem::syntax(here, syntax::EXTERN_PROVIDER_FORM)));
    };
    let name = match list.args().nth(1) {
        Some(arg) => match list.foreign_name() {
            Some(token) => crate::body::unescape(token.text()),
            None => {
                let range = arg.syntax().text_range();
                return Some(Err(LinkProblem::syntax(
                    range,
                    syntax::EXTERN_FOREIGN_NAME_FORM,
                )));
            }
        },
        None => it.name().map(|name| name.text()).unwrap_or_default(),
    };
    if name.is_empty() {
        return Some(Err(LinkProblem::syntax(
            here,
            syntax::EXTERN_FOREIGN_NAME_EMPTY,
        )));
    }
    let here = provider.syntax().text_range();
    let read = if let ast::Expr::RecordExpr(record) = &provider {
        read_record(record).map_err(|problem| LinkProblem {
            syntax: problem.syntax,
            remove_abi: problem.remove_abi,
            ..LinkProblem::at(problem.range, problem.message)
        })
    } else if let Some(provider_name) = list.provider_name() {
        provider_const(db, item.file(db), &provider_name.text(), here).and_then(
            |(const_file, record)| {
                read_record(&record).map_err(|problem| LinkProblem {
                    related: vec![RelatedInfo {
                        file: const_file,
                        range: problem.range,
                        message: "in the provider's value here".to_owned(),
                    }],
                    syntax: problem.syntax,
                    ..LinkProblem::at(here, problem.message)
                })
            },
        )
    } else {
        Err(LinkProblem::syntax(here, syntax::EXTERN_PROVIDER_FORM))
    };
    Some(read.map(|lib| ExternLink { lib, name }))
}

/// The item a provider NAME resolves to in `file`, whatever its kind: the
/// one answer every feature gives for `libc` in `extern(libc)`.
pub fn provider_item(db: &dyn Db, file: SourceFile, name: &str) -> Option<ItemLoc> {
    match crate::file_scope(db, file).resolve(name)? {
        Resolution::Item(loc) => Some(loc),
        _ => None,
    }
}

/// The record literal a provider name stands for, with the file it is
/// written in: the value of the `const` it names, following consts whose
/// value is the plain name of another.
fn provider_const(
    db: &dyn Db,
    mut file: SourceFile,
    name: &str,
    here: TextRange,
) -> Result<(SourceFile, ast::RecordExpr), LinkProblem> {
    let mut name = name.to_owned();
    // A chain of consts naming consts; the bound stops a cycle.
    for _ in 0..16 {
        let loc = match crate::file_scope(db, file).resolve(&name) {
            Some(Resolution::Item(loc)) => loc,
            None => {
                return Err(LinkProblem {
                    unknown_name: Some(name.clone()),
                    ..LinkProblem::at(here, diag::unresolved_name(&name))
                });
            }
            Some(Resolution::Ambiguous(_)) => {
                return Err(LinkProblem::at(here, diag::defined_multiple_times(&name)));
            }
            Some(_) => return Err(LinkProblem::at(here, diag::provider_not_a_const(&name))),
        };
        let id = loc.to_id(db);
        let is_const = crate::item_data(db, id)
            .as_ref()
            .is_some_and(|data| data.kind == ItemKind::Value(Constness::Const));
        if !is_const {
            return Err(LinkProblem::at(here, diag::provider_not_a_const(&name)));
        }
        let value = match item_source(db, id) {
            Some(ast::Item::StaticItem(it)) => it.body(),
            _ => None,
        };
        match value {
            Some(ast::Expr::RecordExpr(record)) => return Ok((loc.file, record)),
            Some(ast::Expr::PathExpr(path)) => {
                let Some(next) = path.plain_name() else {
                    break;
                };
                file = loc.file;
                name = next.text();
            }
            _ => break,
        }
    }
    Err(LinkProblem::at(here, diag::provider_not_a_record(&name)))
}

/// The provider record's `lib`, or the first problem with it, where (in
/// the record's own file), and whether validation reports it already.
/// `lib` is written once, as a non-empty string literal. `abi` is reserved
/// for calling conventions and refused while only the target's exists.
fn read_record(record: &ast::RecordExpr) -> Result<String, RecordProblem> {
    let mut lib = None;
    for field in record.fields() {
        let Some(name) = field.name_ref() else {
            continue;
        };
        let name = name.text();
        let range = field.syntax().text_range();
        let slot = match name.as_str() {
            "lib" => &mut lib,
            "abi" => {
                return Err(RecordProblem {
                    remove_abi: Some(syntax::list_element_range(field.syntax().clone())),
                    ..RecordProblem::at(range, diag::PROVIDER_ABI_UNSUPPORTED.to_owned())
                });
            }
            other => {
                return Err(RecordProblem::at(
                    range,
                    diag::unknown_provider_field(other),
                ));
            }
        };
        if slot.is_some() {
            // Validation reports every record literal's duplicate field.
            return Err(RecordProblem {
                syntax: true,
                ..RecordProblem::at(range, syntax::duplicate("field", &name))
            });
        }
        let value = match field.expr() {
            Some(ast::Expr::Literal(literal)) => match literal.kind() {
                Some(ast::LiteralKind::Str(token)) => crate::body::unescape(token.text()),
                _ => {
                    let message = diag::provider_field_not_a_string(&name);
                    return Err(RecordProblem::at(range, message));
                }
            },
            _ => {
                let message = diag::provider_field_not_a_string(&name);
                return Err(RecordProblem::at(range, message));
            }
        };
        if value.is_empty() {
            return Err(RecordProblem::at(range, diag::provider_field_empty(&name)));
        }
        *slot = Some(value);
    }
    match lib {
        Some(lib) => Ok(lib),
        None => Err(RecordProblem::at(
            record.syntax().text_range(),
            diag::PROVIDER_NEEDS_LIB.to_owned(),
        )),
    }
}

/// What is wrong with a provider record, and where in its own file.
struct RecordProblem {
    range: TextRange,
    message: String,
    /// Validation reports it already.
    syntax: bool,
    /// The `abi` field with its comma, which the fix removes.
    remove_abi: Option<TextRange>,
}

impl RecordProblem {
    fn at(range: TextRange, message: String) -> Self {
        RecordProblem {
            range,
            message,
            syntax: false,
            remove_abi: None,
        }
    }
}
