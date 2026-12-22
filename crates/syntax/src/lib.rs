//! Lossless, error-resilient syntax trees for Must.
//!
//! This crate is deliberately free of salsa and LSP dependencies: it maps
//! `&str` to a rowan green tree plus a list of errors, and nothing else.
//! Broken code still produces a tree covering every byte of the input.

pub mod ast;
mod builder;
mod grammar;
mod lexer;
mod parser;
mod syntax_kind;
mod validation;

use std::sync::Arc;

pub use grammar::sign_begins_literal_pat;
pub use lexer::{Token, char_literal_value, tokenize, unescape_char};
pub use rowan::{TextRange, TextSize};
pub use syntax_kind::{KEYWORDS, SyntaxKind};
pub use validation::{
    BoundHome, CAN_ONLY_ASSIGN_TO_A_VARIABLE, CAPABILITIES, Capability, EXTERN_FOREIGN_NAME_EMPTY,
    EXTERN_FOREIGN_NAME_FORM, EXTERN_NEEDS_PROVIDER, EXTERN_PROVIDER_FORM, FN_BOUND_NAME, ImplHome,
    MemberContext, capability_named, duplicate, impl_element_bare_head, impl_element_home,
    item_impl_home, semantic_member_context, type_param_bound_home, with_group_home,
};

/// The brace rule's wording. The grammar's recovery error and validation's
/// fix-bearing error both report it, so the phrasing is shared and the
/// variants derived, keeping the two from drifting apart.
pub(crate) const BRACE_RULE: &str = "function bodies are blocks";

/// A construction field written `name: value`. The parser reports it when
/// the operand can only be a value; hir does when a name decides it.
pub const RETIRED_FIELD_COLON: &str =
    "record fields are defined with `=` (`name = value`); `:` annotates a type";
/// The quick fix for [`RETIRED_FIELD_COLON`].
pub const RETIRED_FIELD_COLON_FIX: &str = "Replace `:` with `=`";
/// A construction field written `name: Type` with no value.
pub const FIELD_TYPE_NO_VALUE: &str =
    "this field has a type but no value; write `name: Type = value` (or `name = value`)";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SyntaxError {
    pub message: String,
    pub range: TextRange,
    /// A machine-applicable fix, when one is known.
    pub fix: Option<Fix>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Fix {
    /// Shown to the user, e.g. as a quick-fix title.
    pub label: String,
    pub edits: Vec<TextEdit>,
    /// Empty files the fix creates beside the fixed file, by name, before
    /// its edits; one that exists is left alone.
    pub new_files: Vec<String>,
}

impl Fix {
    /// A fix that deletes `range`.
    pub fn removal(label: String, range: TextRange) -> Fix {
        Fix {
            label,
            edits: vec![TextEdit {
                range,
                insert: String::new(),
            }],
            new_files: Vec::new(),
        }
    }
}

/// What to delete to remove `element` from the comma-separated list it sits
/// in, leaving the list well-formed: the element with the comma after it
/// and the space after that, else with the comma before it.
pub fn list_element_range(element: impl Into<SyntaxElement>) -> TextRange {
    let element: SyntaxElement = element.into();
    let skip_space = |mut it: Option<SyntaxElement>, forward: bool| {
        while let Some(el) = &it {
            if el.kind() != SyntaxKind::WHITESPACE {
                break;
            }
            it = if forward {
                el.next_sibling_or_token()
            } else {
                el.prev_sibling_or_token()
            };
        }
        it
    };
    let range = element.text_range();
    let next = skip_space(element.next_sibling_or_token(), true);
    let prev = skip_space(element.prev_sibling_or_token(), false);
    if let Some(comma) = next.filter(|el| el.kind() == SyntaxKind::COMMA) {
        let after = comma.next_sibling_or_token();
        let end = match after.filter(|el| el.kind() == SyntaxKind::WHITESPACE) {
            Some(space) => space.text_range().end(),
            None => comma.text_range().end(),
        };
        TextRange::new(range.start(), end)
    } else if let Some(comma) = prev.filter(|el| el.kind() == SyntaxKind::COMMA) {
        TextRange::new(comma.text_range().start(), range.end())
    } else {
        range
    }
}

/// Replace `range` with `insert`; an empty range is a pure insertion.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TextEdit {
    pub range: TextRange,
    pub insert: String,
}

/// One level of indentation for a generated line — house style, as every
/// example file writes it. Shared by every generator of multi-line source
/// text: `ide::completions`'s match-arm snippet template, and `hir`'s
/// "Add missing match arms" [`Fix`].
pub const INDENT_UNIT: &str = "    ";

