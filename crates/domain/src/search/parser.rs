//! Text → [`FilterAst`]: a hand-written recursive-descent parser (design D-3.3).
//!
//! ```text
//! query   = or
//! or      = and { "OR" and }
//! and     = unary { "AND" unary }
//! unary   = "NOT" unary | primary
//! primary = "(" or ")" | term
//! term    = label | field [ op value | "in" "[" [ value { "," value } ] "]" | "exists" ]
//! value   = string | number | "true" | "false"
//! ```
//!
//! `NOT` binds tighter than `AND`, `AND` than `OR`. A string value is typed by its field: an
//! RFC 3339 time for `created`/`modified`, a node ID for `parent`/`under`, a string otherwise.
//! The limits are checked here (length, nesting of parentheses and `NOT`, so the recursion stays
//! shallow) and by [`FilterAst::new`] (terms, depth, the field catalog). Every error carries the
//! character offset it points at; an unclosed parenthesis points at the `(`.

use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};
use uuid::Uuid;

use crate::ids::NodeId;

use super::ast::{CompareOp, Expr, FilterAst, Literal, Span, Term, Test};
use super::fields::{Field, Operator, ValueKind};
use super::lexer::{Token, TokenKind, tokenize};
use super::{MAX_DEPTH, QueryError, check_length};

impl FilterAst {
    /// Parses and validates a filter expression (`GET /v1/files?q=`).
    pub fn parse(query: &str) -> Result<FilterAst, QueryError> {
        parse(query)
    }
}

/// Parses and validates a filter expression; see the module documentation for the grammar.
pub fn parse(query: &str) -> Result<FilterAst, QueryError> {
    check_length(query)?;
    let tokens = tokenize(query)?;
    if tokens.is_empty() {
        return Err(QueryError::new(0, "the query is empty"));
    }
    let mut parser = Parser {
        tokens,
        pos: 0,
        depth: 0,
        end: query.chars().count(),
    };
    let root = parser.or()?;
    if let Some(extra) = parser.peek() {
        return Err(QueryError::new(
            extra.span.start,
            "expected AND, OR or the end of the query",
        ));
    }
    FilterAst::new(root)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    /// Parentheses and `NOT`s around the current position.
    depth: usize,
    /// The query's length in characters: where "end of query" errors point.
    end: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.pos).cloned();
        self.pos += usize::from(token.is_some());
        token
    }

    /// Where the next token starts, or the end of the query.
    fn offset(&self) -> usize {
        self.peek().map_or(self.end, |t| t.span.start)
    }

    /// Where the last consumed token ends.
    fn last_end(&self) -> usize {
        self.pos
            .checked_sub(1)
            .and_then(|i| self.tokens.get(i))
            .map_or(0, |t| t.span.end)
    }

    fn at_word(&self, word: &str) -> bool {
        matches!(self.peek(), Some(Token { kind: TokenKind::Word(w), .. }) if w == word)
    }

    fn at(&self, kind: &TokenKind) -> bool {
        self.peek().is_some_and(|t| &t.kind == kind)
    }

    fn or(&mut self) -> Result<Expr, QueryError> {
        let mut items = vec![self.and()?];
        while self.at_word("OR") {
            self.pos += 1;
            items.push(self.and()?);
        }
        Ok(Expr::or(items))
    }

    fn and(&mut self) -> Result<Expr, QueryError> {
        let mut items = vec![self.unary()?];
        while self.at_word("AND") {
            self.pos += 1;
            items.push(self.unary()?);
        }
        Ok(Expr::and(items))
    }

    fn unary(&mut self) -> Result<Expr, QueryError> {
        if self.at_word("NOT") {
            let at = self.offset();
            self.nest(at, |p| {
                p.pos += 1;
                p.unary().map(Expr::not)
            })
        } else {
            self.primary()
        }
    }

    /// Runs `inner` one nesting level deeper; `at` is where the level opens.
    fn nest(
        &mut self,
        at: usize,
        inner: impl FnOnce(&mut Self) -> Result<Expr, QueryError>,
    ) -> Result<Expr, QueryError> {
        if self.depth == MAX_DEPTH {
            return Err(QueryError::new(
                at,
                format!("a query nests at most {MAX_DEPTH} levels of parentheses and NOT"),
            ));
        }
        self.depth += 1;
        let expr = inner(self);
        self.depth -= 1;
        expr
    }

    fn primary(&mut self) -> Result<Expr, QueryError> {
        let start = self.offset();
        match self.next().map(|t| t.kind) {
            Some(TokenKind::LParen) => self.nest(start, |p| p.group(start)),
            Some(TokenKind::Label(name)) => {
                let field = Field::label_at(&name, start)?;
                Ok(self.term_of(field, Test::Present, start))
            }
            Some(TokenKind::Word(word)) if !is_keyword(&word) => self.term(&word, start),
            _ => Err(QueryError::new(start, "expected a term or `(`")),
        }
    }

    /// After a `(` at `open`: the expression and its `)`.
    fn group(&mut self, open: usize) -> Result<Expr, QueryError> {
        let expr = self.or()?;
        let at = self.offset();
        match self.next().map(|t| t.kind) {
            Some(TokenKind::RParen) => Ok(expr),
            None => Err(QueryError::new(open, "unclosed parenthesis")),
            Some(_) => Err(QueryError::new(at, "expected AND, OR or `)`")),
        }
    }

    fn term(&mut self, word: &str, start: usize) -> Result<Expr, QueryError> {
        let field = Field::parse_at(word, start)?;
        let test = self.test(&field)?;
        Ok(self.term_of(field, test, start))
    }

    fn term_of(&self, field: Field, test: Test, start: usize) -> Expr {
        Expr::Term(Term::new(field, test, Span::new(start, self.last_end())))
    }

    /// What follows a field: an operator and a value, `in [...]`, `exists`, or nothing.
    fn test(&mut self, field: &Field) -> Result<Test, QueryError> {
        if self.at_word("in") {
            self.pos += 1;
            return self.list(field).map(Test::In);
        }
        if self.at_word("exists") {
            self.pos += 1;
            return Ok(Test::Exists);
        }
        let Some(TokenKind::Op(op)) = self.peek().map(|t| t.kind.clone()) else {
            return Ok(Test::Present);
        };
        self.pos += 1;
        match compare_op(op) {
            Some(op) => Ok(Test::Compare(op, self.value(field)?)),
            None => self.contains_text(),
        }
    }

    fn contains_text(&mut self) -> Result<Test, QueryError> {
        let at = self.offset();
        match self.next().map(|t| t.kind) {
            Some(TokenKind::String(text)) => Ok(Test::Contains(text)),
            _ => Err(QueryError::new(at, "`~` takes a string")),
        }
    }

    /// `[v1, v2, ...]`.
    fn list(&mut self, field: &Field) -> Result<Vec<Literal>, QueryError> {
        if !self.at(&TokenKind::LBracket) {
            return Err(QueryError::new(self.offset(), "`in` takes a list: `[...]`"));
        }
        self.pos += 1;
        let mut values = Vec::new();
        if self.at(&TokenKind::RBracket) {
            self.pos += 1;
            return Ok(values);
        }
        loop {
            values.push(self.value(field)?);
            let at = self.offset();
            match self.next().map(|t| t.kind) {
                Some(TokenKind::Comma) => {}
                Some(TokenKind::RBracket) => return Ok(values),
                _ => return Err(QueryError::new(at, "expected `,` or `]`")),
            }
        }
    }

    fn value(&mut self, field: &Field) -> Result<Literal, QueryError> {
        let at = self.offset();
        match self.next().map(|t| t.kind) {
            Some(TokenKind::String(text)) => typed(field, text, at),
            Some(TokenKind::Number(n)) => Ok(Literal::Number(n)),
            Some(TokenKind::Word(w)) if w == "true" => Ok(Literal::Bool(true)),
            Some(TokenKind::Word(w)) if w == "false" => Ok(Literal::Bool(false)),
            _ => Err(QueryError::new(
                at,
                "expected a value: a string, a number, true or false",
            )),
        }
    }
}

