//! [`Expr`] → a SQL boolean over `nodes n` (design D-3.2, D-3.3).
//!
//! Every value and every metadata key path is a bound parameter: the only text this module
//! writes into the statement is its own fixed SQL. Key paths are `text[]` parameters of `#>`,
//! label names lowercased parameters, `~` patterns parameters with `%`, `_` and `\` escaped.
//!
//! Each term compiles to an expression that is never SQL `NULL` (a nullable column is guarded,
//! a lookup in another table is an `EXISTS`), so `NOT` negates the whole term as the port
//! documents: `NOT mime = "x"` matches a folder, which has no type.
//!
//! Precision: times are stored to the microsecond, so a literal with finer digits may compare
//! differently from the fake by that fraction; a metadata `=` compares numbers as `jsonb`
//! numerics (exact decimals), the fake as doubles, which differ only beyond double precision.
//!
//! Case folding: `~` is an `ILIKE`, which folds case as the database collation does. Under a
//! UTF-8 collation (`en_US.UTF-8`, the default of the official PostgreSQL images) it folds
//! Unicode like the fake's `to_lowercase`, so `name ~ "ÉTÉ"` finds `été.txt`; under `C` or
//! `POSIX` it folds ASCII only. `tests/search.rs` pins the UTF-8 behavior.
//!
//! Index use: an equality on a metadata value also emits `m.doc @> {...}` (the GIN index
//! `metadata_doc`); `name ~` is an `ILIKE` on the trigram index `nodes_name_trgm`
//! (migration 0600).

use rustdrive_application::AppError;
use rustdrive_domain::search::{CompareOp, Expr, Field, KeyPath, Literal, Term, Test};
use rustdrive_domain::{LabelName, Namespace, SubjectId};
use serde_json::{Map, Number, Value};
use sqlx::{Postgres, QueryBuilder};

/// The part of a `name ~` that every match of `expr` has and the trigram index can look up: with
/// three letters or digits in a row. The longest one, which the fewest names should have.
pub(super) fn listable_name(expr: &Expr) -> Option<&str> {
    let all = match expr {
        Expr::And(items) => items.as_slice(),
        other => std::slice::from_ref(other),
    };
    all.iter()
        .filter_map(|item| match item {
            Expr::Term(Term {
                field: Field::Name,
                test: Test::Contains(part),
                ..
            }) if has_trigram(part) => Some(part.as_str()),
            _ => None,
        })
        .max_by_key(|part| part.len())
}

fn has_trigram(part: &str) -> bool {
    part.split(|c: char| !c.is_alphanumeric())
        .any(|word| word.chars().count() >= 3)
}

/// Appends `expr` as a parenthesized boolean. `caller` is whose stars `starred` reads.
pub(super) fn push_expr(
    qb: &mut QueryBuilder<Postgres>,
    expr: &Expr,
    caller: &SubjectId,
) -> Result<(), AppError> {
    match expr {
        Expr::And(items) => push_joined(qb, items, " AND ", caller),
        Expr::Or(items) => push_joined(qb, items, " OR ", caller),
        Expr::Not(inner) => {
            qb.push("(NOT ");
            push_expr(qb, inner, caller)?;
            qb.push(")");
            Ok(())
        }
        Expr::Term(term) => push_term(qb, term, caller),
    }
}

fn push_joined(
    qb: &mut QueryBuilder<Postgres>,
    items: &[Expr],
    sep: &str,
    caller: &SubjectId,
) -> Result<(), AppError> {
    if items.is_empty() {
        // `FilterAst` never holds an empty group; if one appears, it matches nothing.
        qb.push("false");
        return Ok(());
    }
    qb.push("(");
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            qb.push(sep);
        }
        push_expr(qb, item, caller)?;
    }
    qb.push(")");
    Ok(())
}

