//! [`FilterAst`] → text: the canonical form of a query, which parses back to the same AST
//! (spans aside). The round trip is a property test in `parser`'s tests.
//!
//! Parentheses are written only where precedence needs them (`NOT` over `AND` over `OR`);
//! strings escape `"` and `\`; numbers use Rust's shortest round-trip form (`1e300`, `0.1`);
//! times are RFC 3339 in UTC.

use std::fmt::{self, Write};

use time::UtcOffset;
use time::format_description::well_known::Rfc3339;

use super::ast::{CompareOp, Expr, FilterAst, Literal, Term, Test};

impl fmt::Display for FilterAst {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_expr(f, self.root())
    }
}

/// How tightly an expression binds: an operand that binds looser than its operator is
/// parenthesized.
fn precedence(expr: &Expr) -> u8 {
    match expr {
        Expr::Or(_) => 0,
        Expr::And(_) => 1,
        Expr::Not(_) | Expr::Term(_) => 2,
    }
}

fn write_expr(f: &mut fmt::Formatter<'_>, expr: &Expr) -> fmt::Result {
    match expr {
        Expr::Or(items) => write_joined(f, items, " OR ", 1),
        Expr::And(items) => write_joined(f, items, " AND ", 2),
        Expr::Not(inner) => {
            f.write_str("NOT ")?;
            write_operand(f, inner, 2)
        }
        Expr::Term(term) => write_term(f, term),
    }
}

/// `items` joined by `sep`, each parenthesized when it binds looser than `min`.
fn write_joined(f: &mut fmt::Formatter<'_>, items: &[Expr], sep: &str, min: u8) -> fmt::Result {
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            f.write_str(sep)?;
        }
        write_operand(f, item, min)?;
    }
    Ok(())
}

fn write_operand(f: &mut fmt::Formatter<'_>, expr: &Expr, min: u8) -> fmt::Result {
    if precedence(expr) < min {
        f.write_char('(')?;
        write_expr(f, expr)?;
        f.write_char(')')
    } else {
        write_expr(f, expr)
    }
}

fn write_term(f: &mut fmt::Formatter<'_>, term: &Term) -> fmt::Result {
    write!(f, "{}", term.field)?;
    match &term.test {
        Test::Compare(op, value) => {
            write!(f, " {} ", compare_token(*op))?;
            write_literal(f, value)
        }
        Test::Contains(text) => {
            f.write_str(" ~ ")?;
            write_string(f, text)
        }
        Test::In(values) => {
            f.write_str(" in [")?;
            for (i, value) in values.iter().enumerate() {
                if i > 0 {
                    f.write_str(", ")?;
                }
                write_literal(f, value)?;
            }
            f.write_char(']')
        }
        Test::Exists => f.write_str(" exists"),
        Test::Present => Ok(()),
    }
}

fn compare_token(op: CompareOp) -> &'static str {
    op.operator().token()
}

fn write_literal(f: &mut fmt::Formatter<'_>, value: &Literal) -> fmt::Result {
    match value {
        Literal::String(text) => write_string(f, text),
        Literal::Number(n) => write!(f, "{n:?}"),
        Literal::Bool(b) => write!(f, "{b}"),
        Literal::Time(at) => {
            // The parser stores UTC times only; `checked_` keeps a hand-built literal from panicking.
            let utc = at.checked_to_offset(UtcOffset::UTC).unwrap_or(*at);
            let text = utc.format(&Rfc3339).unwrap_or_else(|_| utc.to_string());
            write_string(f, &text)
        }
        Literal::Node(id) => write!(f, "\"{id}\""),
    }
}

fn write_string(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    f.write_char('"')?;
    for c in text.chars() {
        if matches!(c, '"' | '\\') {
            f.write_char('\\')?;
        }
        f.write_char(c)?;
    }
    f.write_char('"')
}

#[cfg(test)]
mod tests {
    use crate::search::fields::Field;
    use crate::search::parse;

    fn printed(query: &str) -> String {
        parse(query).unwrap().to_string()
    }

    #[test]
    fn precedence_decides_the_parentheses() {
        for (query, expected) in [
            (
                "starred OR trashed AND label:x",
                "starred OR trashed AND label:x",
            ),
            (
                "(starred OR trashed) AND label:x",
                "(starred OR trashed) AND label:x",
            ),
            ("NOT (starred AND trashed)", "NOT (starred AND trashed)"),
            ("NOT (starred OR trashed)", "NOT (starred OR trashed)"),
            ("NOT NOT starred", "NOT NOT starred"),
            ("((starred))", "starred"),
            (
                "starred AND (trashed AND label:x)",
                "starred AND trashed AND label:x",
            ),
            ("NOT starred AND trashed", "NOT starred AND trashed"),
        ] {
            assert_eq!(printed(query), expected, "{query}");
        }
    }

    #[test]
    fn literals_print_in_a_form_that_parses_back() {
        let cases = [
            (r#"name = "a\"b\\c""#, r#"name = "a\"b\\c""#),
            ("size < 10", "size < 10.0"),
            ("size < 1e300", "size < 1e300"),
            (
                r#"modified >= "2026-10-01T02:00:00+02:00""#,
                r#"modified >= "2026-10-01T00:00:00Z""#,
            ),
            (
                r#"parent = "0190A5E0-0000-7000-8000-000000000001""#,
                r#"parent = "0190a5e0-0000-7000-8000-000000000001""#,
            ),
            ("metadata.a.b.c = true", "metadata.a.b.c = true"),
            ("label:Finance", "label:Finance"),
            ("metadata.a.b.c exists", "metadata.a.b.c exists"),
            (r#"mime in ["a", "b"]"#, r#"mime in ["a", "b"]"#),
        ];
        for (query, expected) in cases {
            assert_eq!(printed(query), expected, "{query}");
        }
        assert_eq!(Field::Name.to_string(), "name");
    }
}