fn is_keyword(word: &str) -> bool {
    super::fields::KEYWORDS.contains(&word)
}

fn compare_op(op: Operator) -> Option<CompareOp> {
    match op {
        Operator::Eq => Some(CompareOp::Eq),
        Operator::Ne => Some(CompareOp::Ne),
        Operator::Lt => Some(CompareOp::Lt),
        Operator::Le => Some(CompareOp::Le),
        Operator::Gt => Some(CompareOp::Gt),
        Operator::Ge => Some(CompareOp::Ge),
        Operator::Contains | Operator::In | Operator::Exists => None,
    }
}

/// A string literal as the field's value kind: a time, a node ID, or the string itself.
fn typed(field: &Field, text: String, at: usize) -> Result<Literal, QueryError> {
    match field.spec().value {
        ValueKind::Time => utc_time(&text).map(Literal::Time).ok_or_else(|| {
            QueryError::new(
                at,
                format!(
                    "`{field}` takes an RFC 3339 time between years 0000 and 9999 UTC, \
                     like \"2026-10-01T00:00:00Z\""
                ),
            )
        }),
        ValueKind::Node => Uuid::parse_str(&text)
            .map(|id| Literal::Node(NodeId::from_uuid(id)))
            .map_err(|_| QueryError::new(at, format!("`{field}` takes a folder ID"))),
        _ => Ok(Literal::String(text)),
    }
}

/// An RFC 3339 time normalized to UTC, or `None` when it does not parse or its UTC instant
/// falls outside years 0000..=9999. The AST only ever holds times the printer can write back
/// as RFC 3339 and a database driver can bind without overflowing.
fn utc_time(text: &str) -> Option<OffsetDateTime> {
    let utc = OffsetDateTime::parse(text, &Rfc3339)
        .ok()?
        .checked_to_offset(UtcOffset::UTC)?;
    (0..=9999).contains(&utc.year()).then_some(utc)
}

#[cfg(test)]
mod tests;
