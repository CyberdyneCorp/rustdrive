//! The search filter language (search spec, design D-3.3).
//!
//! - [`fields`]: the field catalog (names, value kinds, operators), shared by the parser, the
//!   compiler and the OpenAPI extension `x-filter-fields`.
//! - [`ast`]: [`FilterAst`], what a parsed query is.
//! - [`lexer`], [`parser`], [`printer`]: text ⇄ [`FilterAst`] ([`parse`], and `Display` for the
//!   canonical text).
//!
//! Limits: a query is at most [`MAX_QUERY_CHARS`] characters, [`MAX_TERMS`] terms and
//! [`MAX_DEPTH`] levels of `AND`, `OR` and `NOT`. Errors are [`QueryError`]s with the
//! character offset they point at (400 `invalid_query`).

pub mod ast;
pub mod fields;
pub mod lexer;
pub mod parser;
pub mod printer;

use std::fmt;

pub use ast::{CompareOp, Expr, FilterAst, Literal, Span, Term, Test};
pub use fields::{FIELDS, Field, FieldName, FieldSpec, KeyPath, Operator, ValueKind};
pub use parser::parse;

/// Longest query, in characters.
pub const MAX_QUERY_CHARS: usize = 2_000;
/// Most terms in one query.
pub const MAX_TERMS: usize = 20;
/// Deepest nesting of `AND`, `OR` and `NOT` above a term.
pub const MAX_DEPTH: usize = 32;
/// Most values in one `in [...]` list.
pub const MAX_IN_VALUES: usize = 100;

/// A query the filter language rejects: where (a character offset into the query) and why.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message} (at character {offset})")]
pub struct QueryError {
    pub offset: usize,
    pub message: String,
}

impl QueryError {
    pub fn new(offset: usize, message: impl Into<String>) -> Self {
        Self {
            offset,
            message: message.into(),
        }
    }
}

/// Rejects a query longer than [`MAX_QUERY_CHARS`], pointing at the first character past it.
pub fn check_length(query: &str) -> Result<(), QueryError> {
    if query.chars().count() > MAX_QUERY_CHARS {
        return Err(QueryError::new(
            MAX_QUERY_CHARS,
            format!("a query is at most {MAX_QUERY_CHARS} characters"),
        ));
    }
    Ok(())
}

impl fmt::Display for FieldName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.spec().syntax)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_are_at_most_two_thousand_characters() {
        assert!(check_length(&"é".repeat(MAX_QUERY_CHARS)).is_ok());
        let err = check_length(&"x".repeat(MAX_QUERY_CHARS + 1)).unwrap_err();
        assert_eq!(err.offset, MAX_QUERY_CHARS);
        assert!(err.to_string().contains("2000"));
    }

    #[test]
    fn field_names_display_their_syntax() {
        assert_eq!(FieldName::Label.to_string(), "label:<name>");
        assert_eq!(FieldName::Modified.to_string(), "modified");
    }
}
