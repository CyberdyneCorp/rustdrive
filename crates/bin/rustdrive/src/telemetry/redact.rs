//! The redaction deny list (decision S13), applied to log fields, exported span attributes and
//! events, and Sentry events alike.
//!
//! - A field whose name has a segment (split on anything but letters and digits) from
//!   [`DENIED_NAMES`], or its plural, is blanked whatever its value: `authorization`,
//!   `link_password`, `object_key`, `access_tokens`.
//! - Any other text has each word that looks like a credential replaced: the word after
//!   `Bearer` or `Basic`, the value after `signature=`, `X-Amz-Signature=` or
//!   `X-Amz-Credential=` (presigned URLs), a JSON Web Token (`eyJ…` in three dot-separated
//!   parts) and an S3 secret or app password (40 or 32 upper-case base32 characters,
//!   `CredentialSecret`).
//!
//! Request bodies never reach a span or a log: no code records them.

use std::borrow::Cow;

/// What a blanked value becomes.
pub const REDACTED: &str = "[redacted]";

/// Field name segments whose values are never recorded.
pub const DENIED_NAMES: [&str; 12] = [
    "authorization",
    "cookie",
    "secret",
    "token",
    "password",
    "passphrase",
    "credential",
    "dek",
    "key",
    "signature",
    "presigned",
    "dsn",
];

/// Authorization schemes whose next word is the credential.
const SCHEMES: [&str; 2] = ["bearer", "basic"];

/// Query parameters (lower case) whose value, after `=`, is a credential.
const SECRET_PARAMETERS: [&str; 3] = ["signature", "x-amz-signature", "x-amz-credential"];

/// Whether a field called `name` holds a secret by name alone.
pub fn is_denied_name(name: &str) -> bool {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .map(str::to_ascii_lowercase)
        .any(|segment| {
            let singular = segment.strip_suffix('s').unwrap_or(&segment);
            DENIED_NAMES.contains(&segment.as_str()) || DENIED_NAMES.contains(&singular)
        })
}

/// The value to record for field `name`.
pub fn field<'a>(name: &str, value: &'a str) -> Cow<'a, str> {
    if is_denied_name(name) {
        Cow::Borrowed(REDACTED)
    } else {
        text(value)
    }
}

/// `value` with every credential-looking word replaced by [`REDACTED`].
pub fn text(value: &str) -> Cow<'_, str> {
    let words: Vec<(usize, &str)> = words(value).collect();
    let mut out = String::new();
    let mut copied = 0;
    for (i, &(start, word)) in words.iter().enumerate() {
        let after_marker = i > 0 && follows_marker(value, words[i - 1], start);
        if after_marker || looks_like_credential(word) {
            out.push_str(&value[copied..start]);
            out.push_str(REDACTED);
            copied = start + word.len();
        }
    }
    if copied == 0 {
        return Cow::Borrowed(value);
    }
    out.push_str(&value[copied..]);
    Cow::Owned(out)
}

/// Runs of token characters (`A-Z a-z 0-9 - . _ ~ + /`, without trailing dots) with their byte
/// offsets. `=` splits,
/// so `key=value` is two words (base64 padding after a bearer token is left in place).
fn words(value: &str) -> impl Iterator<Item = (usize, &str)> {
    let is_token = |c: char| c.is_ascii_alphanumeric() || "-._~+/".contains(c);
    value
        .split(move |c: char| !is_token(c))
        // A sentence's full stop is not part of the word.
        .map(|word| word.trim_end_matches('.'))
        .filter(|word| !word.is_empty())
        .map(move |word| (word.as_ptr() as usize - value.as_ptr() as usize, word))
}

/// Whether the word starting at `start` is the credential `previous` announces: the word
/// after an authorization scheme, or the value of a secret query parameter.
fn follows_marker(value: &str, (previous_start, previous): (usize, &str), start: usize) -> bool {
    let lower = previous.to_ascii_lowercase();
    let separator = &value[previous_start + previous.len()..start];
    SCHEMES.contains(&lower.as_str())
        || (separator == "=" && SECRET_PARAMETERS.contains(&lower.as_str()))
}

fn looks_like_credential(word: &str) -> bool {
    is_jwt(word) || is_credential_secret(word)
}

/// `eyJ` (a base64url JSON object) and three base64url parts of some length.
fn is_jwt(word: &str) -> bool {
    let parts: Vec<&str> = word.split('.').collect();
    word.starts_with("eyJ")
        && parts.len() == 3
        && parts.iter().take(2).all(|p| p.len() >= 10)
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// An S3 secret access key (40) or an app password (32): upper-case RFC 4648 base32.
fn is_credential_secret(word: &str) -> bool {
    matches!(word.len(), 32 | 40)
        && word
            .bytes()
            .all(|b| b.is_ascii_uppercase() || (b'2'..=b'7').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denied_names_are_matched_by_segment_and_plural() {
        for name in [
            "authorization",
            "Cookie",
            "client_secret",
            "access_tokens",
            "link_password",
            "wrapped_dek",
            "object_key",
            "signature",
            "presigned_url",
            "http.request.header.authorization",
            "sentry_dsn",
            "credentials",
            "key_passphrase",
        ] {
            assert!(is_denied_name(name), "{name}");
        }
        for name in [
            "message",
            "request_id",
            "tenant_id",
            "monkey",
            "tokenizer",
            "keyword",
        ] {
            assert!(!is_denied_name(name), "{name}");
        }
    }

    #[test]
    fn credentials_in_text_are_replaced() {
        let jwt = "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJhbGljZSJ9.c2lnbmF0dXJl";
        let s3 = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567ABCDEFGH";
        let app = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let line = format!("got Bearer abc.def-123 then {jwt}, s3 {s3} and app={app}.");
        assert_eq!(
            text(&line),
            "got Bearer [redacted] then [redacted], s3 [redacted] and app=[redacted]."
        );
        let plain = "request failed: 0af7651916cd43dd8448eb211c80319c RDKABCDEFGHIJKLMNOPQ";
        assert!(matches!(text(plain), Cow::Borrowed(_)));
    }

    #[test]
    fn basic_credentials_and_presigned_url_signatures_are_replaced() {
        assert_eq!(
            text("Authorization: Basic dXNlcjpwYXNz=="),
            "Authorization: Basic [redacted]=="
        );
        let url = "/b/o?X-Amz-Credential=AKID/20261209/us-east-1/s3/aws4_request\
                   &X-Amz-Date=20261209T000000Z&X-Amz-Signature=5a5ecf23529ccf93&signature=abc";
        assert_eq!(
            text(url),
            "/b/o?X-Amz-Credential=[redacted]\
             &X-Amz-Date=20261209T000000Z&X-Amz-Signature=[redacted]&signature=[redacted]"
        );
        let prose = "signature verified for basic";
        assert!(matches!(text(prose), Cow::Borrowed(_)), "{prose}");
    }

    #[test]
    fn a_field_is_blanked_by_name_or_cleaned_by_value() {
        assert_eq!(field("token", "abc"), REDACTED);
        assert_eq!(
            field("error", "Bearer xyz rejected"),
            "Bearer [redacted] rejected"
        );
        assert_eq!(field("path", "/v1/files"), "/v1/files");
    }
}
