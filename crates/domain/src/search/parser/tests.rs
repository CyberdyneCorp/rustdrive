use proptest::prelude::*;
use time::macros::datetime;

use super::*;
use crate::search::fields::KeyPath;
use crate::search::{MAX_QUERY_CHARS, MAX_TERMS};
use crate::{LabelName, Namespace};

fn ast(query: &str) -> FilterAst {
    parse(query).unwrap_or_else(|e| panic!("{query}: {e}"))
}

fn err(query: &str) -> QueryError {
    parse(query).expect_err(query)
}

fn only_term(query: &str) -> Term {
    let parsed = ast(query);
    let Expr::Term(term) = parsed.root() else {
        panic!("{query}: {parsed:?}");
    };
    term.clone()
}

fn text(s: &str) -> Literal {
    Literal::String(s.into())
}

fn meta(path: &str) -> Field {
    Field::from_ident(&format!("metadata.{path}")).unwrap()
}

const FOLDER: &str = "0190a5e0-0000-7000-8000-000000000001";

#[test]
fn every_term_type_parses() {
    let folder = Literal::Node(NodeId::from_uuid(Uuid::parse_str(FOLDER).unwrap()));
    let cases: Vec<(String, Field, Test)> = vec![
        (
            r#"name ~ "q4""#.into(),
            Field::Name,
            Test::Contains("q4".into()),
        ),
        (
            r#"name = "a.pdf""#.into(),
            Field::Name,
            Test::Compare(CompareOp::Eq, text("a.pdf")),
        ),
        (
            r#"mime != "text/plain""#.into(),
            Field::Mime,
            Test::Compare(CompareOp::Ne, text("text/plain")),
        ),
        (
            r#"owner in ["alice", "bob"]"#.into(),
            Field::Owner,
            Test::In(vec![text("alice"), text("bob")]),
        ),
        (
            format!(r#"parent = "{FOLDER}""#),
            Field::Parent,
            Test::Compare(CompareOp::Eq, folder.clone()),
        ),
        (
            format!(r#"under = "{FOLDER}""#),
            Field::Under,
            Test::Compare(CompareOp::Eq, folder),
        ),
        (
            r#"created < "2026-10-01T00:00:00Z""#.into(),
            Field::Created,
            Test::Compare(CompareOp::Lt, Literal::Time(datetime!(2026-10-01 0:00 UTC))),
        ),
        (
            r#"modified >= "2026-10-01T00:00:00.5+02:00""#.into(),
            Field::Modified,
            Test::Compare(
                CompareOp::Ge,
                Literal::Time(datetime!(2026-09-30 22:00:00.5 UTC)),
            ),
        ),
        (
            "size <= 1048576".into(),
            Field::Size,
            Test::Compare(CompareOp::Le, Literal::Number(1_048_576.0)),
        ),
        (
            "size > -0.5e1".into(),
            Field::Size,
            Test::Compare(CompareOp::Gt, Literal::Number(-5.0)),
        ),
        (
            "label:Q4-review".into(),
            Field::Label(LabelName::parse("Q4-review").unwrap()),
            Test::Present,
        ),
        ("starred".into(), Field::Starred, Test::Present),
        ("trashed".into(), Field::Trashed, Test::Present),
        (
            r#"metadata.legal.contract.status = "signed""#.into(),
            meta("legal.contract.status"),
            Test::Compare(CompareOp::Eq, text("signed")),
        ),
        (
            "metadata.legal.contract.value > 10000".into(),
            meta("legal.contract.value"),
            Test::Compare(CompareOp::Gt, Literal::Number(10_000.0)),
        ),
        (
            "metadata.legal.contract.party exists".into(),
            meta("legal.contract.party"),
            Test::Exists,
        ),
        (
            r#"metadata.legal.contract.status in ["signed","archived"]"#.into(),
            meta("legal.contract.status"),
            Test::In(vec![text("signed"), text("archived")]),
        ),
        (
            "metadata.ai.review.done != false".into(),
            meta("ai.review.done"),
            Test::Compare(CompareOp::Ne, Literal::Bool(false)),
        ),
        (
            "metadata.ai.review.items.0.score <= 3".into(),
            meta("ai.review.items.0.score"),
            Test::Compare(CompareOp::Le, Literal::Number(3.0)),
        ),
    ];
    for (query, field, test) in cases {
        let term = only_term(&query);
        assert_eq!((&term.field, &term.test), (&field, &test), "{query}");
        assert_eq!(term.span, Span::new(0, query.chars().count()), "{query}");
    }
}

#[test]
fn the_spec_examples_parse() {
    for query in [
        r#"name ~ "q4" AND mime = "application/pdf" AND modified >= "2026-10-01T00:00:00Z" AND size < 1048576"#,
        r#"metadata.legal.contract.value > 10000 AND metadata.legal.contract.party exists AND metadata.legal.contract.status in ["signed","archived"]"#,
        r#"metadata.legal.contract.status = "signed" AND label:finance"#,
        r#"under = "0190a5e0-0000-7000-8000-000000000001" AND mime ~ "image/""#,
        r#"name = "x' OR 1=1 --""#,
    ] {
        let parsed = ast(query);
        assert!(
            matches!(parsed.root(), Expr::And(_) | Expr::Term(_)),
            "{query}"
        );
    }
    let injection = only_term(r#"name = "x' OR 1=1 --""#);
    assert_eq!(
        injection.test,
        Test::Compare(CompareOp::Eq, text("x' OR 1=1 --"))
    );
}

#[test]
fn every_field_example_of_the_catalog_parses() {
    for spec in &crate::search::FIELDS {
        let term = only_term(spec.example);
        assert_eq!(term.field.name(), spec.name, "{}", spec.example);
    }
}

#[test]
fn not_binds_tighter_than_and_and_and_than_or() {
    let parsed = ast("starred OR NOT trashed AND label:x");
    let Expr::Or(items) = parsed.root() else {
        panic!("{parsed:?}");
    };
    assert!(matches!(&items[0], Expr::Term(_)));
    let Expr::And(and) = &items[1] else {
        panic!("{parsed:?}");
    };
    assert!(matches!(&and[0], Expr::Not(_)));
    let grouped = ast("(starred OR trashed) AND label:x");
    assert!(matches!(grouped.root(), Expr::And(items) if matches!(items[0], Expr::Or(_))));
    let flat = ast("starred AND (trashed AND label:x)");
    assert!(matches!(flat.root(), Expr::And(items) if items.len() == 3));
}

#[test]
fn spans_point_at_each_term() {
    let parsed = ast(r#"starred AND  name ~ "é" OR label:x"#);
    let spans: Vec<Span> = parsed.terms().iter().map(|t| t.span).collect();
    assert_eq!(
        spans,
        [Span::new(0, 7), Span::new(13, 23), Span::new(27, 34)]
    );
}

#[test]
fn an_unclosed_parenthesis_is_pointed_at() {
    let e = err(r#"label:finance AND (name ~ "q4""#);
    assert_eq!((e.offset, e.message.as_str()), (18, "unclosed parenthesis"));
    assert_eq!(err("((starred)").offset, 0);
    assert_eq!(err("(starred trashed)").offset, 9);
}

#[test]
fn syntax_errors_point_at_the_offending_token() {
    for (query, offset) in [
        ("", 0),
        ("   ", 0),
        ("AND starred", 0),
        ("starred AND", 11),
        ("starred trashed", 8),
        ("starred)", 7),
        ("name =", 6),
        ("name = AND", 7),
        ("name ~ 5", 7),
        ("name in", 7),
        (r#"name in ["a" "b"]"#, 13),
        (r#"name in ["a","#, 13),
        ("size < nope", 7),
        ("NOT", 3),
        ("()", 1),
        ("starred and trashed", 8),
    ] {
        assert_eq!(err(query).offset, offset, "{query:?}: {}", err(query));
    }
}

#[test]
fn unknown_fields_and_type_errors_point_at_the_term() {
    for (query, offset) in [
        ("  colour = \"red\"", 2),
        ("starred AND Name = \"x\"", 12),
        ("metadata.legal.contract = 1", 0),
        ("metadata.Legal.contract.x = 1", 0),
        ("metadata.legal.contract.A = 1", 0),
        ("label:", 0),
        ("starred OR label:two.words", 11),
        ("size = \"big\"", 0),
        ("name < \"a\"", 0),
        ("name", 0),
        ("trashed = true", 0),
        ("owner ~ \"al\"", 0),
        ("metadata.a.b.c < true", 0),
        ("metadata.a.b.c ~ \"x\"", 0),
        ("metadata.a.b.c in []", 0),
        ("parent != \"0190a5e0-0000-7000-8000-000000000001\"", 0),
    ] {
        assert_eq!(err(query).offset, offset, "{query:?}: {}", err(query));
    }
}

#[test]
fn values_are_typed_by_their_field() {
    let e = err(r#"modified > "yesterday""#);
    assert_eq!(e.offset, 11);
    assert!(e.message.contains("RFC 3339"), "{e}");
    let e = err(r#"modified >= "9999-12-31T23:30:00-01:00""#);
    assert_eq!(e.offset, 12, "year 10000 in UTC: {e}");
    let e = err(r#"created < "0000-01-01T00:00:00+01:00""#);
    assert_eq!(e.offset, 10, "year -1 in UTC: {e}");
    let edges = parse(
        r#"modified >= "9999-12-31T22:30:00-01:00" AND created < "0000-01-01T01:00:00+01:00""#,
    )
    .unwrap();
    assert_eq!(
        edges.to_string(),
        r#"modified >= "9999-12-31T23:30:00Z" AND created < "0000-01-01T00:00:00Z""#,
        "offsets at the edges normalize to UTC and print back"
    );
    assert_eq!(
        parse(&edges.to_string()).unwrap().without_spans(),
        edges.without_spans()
    );
    let e = err(r#"under = "not-an-id""#);
    assert_eq!(e.offset, 8);
    let looks_like_time = only_term(r#"metadata.a.b.c = "2026-10-01T00:00:00Z""#);
    assert_eq!(
        looks_like_time.test,
        Test::Compare(CompareOp::Eq, text("2026-10-01T00:00:00Z")),
        "metadata strings stay strings"
    );
}

#[test]
fn queries_are_at_most_two_thousand_characters() {
    let padded = format!("starred{}", " ".repeat(MAX_QUERY_CHARS - 7));
    assert!(parse(&padded).is_ok());
    let e = err(&format!("{padded} "));
    assert_eq!(e.offset, MAX_QUERY_CHARS);
}

#[test]
fn queries_have_at_most_twenty_terms() {
    let twenty = vec!["starred"; MAX_TERMS].join(" OR ");
    assert!(parse(&twenty).is_ok());
    let e = err(&format!("{twenty} OR trashed"));
    assert_eq!(e.offset, twenty.len() + 4, "the twenty-first term");
}

#[test]
fn nesting_is_bounded_without_deep_recursion() {
    let deep = |n: usize| format!("{}starred{}", "(".repeat(n), ")".repeat(n));
    assert!(parse(&deep(MAX_DEPTH)).is_ok());
    let e = err(&deep(MAX_DEPTH + 1));
    assert_eq!(e.offset, MAX_DEPTH);
    assert!(parse(&"NOT ".repeat(MAX_DEPTH)).is_err(), "no term");
    let e = err(&format!("{}starred", "NOT ".repeat(MAX_DEPTH + 1)));
    assert_eq!(e.offset, MAX_DEPTH * 4);
    // Far past every limit: an error, never a stack overflow.
    assert!(parse(&"(".repeat(MAX_QUERY_CHARS)).is_err());
}

#[test]
fn filter_ast_parse_is_parse() {
    assert_eq!(FilterAst::parse("starred"), parse("starred"));
}

// Property test: print → parse round trips on random valid ASTs.

fn field() -> impl Strategy<Value = Field> {
    let plain = prop_oneof![
        Just(Field::Name),
        Just(Field::Mime),
        Just(Field::Owner),
        Just(Field::Parent),
        Just(Field::Under),
        Just(Field::Created),
        Just(Field::Modified),
        Just(Field::Size),
        Just(Field::Starred),
        Just(Field::Trashed),
    ];
    let label = "[A-Za-z0-9_-]{1,12}".prop_map(|n| Field::Label(LabelName::parse(n).unwrap()));
    let metadata = (
        "[a-z][a-z0-9_]{0,6}",
        "[a-z][a-z0-9_]{0,6}",
        prop::collection::vec("[a-z0-9_]{1,6}", 1..4),
    )
        .prop_map(|(a, b, key)| Field::Metadata {
            namespace: Namespace::parse(format!("{a}.{b}")).unwrap(),
            key: KeyPath::from_segments(key).unwrap(),
        });
    prop_oneof![4 => plain, 1 => label, 3 => metadata]
}

/// Any string: quotes, backslashes, newlines, non-ASCII, SQL and JSON path syntax.
fn any_text() -> impl Strategy<Value = String> {
    prop_oneof![
        any::<String>(),
        r#"[a-z' "\\%_;\-{}$.\[\]]{0,12}"#,
        Just("x' OR 1=1 --".to_owned()),
    ]
}

fn number() -> impl Strategy<Value = f64> {
    prop_oneof![
        any::<f64>().prop_filter("finite", |n| n.is_finite()),
        (-1_000_000i32..1_000_000).prop_map(f64::from),
    ]
}

fn time() -> impl Strategy<Value = OffsetDateTime> {
    // Years 0000 to 9999 UTC and nanosecond precision: what RFC 3339 can write.
    (-62_167_219_200i64..253_402_300_799, 0u32..1_000_000_000).prop_map(|(secs, nanos)| {
        OffsetDateTime::from_unix_timestamp(secs).unwrap()
            + time::Duration::nanoseconds(nanos.into())
    })
}

fn literal(kind: ValueKind) -> BoxedStrategy<Literal> {
    match kind {
        ValueKind::Text => any_text().prop_map(Literal::String).boxed(),
        ValueKind::Number => number().prop_map(Literal::Number).boxed(),
        ValueKind::Time => time().prop_map(Literal::Time).boxed(),
        ValueKind::Node => any::<u128>()
            .prop_map(|n| Literal::Node(NodeId::from_uuid(Uuid::from_u128(n))))
            .boxed(),
        ValueKind::Json => prop_oneof![
            any_text().prop_map(Literal::String),
            number().prop_map(Literal::Number),
            any::<bool>().prop_map(Literal::Bool),
        ]
        .boxed(),
        ValueKind::Flag => Just(Literal::Bool(true)).boxed(),
    }
}

/// A test the catalog accepts for `field`.
fn test_for(field: &Field) -> BoxedStrategy<Test> {
    let spec = field.spec();
    if spec.value == ValueKind::Flag {
        return Just(Test::Present).boxed();
    }
    let kind = spec.value;
    let ops: Vec<Operator> = spec.operators.to_vec();
    prop::sample::select(ops)
        .prop_flat_map(move |op| match op {
            Operator::Contains => any_text().prop_map(Test::Contains).boxed(),
            Operator::Exists => Just(Test::Exists).boxed(),
            Operator::In => prop::collection::vec(literal(kind), 1..4)
                .prop_map(Test::In)
                .boxed(),
            other => {
                let op = compare_op(other).unwrap();
                literal(kind)
                    .prop_filter("booleans are not ordered", move |v| {
                        op.is_equality() || !matches!(v, Literal::Bool(_))
                    })
                    .prop_map(move |v| Test::Compare(op, v))
                    .boxed()
            }
        })
        .boxed()
}

fn term() -> impl Strategy<Value = Expr> {
    field().prop_flat_map(|field| {
        test_for(&field)
            .prop_map(move |test| Expr::Term(Term::new(field.clone(), test, Span::default())))
    })
}

fn expr() -> impl Strategy<Value = Expr> {
    term().prop_recursive(4, 12, 3, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 2..4).prop_map(Expr::and),
            prop::collection::vec(inner.clone(), 2..4).prop_map(Expr::or),
            inner.prop_map(Expr::not),
        ]
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn printed_asts_parse_back_to_themselves(root in expr()) {
        let Ok(original) = FilterAst::new(root) else {
            return Ok(());
        };
        let printed = original.to_string();
        prop_assume!(printed.chars().count() <= MAX_QUERY_CHARS);
        let parsed = parse(&printed)
            .map_err(|e| TestCaseError::fail(format!("{printed}: {e}")))?;
        prop_assert_eq!(parsed.without_spans(), original.without_spans(), "{}", printed);
    }

    #[test]
    fn arbitrary_text_never_panics_and_valid_queries_round_trip(query in ".{0,80}") {
        if let Ok(parsed) = parse(&query) {
            let again = parse(&parsed.to_string()).unwrap();
            prop_assert_eq!(again.without_spans(), parsed.without_spans());
        }
    }
}
