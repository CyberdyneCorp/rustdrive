//! Any text: the parser never panics, every error points inside the query (or just past its
//! end), and every accepted query prints to a form that parses back to the same AST.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rustdrive_domain::search::{MAX_QUERY_CHARS, parse};

fuzz_target!(|data: &[u8]| {
    let Ok(query) = std::str::from_utf8(data) else {
        return;
    };
    match parse(query) {
        Ok(ast) => {
            let printed = ast.to_string();
            if printed.chars().count() > MAX_QUERY_CHARS {
                // Canonical numbers (`10` prints as `10.0`) can push a query near the limit
                // past it.
                return;
            }
            let again = parse(&printed)
                .unwrap_or_else(|e| panic!("{query:?} printed as {printed:?}: {e}"));
            assert_eq!(again.without_spans(), ast.without_spans(), "{printed:?}");
        }
        Err(err) => assert!(err.offset <= query.chars().count(), "{query:?}: {err}"),
    }
});