/// The indentation of the line `offset` sits on — the leading run of spaces
/// and tabs, copied verbatim so a hard-tab file gets hard tabs back. Only
/// the base: a nested generated line adds [`INDENT_UNIT`] on top of it,
/// which is always spaces, so a hard-tab file gets a hard-tab base under a
/// spaces-indented body rather than hard tabs throughout.
pub fn line_indent(text: &str, offset: TextSize) -> String {
    let before = &text[..usize::from(offset)];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    text[line_start..]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

/// Names for bindings a fix introduces: `base`, `base2`, `base3`, …,
/// skipping every word `text` already uses, so a new binding never
/// shadows or is shadowed by a name in the file.
pub fn fresh_names<'a>(text: &'a str, base: &'a str) -> impl Iterator<Item = String> + 'a {
    let used: std::collections::HashSet<&str> = text
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .collect();
    (1..)
        .map(move |n: usize| {
            if n == 1 {
                base.to_owned()
            } else {
                format!("{base}{n}")
            }
        })
        .filter(move |name| !used.contains(name.as_str()))
}

/// A [`Fix`] inserting `lines` into a braced list at `anchor` (the end of
/// its last entry, or of its `{`), one per line, one [`INDENT_UNIT`] deeper
/// than `indent`, after `prefix` (a separator the last entry still needs).
/// `close` is the offset of the closing `}`, which ends on a line of its own.
pub fn insert_lines_fix(
    label: &str,
    text: &str,
    anchor: TextSize,
    close: TextSize,
    indent: &str,
    prefix: &str,
    lines: &[String],
) -> Fix {
    let mut insert = prefix.to_owned();
    insert.push_str(&indented_lines(indent, lines));
    // An existing line break before `}` already ends the last line; adding
    // one would leave a blank line. A spaces-only gap is replaced.
    let gap = &text[usize::from(anchor)..usize::from(close)];
    let mut range = TextRange::empty(anchor);
    if !gap.contains('\n') {
        insert.push('\n');
        insert.push_str(indent);
        if gap.trim().is_empty() {
            range = TextRange::new(anchor, close);
        }
    }
    Fix {
        label: label.to_owned(),
        edits: vec![TextEdit { range, insert }],
        new_files: Vec::new(),
    }
}

/// `lines`, each on a line of its own one [`INDENT_UNIT`] deeper than
/// `indent`: every line starts with a line break.
pub fn indented_lines(indent: &str, lines: &[String]) -> String {
    lines
        .iter()
        .map(|line| format!("\n{indent}{INDENT_UNIT}{line}"))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MustLanguage {}

impl rowan::Language for MustLanguage {
    type Kind = SyntaxKind;
    fn kind_from_raw(raw: rowan::SyntaxKind) -> SyntaxKind {
        raw.into()
    }
    fn kind_to_raw(kind: SyntaxKind) -> rowan::SyntaxKind {
        kind.into()
    }
}

pub type SyntaxNode = rowan::SyntaxNode<MustLanguage>;
pub type SyntaxToken = rowan::SyntaxToken<MustLanguage>;
pub type SyntaxElement = rowan::SyntaxElement<MustLanguage>;
pub type SyntaxNodePtr = rowan::ast::SyntaxNodePtr<MustLanguage>;

/// The result of parsing: a green tree (cheap to clone, `Send`) plus errors.
/// Red [`SyntaxNode`]s are materialized on demand and must not cross threads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parse {
    green: rowan::GreenNode,
    errors: Arc<[SyntaxError]>,
    /// Per error, the range of the node the parser was building when it
    /// reported it; `None` for lexer and validation errors.
    owners: Arc<[Option<TextRange>]>,
}

impl Parse {
    pub fn syntax_node(&self) -> SyntaxNode {
        SyntaxNode::new_root(self.green.clone())
    }

    pub fn tree(&self) -> ast::SourceFile {
        use ast::AstNode;
        ast::SourceFile::cast(self.syntax_node()).unwrap()
    }

    pub fn errors(&self) -> &[SyntaxError] {
        &self.errors
    }

    /// The range of the construct the error at `index` in [`Self::errors`]
    /// belongs to: the node the parser was building when it reported it,
    /// which an error naming a missing token can lie outside of. The error's
    /// own range for every other error.
    pub fn blame(&self, index: usize) -> TextRange {
        self.owners[index].unwrap_or(self.errors[index].range)
    }

    /// Tree + errors as text; the format snapshot tests assert against.
    pub fn debug_dump(&self) -> String {
        let mut out = format!("{:#?}", self.syntax_node());
        for err in self.errors.iter() {
            out.push_str(&format!("error {:?}: {}\n", err.range, err.message));
        }
        out
    }
}

pub fn parse(text: &str) -> Parse {
    let (tokens, lex_errors) = lexer::tokenize(text);
    let mut parser = parser::Parser::new(text, &tokens);
    grammar::source_file(&mut parser);
    let events = parser.finish();
    let (green, errors, owners) = builder::build(text, &tokens, events, lex_errors);
    let mut errors: Vec<(SyntaxError, Option<TextRange>)> =
        errors.into_iter().zip(owners).collect();
    // Things the grammar accepts (for resilience and fixes) but the
    // language rejects.
    errors.extend(
        validation::validate(&SyntaxNode::new_root(green.clone()))
            .into_iter()
            .map(|err| (err, None)),
    );
    // One error per position: errors are reported most-fundamental-first
    // (lexer before parser, "expected a name" before "expected `=`"), and
    // editors tend to surface only one diagnostic per spot anyway. The
    // likelier collision — the missing-`;` hint against an error on the
    // token it anchors to — is suppressed in the builder before it is ever
    // pushed (see `Builder::error`), so the dedup here only settles
    // residual same-range collisions. The sort is stable, so those are
    // settled by push order: lexer errors seed the vec first, and flipping
    // that order would flip winners.
    errors.sort_by_key(|(err, _)| (err.range.start(), err.range.end()));
    errors.dedup_by(|(next, _), (prev, _)| next.range == prev.range);
    let (errors, owners): (Vec<_>, Vec<_>) = errors.into_iter().unzip();
    Parse {
        green,
        errors: errors.into(),
        owners: owners.into(),
    }
}

#[cfg(test)]
mod tests;
