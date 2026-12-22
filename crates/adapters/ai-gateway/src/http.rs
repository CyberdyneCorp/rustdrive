//! One JSON request to the gateway: no proxy, no redirects, a deadline, an answer read under a
//! cap, and every failure reduced to a [`GatewayError`]. The body of an error is not read.

use std::time::Duration;

use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER};
use reqwest::{Response, StatusCode, Url};
use rustdrive_application::ports::model_gateway::MAX_RETRY_AFTER;
use rustdrive_application::ports::{GatewayError, TokenUsage};
use rustdrive_domain::{AnswerProblem, Timestamp};
use secrecy::ExposeSecret;
use serde_json::Value;
use time::PrimitiveDateTime;
use time::macros::format_description;

use crate::settings::{GatewaySettings, SettingsError};

/// The most bytes read of a description or a transcript (AI4).
pub const MAX_CHAT_ANSWER_BYTES: usize = 1024 * 1024;
/// The most bytes read of a batch of embeddings (AI4).
pub const MAX_EMBED_ANSWER_BYTES: usize = 8 * 1024 * 1024;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The pooled client with the key on every request.
pub(crate) fn client(settings: &GatewaySettings) -> Result<reqwest::Client, SettingsError> {
    reqwest::Client::builder()
        .default_headers(key_header(settings)?)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .https_only(!settings.allow_http)
        .connect_timeout(CONNECT_TIMEOUT.min(settings.timeout))
        .timeout(settings.timeout)
        .build()
        .map_err(|_| SettingsError::Client)
}

fn key_header(settings: &GatewaySettings) -> Result<HeaderMap, SettingsError> {
    let key = settings.api_key.expose_secret();
    if key.is_empty() {
        return Err(SettingsError::Key);
    }
    let mut value =
        HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| SettingsError::Key)?;
    // The HTTP stack prints a sensitive header as `Sensitive`.
    value.set_sensitive(true);
    Ok(HeaderMap::from_iter([(AUTHORIZATION, value)]))
}

/// Posts `body` and returns the answer of a 2xx status, at most `cap` bytes.
pub(crate) async fn post(
    client: &reqwest::Client,
    url: &Url,
    body: &Value,
    cap: usize,
) -> Result<Bytes, GatewayError> {
    let response = client
        .post(url.clone())
        .header(CONTENT_TYPE, "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|err| broken(&err))?;
    if !response.status().is_success() {
        return Err(refusal(response.status(), response.headers()));
    }
    read_capped(response, cap).await
}

/// The request or its answer did not get through. The error itself names the address.
fn broken(err: &reqwest::Error) -> GatewayError {
    if err.is_timeout() {
        GatewayError::TimedOut
    } else {
        GatewayError::Unreachable
    }
}

fn refusal(status: StatusCode, headers: &HeaderMap) -> GatewayError {
    let code = status.as_u16();
    match code {
        401 | 403 => GatewayError::KeyRefused { status: code },
        408 | 429 | 500..=599 => GatewayError::Unavailable {
            status: code,
            retry_after: retry_after(headers, Timestamp::now_utc()),
        },
        _ => GatewayError::Refused { status: code },
    }
}

/// `Retry-After` in seconds or as an HTTP date, at most [`MAX_RETRY_AFTER`]; a date in the past
/// or anything else counts as not given.
fn retry_after(headers: &HeaderMap, now: Timestamp) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let wait = match value.parse() {
        Ok(seconds) => Duration::from_secs(seconds),
        Err(_) => (http_date(value)? - now).try_into().ok()?,
    };
    Some(wait.min(MAX_RETRY_AFTER))
}

fn http_date(value: &str) -> Option<Timestamp> {
    let format = format_description!(
        "[weekday repr:short], [day] [month repr:short] [year] [hour]:[minute]:[second] GMT"
    );
    PrimitiveDateTime::parse(value, format)
        .ok()
        .map(PrimitiveDateTime::assume_utc)
}

async fn read_capped(response: Response, cap: usize) -> Result<Bytes, GatewayError> {
    let mut body = BytesMut::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|err| broken(&err))?;
        if body.len() + chunk.len() > cap {
            return Err(bad_answer(AnswerProblem::TooLarge, TokenUsage::default()));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}

pub(crate) fn bad_answer(problem: AnswerProblem, usage: TokenUsage) -> GatewayError {
    GatewayError::BadAnswer { problem, usage }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    #[test]
    fn retry_after_is_seconds_or_a_date_and_bounded() {
        let now = datetime!(2026-12-22 12:00:00 UTC);
        let cases = [
            ("7", Some(Duration::from_secs(7))),
            (" 0 ", Some(Duration::ZERO)),
            ("99999999999", Some(MAX_RETRY_AFTER)),
            (
                "Tue, 22 Dec 2026 12:01:30 GMT",
                Some(Duration::from_secs(90)),
            ),
            ("Tue, 22 Dec 2099 12:01:30 GMT", Some(MAX_RETRY_AFTER)),
            ("Tue, 22 Dec 2026 11:59:00 GMT", None),
            ("Fri, 25 Dec 2026 12:00:00 GMT", Some(MAX_RETRY_AFTER)),
            ("-5", None),
            ("soon", None),
            ("", None),
        ];
        for (value, expected) in cases {
            let headers =
                HeaderMap::from_iter([(RETRY_AFTER, HeaderValue::from_str(value).unwrap())]);
            assert_eq!(retry_after(&headers, now), expected, "{value:?}");
        }
        assert_eq!(retry_after(&HeaderMap::new(), now), None);
    }

    #[test]
    fn statuses_say_whose_turn_it_is() {
        let class = |code| refusal(StatusCode::from_u16(code).unwrap(), &HeaderMap::new()).class();
        for (codes, expected) in [
            (&[401, 403][..], "key_refused"),
            (&[408, 429, 500, 502, 503, 504], "unavailable"),
            (&[301, 302, 307, 400, 404, 413, 422], "refused"),
        ] {
            for &code in codes {
                assert_eq!(class(code), expected, "{code}");
            }
        }
    }
}
