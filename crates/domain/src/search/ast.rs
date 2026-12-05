//! The parsed form of a filter expression (design D-3.3).
//!
//! The parser (W2-QUERY) builds it, the Postgres compiler turns it into SQL with bound
//! parameters, and the in-memory fake evaluates it. Only [`FilterAst::new`] makes a
//! [`FilterAst`], so every one that reaches a compiler is within the limits and type-checked
//! against the field catalog ([`super::fields::FIELDS`]).
//!
//! Shape:
//!
//! ```text
//! FilterAst ── Expr ─┬─ And(≥ 2 Expr)        NOT binds tighter than AND, AND than OR
//!                    ├─ Or(≥ 2 Expr)
//!                    ├─ Not(Expr)
//!                    └─ Term { field, test, span }
//!
//! Test: Compare(op, Literal) | Contains(text) | In([Literal]) | Exists | Present
//! ```
//!
//! `metadata.legal.contract.status = "signed" AND label:finance` is
//! `And[Term(Metadata{legal.contract, status}, Compare(Eq, "signed")), Term(Label(finance), Present)]`.

use std::fmt;

use crate::Timestamp;
use crate::ids::NodeId;

use super::fields::{Field, FieldName, Operator, ValueKind};
use super::{MAX_DEPTH, MAX_IN_VALUES, MAX_TERMS, QueryError};

/// A half-open range of character (Unicode scalar) offsets into the query text: what error
/// offsets point at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }
}

/// A value in a term. The parser types string literals by the field: an RFC 3339 string for
/// `created`/`modified` becomes [`Literal::Time`], a node ID for `parent`/`under`
/// [`Literal::Node`]; metadata values stay strings, numbers or booleans.
#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    String(String),
    /// Finite only.
    Number(f64),
    Bool(bool),
    Time(Timestamp),
    Node(NodeId),
}

impl Literal {
    /// Whether the literal is a value of `kind`.
    pub fn fits(&self, kind: ValueKind) -> bool {
        match self {
            Literal::String(_) => matches!(kind, ValueKind::Text | ValueKind::Json),
            Literal::Number(n) => {
                n.is_finite() && matches!(kind, ValueKind::Number | ValueKind::Json)
            }
            Literal::Bool(_) => kind == ValueKind::Json,
            Literal::Time(_) => kind == ValueKind::Time,
            Literal::Node(_) => kind == ValueKind::Node,
        }
    }
}

/// A comparison operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CompareOp {
    pub fn operator(self) -> Operator {
        match self {
            CompareOp::Eq => Operator::Eq,
            CompareOp::Ne => Operator::Ne,
            CompareOp::Lt => Operator::Lt,
            CompareOp::Le => Operator::Le,
            CompareOp::Gt => Operator::Gt,
            CompareOp::Ge => Operator::Ge,
        }
    }

    /// `=` and `!=`, the only comparisons booleans take.
    pub fn is_equality(self) -> bool {
        matches!(self, CompareOp::Eq | CompareOp::Ne)
    }
}

/// What a term asks of its field.
#[derive(Debug, Clone, PartialEq)]
pub enum Test {
    /// `field <op> value`.
    Compare(CompareOp, Literal),
    /// `field ~ "text"`: case-insensitive substring.
    Contains(String),
    /// `field in [v1, v2]`: equal to any; 1 to [`MAX_IN_VALUES`] values.
    In(Vec<Literal>),
    /// `field exists`: the metadata key is present (any value, `null` included).
    Exists,
    /// The field alone: `starred`, `trashed`, `label:<name>`.
    Present,
}

impl Test {
    /// The operator as the catalog lists it; `None` for [`Test::Present`].
    pub fn operator(&self) -> Option<Operator> {
        match self {
            Test::Compare(op, _) => Some(op.operator()),
            Test::Contains(_) => Some(Operator::Contains),
            Test::In(_) => Some(Operator::In),
            Test::Exists => Some(Operator::Exists),
            Test::Present => None,
        }
    }
}

/// One test of one field, with where it was written.
#[derive(Debug, Clone, PartialEq)]
pub struct Term {
    pub field: Field,
    pub test: Test,
    pub span: Span,
}

impl Term {
    pub fn new(field: Field, test: Test, span: Span) -> Self {
        Self { field, test, span }
    }

    /// Checks the term against the catalog: the field takes the operator, and every value is
    /// of the field's kind. A failure points at the term's start.
    pub fn check(&self) -> Result<(), QueryError> {
        let spec = self.field.spec();
        let fail = |message: String| Err(QueryError::new(self.span.start, message));
        let accepted = match self.test.operator() {
            Some(op) => spec.accepts(op),
            None => spec.value == ValueKind::Flag,
        };
        if !accepted {
            return fail(self.misuse());
        }
        match &self.test {
            Test::Compare(op, value) => self.check_value(value, !op.is_equality()),
            Test::In(values) => self.check_list(values),
            Test::Contains(_) | Test::Exists | Test::Present => Ok(()),
        }
    }

