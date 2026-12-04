//! HTTP byte ranges (RFC 9110 section 14): the `Range` and `If-Range` request headers and the
//! `Content-Range` response header.
//!
//! Only one range is served. A `Range` header this server does not handle (another unit,
//! several ranges, or a malformed value) is ignored and the whole content is sent with 200, as
//! RFC 9110 allows; the client still gets correct bytes.

use std::ops::Range;

use axum::http::header::{IF_RANGE, RANGE};
use axum::http::{HeaderMap, HeaderValue};
use rustdrive_application::content::RangeSpec;

use crate::conventions::EntityTag;

/// The one byte range of a `Range` header value; `None` if the value is not a single valid
/// `bytes` range.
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

/// The range a request asks for: its `Range` header, unless `If-Range` is present and does not
/// strongly match `current` (the content changed, so the whole new content is sent). An
/// `If-Range` date never matches: downloads carry no `Last-Modified`.
pub fn requested(headers: &HeaderMap, current: &EntityTag) -> Option<RangeSpec> {
    let range = parse(headers.get(RANGE)?.to_str().ok()?)?;
    let Some(condition) = headers.get(IF_RANGE) else {
        return Some(range);
    };
    let tag = condition.to_str().ok().and_then(EntityTag::parse)?;
    tag.strong_eq(current).then_some(range)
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

/// A header value from text built of digits and ASCII punctuation.
fn ascii(text: String) -> HeaderValue {
    HeaderValue::try_from(text).unwrap_or_else(|_| unreachable!("ASCII is a valid header value"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_three_forms() {
        let cases = [
            (
                "bytes=0-499",
                RangeSpec::FromTo {
                    start: 0,
                    end_inclusive: 499,
                },
            ),
            ("bytes=500-", RangeSpec::From { start: 500 }),
            ("bytes=-100", RangeSpec::Suffix { len: 100 }),
            (
                "bytes=7-7",
                RangeSpec::FromTo {
                    start: 7,
                    end_inclusive: 7,
                },
            ),
            (
                "  Bytes = 1-2 ",
                RangeSpec::FromTo {
                    start: 1,
                    end_inclusive: 2,
                },
            ),
            ("bytes=-0", RangeSpec::Suffix { len: 0 }),
        ];
        for (value, expected) in cases {
            assert_eq!(parse(value), Some(expected), "{value:?}");
        }
    }

    #[test]
    fn ignores_what_it_does_not_serve() {
        for value in [
            "",
            "bytes",
            "bytes=",
            "bytes=-",
            "bytes=5-3",
            "bytes=0-1,4-5",
            "bytes=a-b",
            "bytes=+1-2",
            "bytes=1--2",
            "bytes=1 -2",
            "bytes=99999999999999999999-",
            "items=0-1",
        ] {
            assert_eq!(parse(value), None, "{value:?}");
        }
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    #[test]
    fn if_range_keeps_the_range_only_for_the_current_strong_tag() {
        let current = EntityTag::parse("\"v2\"").unwrap();
        let range = Some(RangeSpec::Suffix { len: 5 });
        let cases = [
            (headers(&[("range", "bytes=-5")]), range),
            (
                headers(&[("range", "bytes=-5"), ("if-range", "\"v2\"")]),
                range,
            ),
            (
                headers(&[("range", "bytes=-5"), ("if-range", "\"v1\"")]),
                None,
            ),
            (
                headers(&[("range", "bytes=-5"), ("if-range", "W/\"v2\"")]),
                None,
            ),
            (
                headers(&[
                    ("range", "bytes=-5"),
                    ("if-range", "Tue, 01 Dec 2026 10:00:00 GMT"),
                ]),
                None,
            ),
            (headers(&[("if-range", "\"v2\"")]), None),
            (headers(&[]), None),
        ];
        for (i, (h, expected)) in cases.into_iter().enumerate() {
            assert_eq!(requested(&h, &current), expected, "case {i}");
        }
    }

    #[test]
    fn formats_content_range() {
        assert_eq!(content_range(&(0..500), 1000), "bytes 0-499/1000");
        assert_eq!(content_range(&(999..1000), 1000), "bytes 999-999/1000");
        assert_eq!(unsatisfied(1000), "bytes */1000");
    }
}