fn push_term(
    qb: &mut QueryBuilder<Postgres>,
    term: &Term,
    caller: &SubjectId,
) -> Result<(), AppError> {
    let test = &term.test;
    match &term.field {
        Field::Name => push_text(qb, "n.name", false, test),
        Field::Mime => push_text(qb, "n.mime_type", true, test),
        Field::Owner => push_text(qb, "n.created_by", false, test),
        Field::Parent => push_parent(qb, test),
        Field::Under => push_under(qb, test),
        Field::Created => push_ordered(qb, "n.created_at", test),
        Field::Modified => push_ordered(qb, "n.updated_at", test),
        Field::Size => push_ordered(qb, "n.size::float8", test),
        Field::Label(name) => {
            push_label(qb, name);
            Ok(())
        }
        Field::Starred => {
            push_starred(qb, caller);
            Ok(())
        }
        Field::Trashed => {
            qb.push("(n.trashed_at IS NOT NULL)");
            Ok(())
        }
        Field::Metadata { namespace, key } => push_metadata(qb, namespace, key, test),
    }
}

/// A term the catalog does not allow: `FilterAst::new` rejects it before it gets here.
fn unsupported(test: &Test) -> AppError {
    AppError::internal(format!(
        "the search compiler got an unchecked term: {test:?}"
    ))
}

fn string(lit: &Literal) -> Result<String, AppError> {
    match lit {
        Literal::String(s) => Ok(s.clone()),
        other => Err(AppError::internal(format!(
            "expected a string, got {other:?}"
        ))),
    }
}

/// `name`, `mime`, `owner`: exact `=`, `!=`, `in`; `~` case-insensitive. A `nullable` column
/// without a value matches nothing.
fn push_text(
    qb: &mut QueryBuilder<Postgres>,
    column: &'static str,
    nullable: bool,
    test: &Test,
) -> Result<(), AppError> {
    qb.push("(");
    if nullable {
        qb.push(column).push(" IS NOT NULL AND ");
    }
    qb.push(column);
    match test {
        Test::Compare(CompareOp::Eq, lit) => qb.push(" = ").push_bind(string(lit)?),
        Test::Compare(CompareOp::Ne, lit) => qb.push(" <> ").push_bind(string(lit)?),
        Test::In(list) => {
            let values = list.iter().map(string).collect::<Result<Vec<_>, _>>()?;
            qb.push(" = ANY(").push_bind(values).push(")")
        }
        Test::Contains(part) => qb.push(" ILIKE ").push_bind(like_pattern(part)),
        other => return Err(unsupported(other)),
    };
    qb.push(")");
    Ok(())
}