    fn misuse(&self) -> String {
        match self.test.operator() {
            Some(op) => format!("`{}` does not take `{}`", self.field, op.token()),
            None => format!("`{}` needs an operator and a value", self.field),
        }
    }

    /// `ordered`: the value is compared with `<`, `<=`, `>` or `>=`, which booleans are not.
    fn check_value(&self, value: &Literal, ordered: bool) -> Result<(), QueryError> {
        let kind = self.field.spec().value;
        let fits = value.fits(kind) && !(ordered && matches!(value, Literal::Bool(_)));
        if fits {
            Ok(())
        } else {
            Err(QueryError::new(
                self.span.start,
                format!("`{}` compares with a {} value", self.field, kind.as_str()),
            ))
        }
    }

    fn check_list(&self, values: &[Literal]) -> Result<(), QueryError> {
        if values.is_empty() || values.len() > MAX_IN_VALUES {
            return Err(QueryError::new(
                self.span.start,
                format!("`in` takes 1 to {MAX_IN_VALUES} values"),
            ));
        }
        values.iter().try_for_each(|v| self.check_value(v, false))
    }
}

/// A boolean combination of terms. Build compound nodes with [`Expr::and`], [`Expr::or`] and
/// [`Expr::not`], which keep `And` and `Or` flat and at least two wide.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    Term(Term),
}

impl Expr {
    /// All of `items`; nested `And`s are flattened and a single item is returned as is.
    pub fn and(items: Vec<Expr>) -> Expr {
        Self::flat(items, Expr::And, |e| match e {
            Expr::And(inner) => Ok(inner),
            other => Err(other),
        })
    }

    /// Any of `items`; nested `Or`s are flattened and a single item is returned as is.
    pub fn or(items: Vec<Expr>) -> Expr {
        Self::flat(items, Expr::Or, |e| match e {
            Expr::Or(inner) => Ok(inner),
            other => Err(other),
        })
    }

    /// The negation of `item`.
    #[allow(
        clippy::should_implement_trait,
        reason = "a constructor named after the NOT keyword, next to `and` and `or`"
    )]
    pub fn not(item: Expr) -> Expr {
        Expr::Not(Box::new(item))
    }

    fn flat(
        items: Vec<Expr>,
        wrap: fn(Vec<Expr>) -> Expr,
        unwrap: fn(Expr) -> Result<Vec<Expr>, Expr>,
    ) -> Expr {
        let mut flat = Vec::with_capacity(items.len());
        for item in items {
            match unwrap(item) {
                Ok(inner) => flat.extend(inner),
                Err(other) => flat.push(other),
            }
        }
        match <[Expr; 1]>::try_from(flat) {
            Ok([only]) => only,
            Err(flat) => wrap(flat),
        }
    }

    /// Every term, left to right.
    pub fn terms(&self) -> Vec<&Term> {
        let mut out = Vec::new();
        self.collect_terms(&mut out);
        out
    }

    fn collect_terms<'a>(&'a self, out: &mut Vec<&'a Term>) {
        match self {
            Expr::And(items) | Expr::Or(items) => {
                for item in items {
                    item.collect_terms(out);
                }
            }
            Expr::Not(inner) => inner.collect_terms(out),
            Expr::Term(term) => out.push(term),
        }
    }

    fn clear_spans(&mut self) {
        match self {
            Expr::And(items) | Expr::Or(items) => items.iter_mut().for_each(Expr::clear_spans),
            Expr::Not(inner) => inner.clear_spans(),
            Expr::Term(term) => term.span = Span::default(),
        }
    }
}

/// A validated filter expression: at most [`MAX_DEPTH`] levels of `And`/`Or`/`Not` above any
/// term (so every recursive walk over it, the compiler's included, stays shallow), at most
/// [`MAX_TERMS`] terms, each checked against the catalog, and no empty `And`/`Or`.
#[derive(Debug, Clone, PartialEq)]
pub struct FilterAst {
    root: Expr,
}

