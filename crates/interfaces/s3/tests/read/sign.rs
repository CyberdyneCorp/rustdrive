//! AWS Signature Version 4 (header form, signed payload) for the tests.

use std::fmt::Write as _;

use axum::body::Body;
use axum::http::Request;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

pub const REGION: &str = "us-east-1";
const HOST: &str = "s3.test";

/// An access key and its secret.
#[derive(Debug, Clone)]
pub struct Signed {
    pub key: String,
    secret: String,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// S3's URI encoding of one query component: unreserved characters stay, the rest is `%XX`.
pub fn encode(value: &str) -> String {
    value.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
        out
    })
}

/// The canonical query string of `pairs`: encoded and sorted.
fn canonical_query(pairs: &[(&str, &str)]) -> String {
    let mut encoded: Vec<String> = pairs
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect();
    encoded.sort();
    encoded.join("&")
}

/// The `SigV4` date (`YYYYMMDD`) and timestamp (`YYYYMMDDTHHMMSSZ`) of `at`.
fn timestamps(at: time::OffsetDateTime) -> (String, String) {
    let date = format!("{:04}{:02}{:02}", at.year(), u8::from(at.month()), at.day());
    let stamp = format!(
        "{date}T{:02}{:02}{:02}Z",
        at.hour(),
        at.minute(),
        at.second()
    );
    (date, stamp)
}

impl Signed {
    pub fn new(key: &str, secret: &str) -> Self {
        Self {
            key: key.to_owned(),
            secret: secret.to_owned(),
        }
    }

    /// The same key with another secret (a bad signature).
    #[must_use]
    pub fn with_secret(&self, secret: &str) -> Self {
        Self::new(&self.key, secret)
    }

    /// A signed request; `headers` are sent unsigned (`Range`, conditionals).
    pub fn request(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Request<Body> {
        let query = canonical_query(query);
        let (date, stamp) = timestamps(time::OffsetDateTime::now_utc());
        let payload = hex(&Sha256::digest(b""));
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical = format!(
            "{method}\n{path}\n{query}\nhost:{HOST}\nx-amz-content-sha256:{payload}\nx-amz-date:{stamp}\n\n{signed_headers}\n{payload}"
        );
        let scope = format!("{date}/{REGION}/s3/aws4_request");
        let signature = self.signature(&date, &stamp, &canonical);
        let uri = if query.is_empty() {
            path.to_owned()
        } else {
            format!("{path}?{query}")
        };
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", HOST)
            .header("x-amz-date", stamp)
            .header("x-amz-content-sha256", payload)
            .header(
                "authorization",
                format!(
                    "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
                    self.key
                ),
            );
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::empty()).unwrap()
    }
    /// A presigned URL (query-string `SigV4`) for `method` on `path`, signed at `at` and valid
    /// for `expires` seconds, as a request carrying no `Authorization` header.
    pub fn presigned(
        &self,
        method: &str,
        path: &str,
        at: time::OffsetDateTime,
        expires: u64,
    ) -> Request<Body> {
        let (date, stamp) = timestamps(at);
        let scope = format!("{date}/{REGION}/s3/aws4_request");
        let credential = format!("{}/{scope}", self.key);
        let expires = expires.to_string();
        let query = canonical_query(&[
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256"),
            ("X-Amz-Credential", &credential),
            ("X-Amz-Date", &stamp),
            ("X-Amz-Expires", &expires),
            ("X-Amz-SignedHeaders", "host"),
        ]);
        let canonical = format!("{method}\n{path}\n{query}\nhost:{HOST}\n\nhost\nUNSIGNED-PAYLOAD");
        let signature = self.signature(&date, &stamp, &canonical);
        Request::builder()
            .method(method)
            .uri(format!("{path}?{query}&X-Amz-Signature={signature}"))
            .header("host", HOST)
            .body(Body::empty())
            .unwrap()
    }

    /// The `SigV4` signature of the canonical request `canonical`, made at `stamp` on `date`.
    fn signature(&self, date: &str, stamp: &str, canonical: &str) -> String {
        let scope = format!("{date}/{REGION}/s3/aws4_request");
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
            hex(&Sha256::digest(canonical.as_bytes()))
        );
        let mut signing = format!("AWS4{}", self.secret).into_bytes();
        for part in [date, REGION, "s3", "aws4_request"] {
            signing = hmac(&signing, part);
        }
        hex(&hmac(&signing, &to_sign))
    }
}