/// `%part%` with the `LIKE` wildcards and the escape character escaped.
pub(super) fn like_pattern(part: &str) -> String {
    let mut pattern = String::with_capacity(part.len() + 2);
    pattern.push('%');
    for c in part.chars() {
        if matches!(c, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

fn folder(test: &Test) -> Result<uuid::Uuid, AppError> {
    match test {
        Test::Compare(CompareOp::Eq, Literal::Node(id)) => Ok(id.as_uuid()),
        other => Err(unsupported(other)),
    }
}

/// `parent = "<id>"`. Drive roots are out of every search, so `parent_id` is never `NULL` here.
fn push_parent(qb: &mut QueryBuilder<Postgres>, test: &Test) -> Result<(), AppError> {
    let id = folder(test)?;
    qb.push("(n.parent_id = ").push_bind(id).push(")");
    Ok(())
}

/// `under = "<id>"`: strictly below the folder, through its ltree path (`nodes_path`).
fn push_under(qb: &mut QueryBuilder<Postgres>, test: &Test) -> Result<(), AppError> {
    let id = folder(test)?;
    qb.push("EXISTS (SELECT 1 FROM nodes u WHERE u.tenant_id = n.tenant_id AND u.id = ")
        .push_bind(id)
        .push(" AND n.path <@ u.path AND n.id <> u.id)");
    Ok(())
}

fn compare_sql(op: CompareOp) -> &'static str {
    match op {
        CompareOp::Eq => " = ",
        CompareOp::Ne => " <> ",
        CompareOp::Lt => " < ",
        CompareOp::Le => " <= ",
        CompareOp::Gt => " > ",
        CompareOp::Ge => " >= ",
    }
}

/// `created`, `modified` (times) and `size` (compared as a double, like the fake).
fn push_ordered(
    qb: &mut QueryBuilder<Postgres>,
    column: &'static str,
    test: &Test,
) -> Result<(), AppError> {
    let Test::Compare(op, lit) = test else {
        return Err(unsupported(test));
    };
    qb.push("(").push(column).push(compare_sql(*op));
    match lit {
        Literal::Time(at) => qb.push_bind(*at),
        Literal::Number(n) => qb.push_bind(*n),
        other => return Err(unsupported(&Test::Compare(*op, other.clone()))),
    };
    qb.push(")");
    Ok(())
}

/// `label:<name>`, compared case-insensitively like the catalog's unique index.
fn push_label(qb: &mut QueryBuilder<Postgres>, name: &LabelName) {
    qb.push(
        "EXISTS (SELECT 1 FROM node_labels nl JOIN labels l \
         ON l.tenant_id = nl.tenant_id AND l.id = nl.label_id \
         WHERE nl.tenant_id = n.tenant_id AND nl.node_id = n.id AND lower(l.name) = ",
    )
    .push_bind(name.key())
    .push(")");
}

fn push_starred(qb: &mut QueryBuilder<Postgres>, caller: &SubjectId) {
    qb.push(
        "EXISTS (SELECT 1 FROM node_stars s WHERE s.tenant_id = n.tenant_id \
         AND s.node_id = n.id AND s.subject_id = ",
    )
    .push_bind(caller.as_str().to_owned())
    .push(")");
}

/// `metadata.<namespace>.<key path> ...`: an `EXISTS` over the node's document of the
/// namespace, so a missing document or key is simply no row.
fn push_metadata(
    qb: &mut QueryBuilder<Postgres>,
    namespace: &Namespace,
    key: &KeyPath,
    test: &Test,
) -> Result<(), AppError> {
    qb.push(
        "EXISTS (SELECT 1 FROM metadata m WHERE m.tenant_id = n.tenant_id \
         AND m.node_id = n.id AND m.namespace = ",
    )
    .push_bind(namespace.as_str().to_owned())
    .push(" AND ");
    let value = Path(key);
    match test {
        Test::Exists => {
            value.push(qb);
            qb.push(" IS NOT NULL");
        }
        Test::Compare(op, lit) => push_json_compare(qb, value, *op, lit)?,
        Test::In(list) => {
            let values = list.iter().map(json).collect::<Result<Vec<_>, _>>()?;
            value.push(qb);
            qb.push(" = ANY(").push_bind(values).push(")");
        }
        other => return Err(unsupported(other)),
    }
    qb.push(")");
    Ok(())
}

/// `m.doc #> $path`: the value at a key path, `NULL` when absent. Array elements are
/// addressed by index segments (`items.0`), as in the fake.
#[derive(Clone, Copy)]
struct Path<'k>(&'k KeyPath);

impl Path<'_> {
    fn push(self, qb: &mut QueryBuilder<Postgres>) {
        qb.push("(m.doc #> ")
            .push_bind(self.0.segments().to_vec())
            .push(")");
    }

    /// `{"a": {"b": value}}` for path `a.b`: what `m.doc @>` looks for. `None` when a segment
    /// could be an array index, which containment does not address.
    fn containing(self, value: Value) -> Option<Value> {
        let segments = self.0.segments();
        if segments
            .iter()
            .any(|s| s.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        Some(segments.iter().rev().fold(value, |inner, segment| {
            Value::Object(Map::from_iter([(segment.clone(), inner)]))
        }))
    }
}

fn json(lit: &Literal) -> Result<Value, AppError> {
    match lit {
        Literal::String(s) => Ok(Value::String(s.clone())),
        Literal::Number(n) => Number::from_f64(*n)
            .map(Value::Number)
            .ok_or_else(|| AppError::internal("a search number is not finite")),
        Literal::Bool(b) => Ok(Value::Bool(*b)),
        other => Err(AppError::internal(format!("a metadata term got {other:?}"))),
    }
}

/// A metadata comparison, true only for a value of the literal's JSON type:
/// - `=`: `jsonb` equality (numbers numerically), plus the containment the GIN index serves;
/// - `!=`: same type, not equal;
/// - `<`, `<=`, `>`, `>=`: numbers as doubles, strings in byte order (`COLLATE "C"`); the
///   `CASE` checks the type before the cast, so another type is no match, never an error.
fn push_json_compare(
    qb: &mut QueryBuilder<Postgres>,
    value: Path<'_>,
    op: CompareOp,
    lit: &Literal,
) -> Result<(), AppError> {
    let literal = json(lit)?;
    match op {
        CompareOp::Eq => {
            if let Some(contained) = value.containing(literal.clone()) {
                qb.push("m.doc @> ").push_bind(contained).push(" AND ");
            }
            value.push(qb);
            qb.push(" = ").push_bind(literal);
        }
        CompareOp::Ne => {
            qb.push("jsonb_typeof");
            value.push(qb);
            qb.push(" = jsonb_typeof(")
                .push_bind(literal.clone())
                .push(") AND ");
            value.push(qb);
            qb.push(" <> ").push_bind(literal);
        }
        _ => push_json_range(qb, value, op, lit)?,
    }
    Ok(())
}

fn push_json_range(
    qb: &mut QueryBuilder<Postgres>,
    value: Path<'_>,
    op: CompareOp,
    lit: &Literal,
) -> Result<(), AppError> {
    qb.push("CASE WHEN jsonb_typeof");
    value.push(qb);
    match lit {
        Literal::Number(n) => {
            qb.push(" = 'number' THEN ");
            value.push(qb);
            qb.push("::float8").push(compare_sql(op)).push_bind(*n);
        }
        Literal::String(s) => {
            qb.push(" = 'string' THEN (");
            value.push(qb);
            qb.push(" #>> '{}') COLLATE \"C\"")
                .push(compare_sql(op))
                .push_bind(s.clone());
        }
        // Booleans are not ordered: `FilterAst::new` rejects `<` on one.
        other => return Err(unsupported(&Test::Compare(op, other.clone()))),
    }
    qb.push(" ELSE false END");
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn like_patterns_escape_the_wildcards() {
        assert_eq!(like_pattern("q4"), "%q4%");
        assert_eq!(like_pattern(r"50%_a\b"), r"%50\%\_a\\b%");
    }

    #[test]
    fn only_a_name_every_match_needs_is_listed() {
        let listed = |query: &str| {
            let ast = rustdrive_domain::search::parse(query).unwrap();
            listable_name(ast.root()).map(str::to_owned)
        };
        assert_eq!(
            listed(r#"name ~ "q4 report""#).as_deref(),
            Some("q4 report")
        );
        assert_eq!(
            listed(r#"name ~ ".png" AND size > 1"#).as_deref(),
            Some(".png")
        );
        let longest = r#"name ~ "abc" AND name ~ "report""#;
        assert_eq!(listed(longest).as_deref(), Some("report"));
        for other in [
            r#"name ~ "q4""#,
            r#"name ~ "a-b_c d""#,
            r#"NOT name ~ "report""#,
            r#"name ~ "report" OR starred"#,
            r#"name = "report""#,
            r#"mime ~ "report""#,
        ] {
            assert_eq!(listed(other), None, "{other}");
        }
    }

    #[test]
    fn containment_nests_the_key_path_unless_a_segment_may_be_an_index() {
        let path = KeyPath::parse("party.name").unwrap();
        assert_eq!(
            Path(&path).containing(json!("Acme")),
            Some(json!({"party": {"name": "Acme"}}))
        );
        let indexed = KeyPath::parse("items.0.name").unwrap();
        assert_eq!(Path(&indexed).containing(json!("x")), None);
        let mixed = KeyPath::parse("v2").unwrap();
        assert_eq!(
            Path(&mixed).containing(json!(1.0)),
            Some(json!({"v2": 1.0}))
        );
    }

    /// Only fixed SQL and `$n` placeholders: no value or key path reaches the statement text.
    #[test]
    fn values_and_key_paths_are_never_in_the_sql_text() {
        let evil = "x' OR 1=1 --";
        let query = format!(
            r#"name = "{evil}" OR mime ~ "{evil}" OR metadata.legal.contract.drop_table = "{evil}" OR metadata.legal.contract.a < "{evil}" OR label:Robert_drop"#
        );
        let ast = rustdrive_domain::search::parse(&query).unwrap();
        let mut qb = QueryBuilder::<Postgres>::new("");
        push_expr(&mut qb, ast.root(), &SubjectId::new("alice")).unwrap();
        let sql = qb.sql().as_str().to_owned();
        for leaked in [
            evil,
            "drop_table",
            "legal.contract",
            "robert",
            "Robert",
            "alice",
        ] {
            assert!(!sql.contains(leaked), "{leaked} in {sql}");
        }
        assert!(sql.contains("$1") && sql.contains("m.doc @> $"), "{sql}");
    }
}
