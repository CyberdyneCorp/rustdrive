//! HTTP byte ranges on site files, by the download path's rules (RFC 9110 section 14).
//!
//! One range is served. A `Range` header this server does not handle (another unit, several
//! ranges, a malformed value) is ignored and the whole file is sent with 200. `If-Range` keeps
//! the range only when it is the file's current strong `ETag`; a date never matches (site
//! files carry no `Last-Modified`).
//!
//! Twin of `rustdrive-http`'s `range` module (the download path): keep the two in step. They
//! differ only in `If-Range`, which this one compares as the raw quoted tag rather than through
//! the API's `EntityTag`. Moving the shared parsing next to `RangeSpec` in the application's
//! `content` module is a follow-up.

use std::ops::Range;

use axum::http::header::{IF_RANGE, RANGE};
use axum::http::{HeaderMap, HeaderValue};
use rustdrive_application::content::RangeSpec;

/// The one byte range of a `Range` header value; `None` if it is not a single `bytes` range.
pub fn parse(value: &str) -> Option<RangeSpec> {
    let (unit, spec) = value.trim().split_once('=')?;
    if !unit.trim().eq_ignore_ascii_case("bytes") || spec.contains(',') {
        return None;
    }
    let (first, last) = spec.trim().split_once('-')?;
    match (number(first), number(last)) {
        (Some(start), Some(end_inclusive)) if start <= end_inclusive => Some(RangeSpec::FromTo {
            start,
            end_inclusive,
        }),
        (Some(start), None) if last.is_empty() => Some(RangeSpec::From { start }),
        (None, Some(len)) if first.is_empty() => Some(RangeSpec::Suffix { len }),
        _ => None,
    }
}

/// A non-empty run of ASCII digits that fits in a `u64`.
fn number(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| text.parse().ok()).flatten()
}

/// The range a request asks for, given the file's quoted strong tag `current`.
pub fn requested(headers: &HeaderMap, current: &str) -> Option<RangeSpec> {
    let range = parse(headers.get(RANGE)?.to_str().ok()?)?;
    match headers.get(IF_RANGE) {
        None => Some(range),
        Some(condition) => (condition.to_str().ok()?.trim() == current).then_some(range),
    }
}

/// `If-None-Match` lists `current` (weak comparison) or is `*`.
pub fn none_match(headers: &HeaderMap, current: &str) -> bool {
    let Some(value) = headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    value.split(',').map(str::trim).any(|tag| {
        let tag = tag.strip_prefix("W/").unwrap_or(tag);
        tag == "*" || tag == current
    })
}

/// `Content-Range` of a 206: `bytes first-last/size`.
pub fn content_range(range: &Range<u64>, size: u64) -> HeaderValue {
    let last = range.end.saturating_sub(1);
    ascii(format!("bytes {}-{last}/{size}", range.start))
}

/// `Content-Range` of a 416: `bytes */size`.
pub fn unsatisfied(size: u64) -> HeaderValue {
    ascii(format!("bytes */{size}"))
}

fn ascii(text: String) -> HeaderValue {
    HeaderValue::try_from(text).unwrap_or_else(|_| unreachable!("ASCII is a valid header value"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    #[test]
    fn parses_single_ranges_and_ignores_the_rest() {
        assert_eq!(
            parse("bytes=0-4"),
            Some(RangeSpec::FromTo {
                start: 0,
                end_inclusive: 4
            })
        );
        assert_eq!(parse("bytes=5-"), Some(RangeSpec::From { start: 5 }));
        assert_eq!(parse("bytes=-3"), Some(RangeSpec::Suffix { len: 3 }));
        for bad in ["bytes=0-1,3-4", "items=0-1", "bytes=5-3", "bytes=a-", ""] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn if_range_keeps_the_range_only_for_the_current_tag() {
        let tag = "\"s-1\"";
        let range = Some(RangeSpec::Suffix { len: 2 });
        assert_eq!(requested(&headers(&[("range", "bytes=-2")]), tag), range);
        let same = headers(&[("range", "bytes=-2"), ("if-range", "\"s-1\"")]);
        assert_eq!(requested(&same, tag), range);
        let weak = headers(&[("range", "bytes=-2"), ("if-range", "W/\"s-1\"")]);
        assert_eq!(requested(&weak, tag), None);
        let other = headers(&[("range", "bytes=-2"), ("if-range", "\"s-0\"")]);
        assert_eq!(requested(&other, tag), None);
    }

    #[test]
    fn if_none_match_compares_weakly() {
        let tag = "\"s-1\"";
        assert!(none_match(
            &headers(&[("if-none-match", "\"x\", W/\"s-1\"")]),
            tag
        ));
        assert!(none_match(&headers(&[("if-none-match", "*")]), tag));
        assert!(!none_match(&headers(&[("if-none-match", "\"x\"")]), tag));
        assert!(!none_match(&HeaderMap::new(), tag));
    }

    #[test]
    fn formats_content_range() {
        assert_eq!(content_range(&(0..5), 10), "bytes 0-4/10");
        assert_eq!(unsatisfied(10), "bytes */10");
    }
}
