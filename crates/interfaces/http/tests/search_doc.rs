//! Task 6.7: every filter of `docs/api/search.md`'s examples parses, every filter of its
//! refusals fails with an offset, and its field table names every field of the catalog
//! `x-filter-fields` exports. The smoke script runs the document's curl example against a
//! server; this test needs none.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_domain::search::{FIELDS, parse};

const DOC: &str = include_str!("../../../../docs/api/search.md");

/// The lines of the fenced block between `<!-- search:NAME:begin -->` and its end marker.
fn block(name: &str) -> Vec<&'static str> {
    let begin = format!("<!-- search:{name}:begin -->");
    let end = format!("<!-- search:{name}:end -->");
    let lines: Vec<&str> = DOC
        .lines()
        .skip_while(|line| *line != begin)
        .take_while(|line| *line != end)
        .filter(|line| !line.starts_with("```") && !line.starts_with("<!--"))
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert!(!lines.is_empty(), "no {name} block in docs/api/search.md");
    lines
}

#[test]
fn every_example_parses() {
    for query in block("examples") {
        if let Err(err) = parse(query) {
            panic!("{query:?} does not parse: {err}");
        }
    }
}

#[test]
fn every_refused_filter_fails_inside_the_query() {
    for query in block("errors") {
        let err = parse(query).expect_err(query);
        assert!(err.offset <= query.chars().count(), "{query:?}: {err}");
    }
    let err = parse(r#"label:finance AND (name ~ "q4""#).unwrap_err();
    assert_eq!(err.offset, 18, "the documented offset");
}

#[test]
fn the_field_table_names_every_field() {
    for spec in &FIELDS {
        let row = format!("| `{}` |", spec.syntax);
        assert!(
            DOC.contains(&row),
            "docs/api/search.md has no row for {row}"
        );
        assert!(parse(spec.example).is_ok(), "{}", spec.example);
    }
}