impl FilterAst {
    /// Validates `root`, hand-built or parsed. The query-length limit is the parser's
    /// ([`super::check_length`]).
    pub fn new(root: Expr) -> Result<Self, QueryError> {
        if let Some(offset) = too_deep(&root) {
            return Err(QueryError::new(
                offset,
                format!("a query nests at most {MAX_DEPTH} levels of AND, OR and NOT"),
            ));
        }
        let terms = root.terms();
        if let Some(extra) = terms.get(MAX_TERMS) {
            return Err(QueryError::new(
                extra.span.start,
                format!("a query has at most {MAX_TERMS} terms"),
            ));
        }
        if has_empty_group(&root) {
            return Err(QueryError::new(0, "an empty group matches nothing"));
        }
        terms.iter().try_for_each(|t| t.check())?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Expr {
        &self.root
    }

    /// Every term, left to right.
    pub fn terms(&self) -> Vec<&Term> {
        self.root.terms()
    }

    /// Whether any term tests `field`, under any operator or `NOT`.
    pub fn mentions(&self, field: FieldName) -> bool {
        self.terms().iter().any(|t| t.field.name() == field)
    }

    /// Whether trashed nodes are in play: only when the query names `trashed` (search spec).
    /// Otherwise the search leaves them out.
    pub fn includes_trashed(&self) -> bool {
        self.mentions(FieldName::Trashed)
    }

    /// The same expression with every span reset, for comparing ASTs parsed from different
    /// texts (the print → parse round trip).
    #[must_use]
    pub fn without_spans(mut self) -> Self {
        self.root.clear_spans();
        self
    }
}

/// Where the first expression nested deeper than [`MAX_DEPTH`] starts, if any. Walks with an
/// explicit stack, so a hand-built AST of any depth is rejected without recursion.
fn too_deep(root: &Expr) -> Option<usize> {
    let mut stack = vec![(root, 0)];
    while let Some((expr, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return Some(first_offset(expr));
        }
        match expr {
            Expr::And(items) | Expr::Or(items) => {
                stack.extend(items.iter().rev().map(|item| (item, depth + 1)));
            }
            Expr::Not(inner) => stack.push((inner, depth + 1)),
            Expr::Term(_) => {}
        }
    }
    None
}

/// The start of the leftmost term under `expr`; 0 when it has none.
fn first_offset(mut expr: &Expr) -> usize {
    loop {
        expr = match expr {
            Expr::And(items) | Expr::Or(items) => match items.first() {
                Some(first) => first,
                None => return 0,
            },
            Expr::Not(inner) => inner,
            Expr::Term(term) => return term.span.start,
        };
    }
}

fn has_empty_group(expr: &Expr) -> bool {
    match expr {
        Expr::And(items) | Expr::Or(items) => items.is_empty() || items.iter().any(has_empty_group),
        Expr::Not(inner) => has_empty_group(inner),
        Expr::Term(_) => false,
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.start, self.end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::fields::Field;

    fn term(field: Field, test: Test) -> Expr {
        Expr::Term(Term::new(field, test, Span::new(0, 1)))
    }

    fn text(s: &str) -> Literal {
        Literal::String(s.into())
    }

    fn status() -> Field {
        Field::from_ident("metadata.legal.contract.status").unwrap()
    }

    fn at(n: usize) -> Expr {
        Expr::Term(Term::new(
            Field::Starred,
            Test::Present,
            Span::new(n, n + 7),
        ))
    }

    #[test]
    fn the_spec_example_is_an_and_of_a_metadata_and_a_label_term() {
        let ast = FilterAst::new(Expr::and(vec![
            term(status(), Test::Compare(CompareOp::Eq, text("signed"))),
            term(Field::label("finance").unwrap(), Test::Present),
        ]))
        .unwrap();
        let Expr::And(items) = ast.root() else {
            panic!("{ast:?}");
        };
        assert_eq!(items.len(), 2);
        assert!(ast.mentions(FieldName::Metadata) && ast.mentions(FieldName::Label));
        assert!(!ast.includes_trashed());
    }

    #[test]
    fn and_and_or_stay_flat_and_at_least_two_wide() {
        let nested = Expr::and(vec![at(0), Expr::and(vec![at(10), at(20)])]);
        assert!(matches!(&nested, Expr::And(items) if items.len() == 3));
        assert_eq!(Expr::or(vec![at(0)]), at(0));
        let mixed = Expr::or(vec![Expr::and(vec![at(0), at(10)]), at(20)]);
        assert!(matches!(&mixed, Expr::Or(items) if items.len() == 2));
        assert!(FilterAst::new(Expr::And(Vec::new())).is_err());
        assert!(FilterAst::new(Expr::not(Expr::Or(Vec::new()))).is_err());
    }

    #[test]
    fn terms_are_listed_left_to_right_through_not() {
        let expr = Expr::or(vec![Expr::not(at(0)), Expr::and(vec![at(10), at(20)])]);
        let starts: Vec<usize> = expr.terms().iter().map(|t| t.span.start).collect();
        assert_eq!(starts, [0, 10, 20]);
    }

    #[test]
    fn twenty_terms_pass_and_the_twenty_first_is_pointed_at() {
        let twenty: Vec<Expr> = (0..20).map(|i| at(i * 10)).collect();
        assert!(FilterAst::new(Expr::and(twenty.clone())).is_ok());
        let mut more = twenty;
        more.push(at(200));
        let err = FilterAst::new(Expr::and(more)).unwrap_err();
        assert_eq!(err.offset, 200);
    }

    /// `n` `NOT`s around the term at offset 40.
    fn nots(n: usize) -> Expr {
        (0..n).fold(at(40), |e, _| Expr::not(e))
    }

    #[test]
    fn nesting_is_limited_to_thirty_two_levels_and_the_deep_term_is_pointed_at() {
        assert!(FilterAst::new(nots(MAX_DEPTH)).is_ok());
        let err = FilterAst::new(nots(MAX_DEPTH + 1)).unwrap_err();
        assert_eq!(err.offset, 40);
        assert!(err.message.contains("32"), "{err}");
        // Alternating AND and OR nest too; the error points at the leftmost deep term.
        let mut deep = at(90);
        for level in 0..=MAX_DEPTH {
            let wrap = if level % 2 == 0 { Expr::and } else { Expr::or };
            deep = wrap(vec![deep, at(0)]);
        }
        assert_eq!(FilterAst::new(deep).unwrap_err().offset, 90);
        // Far deeper than any parser allows: rejected, not a stack overflow.
        assert!(FilterAst::new(nots(5_000)).is_err());
    }

    #[test]
    fn trashed_is_included_only_when_named_even_under_not() {
        let ast = FilterAst::new(Expr::not(term(Field::Trashed, Test::Present))).unwrap();
        assert!(ast.includes_trashed());
    }

    #[test]
    fn terms_are_type_checked_against_the_catalog() {
        let now = time::OffsetDateTime::UNIX_EPOCH;
        let node = NodeId::from_uuid(uuid::Uuid::from_u128(1));
        let good = [
            (Field::Name, Test::Contains("q4".into())),
            (
                Field::Name,
                Test::Compare(CompareOp::Eq, text("x' OR 1=1 --")),
            ),
            (Field::Mime, Test::In(vec![text("a"), text("b")])),
            (
                Field::Size,
                Test::Compare(CompareOp::Lt, Literal::Number(1_048_576.0)),
            ),
            (
                Field::Modified,
                Test::Compare(CompareOp::Ge, Literal::Time(now)),
            ),
            (
                Field::Under,
                Test::Compare(CompareOp::Eq, Literal::Node(node)),
            ),
            (
                status(),
                Test::Compare(CompareOp::Gt, Literal::Number(10_000.0)),
            ),
            (status(), Test::Compare(CompareOp::Eq, Literal::Bool(true))),
            (
                status(),
                Test::In(vec![text("signed"), Literal::Number(1.0)]),
            ),
            (status(), Test::Exists),
            (Field::Starred, Test::Present),
        ];
        for (field, test) in good {
            let t = Term::new(field, test, Span::default());
            assert_eq!(t.check(), Ok(()), "{t:?}");
        }
        let bad = [
            (Field::Name, Test::Compare(CompareOp::Lt, text("a"))),
            (Field::Name, Test::Exists),
            (Field::Name, Test::Present),
            (Field::Size, Test::Compare(CompareOp::Eq, text("big"))),
            (
                Field::Size,
                Test::Compare(CompareOp::Eq, Literal::Number(f64::NAN)),
            ),
            (
                Field::Modified,
                Test::Compare(CompareOp::Ge, text("yesterday")),
            ),
            (
                Field::Parent,
                Test::Compare(CompareOp::Ne, Literal::Node(node)),
            ),
            (Field::Owner, Test::Contains("al".into())),
            (status(), Test::Compare(CompareOp::Lt, Literal::Bool(true))),
            (status(), Test::Contains("sig".into())),
            (status(), Test::In(Vec::new())),
            (status(), Test::In(vec![Literal::Time(now)])),
            (status(), Test::Present),
            (
                Field::Trashed,
                Test::Compare(CompareOp::Eq, Literal::Bool(true)),
            ),
        ];
        for (field, test) in bad {
            let t = Term::new(field, test, Span::new(7, 9));
            let err = t.check().unwrap_err();
            assert_eq!(err.offset, 7, "{t:?}");
            assert!(err.message.contains('`'), "{err:?}");
        }
        let too_many = Test::In(vec![text("x"); MAX_IN_VALUES + 1]);
        assert!(
            Term::new(Field::Name, too_many, Span::default())
                .check()
                .is_err()
        );
    }

    #[test]
    fn spans_can_be_cleared_for_comparisons() {
        let a = FilterAst::new(Expr::and(vec![at(0), at(10)])).unwrap();
        let b = FilterAst::new(Expr::and(vec![at(3), at(30)])).unwrap();
        assert_ne!(a, b);
        assert_eq!(a.without_spans(), b.without_spans());
    }
}
