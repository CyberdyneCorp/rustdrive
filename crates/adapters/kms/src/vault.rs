//! `vault-transit`: the transit secrets engine of `HashiCorp` Vault or `OpenBao`.
//!
//! - wrap / unwrap: `POST <mount>/encrypt/<key>` and `<mount>/decrypt/<key>` of the key bytes.
//!   The wrapped form is Vault's ciphertext string (`vault:v<N>:...`) as UTF-8 bytes, so a key
//!   rotated in Vault still unwraps older values.
//! - random: `POST <mount>/random/<len>`.
//! - sign / `public_key`: a transit key of type `ed25519`, signing the raw message. Both are
//!   pinned to key version [`SIGNING_KEY_VERSION`], so a rotation of the signing key in Vault
//!   never changes the public key that verifies earlier signatures.
//!
//! The adapter never creates mounts or keys: operators provision them (see
//! `docs/operations.md`). The token travels only in the `X-Vault-Token` header, marked
//! sensitive, and never appears in `Debug` output or errors. Redirects are never followed:
//! reqwest strips only the standard credential headers on a cross-host redirect, so following
//! one would forward the token, and on 307/308 the plaintext body, to another host.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use reqwest::header::HeaderValue;
use reqwest::{Method, StatusCode};
use rustdrive_application::AppError;
use rustdrive_application::ports::Kms;
use rustdrive_application::ports::kms::{KeyMaterial, KmsKeyId};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use zeroize::{Zeroize as _, Zeroizing};

use crate::error::{SetupError, integrity, unavailable};

const TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The transit key version that signs and whose public key verifies. Audit checkpoints carry
/// no key version, so signing with the latest version would orphan every earlier signature
/// after a rotation.
pub const SIGNING_KEY_VERSION: u64 = 1;

/// Where the transit engine lives and how to authenticate to it.
#[derive(Debug, Clone)]
pub struct VaultSettings {
    /// Vault address, e.g. `https://vault.internal:8200`.
    pub addr: String,
    /// Mount path of the transit engine, e.g. `transit`.
    pub mount: String,
    pub token: SecretString,
}

/// A [`Kms`] backed by Vault Transit.
pub struct VaultTransitKms {
    http: reqwest::Client,
    base: String,
    token: HeaderValue,
}

impl fmt::Debug for VaultTransitKms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultTransitKms")
            .field("base", &self.base)
            .field("token", &"<redacted>")
            .finish_non_exhaustive()
    }
}

/// A failed transit call, before it becomes an `AppError`. Never holds a response body.
#[derive(Debug, thiserror::Error)]
enum CallError {
    #[error("vault transit {op}: {source}")]
    Transport {
        op: &'static str,
        source: reqwest::Error,
    },
    #[error("vault transit {op}: HTTP {status}")]
    Status {
        op: &'static str,
        status: StatusCode,
    },
    /// Vault answered 400 because the named key does not exist: a configuration fault, not
    /// tampered ciphertext.
    #[error("vault transit {op}: key not found")]
    KeyNotFound { op: &'static str },
    #[error("vault transit {op}: unexpected response")]
    Response { op: &'static str },
}

impl CallError {
    fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Status { status, .. } => Some(*status),
            _ => None,
        }
    }
}

impl From<CallError> for AppError {
    fn from(err: CallError) -> Self {
        let transient = match &err {
            CallError::Transport { .. } => true,
            CallError::Status { status, .. } => {
                status.is_server_error() || *status == StatusCode::TOO_MANY_REQUESTS
            }
            CallError::KeyNotFound { .. } | CallError::Response { .. } => false,
        };
        if transient {
            unavailable(err)
        } else {
            AppError::internal(err)
        }
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

/// Vault's error body: `{"errors": ["..."]}`.
#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    errors: Vec<String>,
}

impl ErrorBody {
    fn names_a_missing_key(&self) -> bool {
        self.errors.iter().any(|e| e.contains("key not found"))
    }
}

#[derive(Deserialize)]
struct Ciphertext {
    ciphertext: String,
}

#[derive(Deserialize)]
struct Plaintext {
    plaintext: String,
}

#[derive(Deserialize)]
struct RandomBytes {
    random_bytes: String,
}

#[derive(Deserialize)]
struct SignatureData {
    signature: String,
}

#[derive(Deserialize)]
struct KeyInfo {
    keys: serde_json::Map<String, Value>,
}

impl VaultTransitKms {
    pub fn new(settings: &VaultSettings) -> Result<Self, SetupError> {
        let mut token = HeaderValue::from_str(settings.token.expose_secret()).map_err(|_| {
            SetupError::Client("the Vault token is not a valid header value".into())
        })?;
        token.set_sensitive(true);
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| SetupError::Client(e.to_string()))?;
        let addr = settings.addr.trim_end_matches('/');
        let mount = settings.mount.trim_matches('/');
        Ok(Self {
            http,
            base: format!("{addr}/v1/{mount}"),
            token,
        })
    }

    async fn call<T: DeserializeOwned>(
        &self,
        op: &'static str,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<T, CallError> {
        let mut request = self
            .http
            .request(method, format!("{}/{path}", self.base))
            .header("X-Vault-Token", self.token.clone());
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .map_err(|source| CallError::Transport { op, source })?;
        let status = response.status();
        if status == StatusCode::BAD_REQUEST {
            // Read only to classify; the body never goes into an error or a log.
            let body: Option<ErrorBody> = response.json().await.ok();
            if body.is_some_and(|b| b.names_a_missing_key()) {
                return Err(CallError::KeyNotFound { op });
            }
            return Err(CallError::Status { op, status });
        }
        if !status.is_success() {
            return Err(CallError::Status { op, status });
        }
        let envelope: Envelope<T> = response
            .json()
            .await
            .map_err(|_| CallError::Response { op })?;
        Ok(envelope.data)
    }

    async fn post<T: DeserializeOwned>(
        &self,
        op: &'static str,
        path: &str,
        body: &Value,
    ) -> Result<T, CallError> {
        self.call(op, Method::POST, path, Some(body)).await
    }
}

/// Key names go into URL paths: allow only what Vault key names normally use.
fn key_name(key: &KmsKeyId) -> Result<&str, AppError> {
    let name = key.0.as_str();
    let valid = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && name != "."
        && name != "..";
    if valid {
        Ok(name)
    } else {
        Err(AppError::internal("invalid KMS key name"))
    }
}

fn decode(op: &'static str, text: &str) -> Result<Vec<u8>, CallError> {
    B64.decode(text).map_err(|_| CallError::Response { op })
}

#[async_trait]
impl Kms for VaultTransitKms {
    async fn wrap(&self, key: &KmsKeyId, plaintext: &KeyMaterial) -> Result<Vec<u8>, AppError> {
        let path = format!("encrypt/{}", key_name(key)?);
        let encoded = Zeroizing::new(B64.encode(plaintext.expose()));
        let body = json!({ "plaintext": encoded.as_str() });
        let data: Ciphertext = self.post("encrypt", &path, &body).await?;
        Ok(data.ciphertext.into_bytes())
    }

    async fn unwrap(&self, key: &KmsKeyId, wrapped: &[u8]) -> Result<KeyMaterial, AppError> {
        let path = format!("decrypt/{}", key_name(key)?);
        let ciphertext = std::str::from_utf8(wrapped).map_err(|_| integrity())?;
        if !ciphertext.starts_with("vault:") {
            return Err(integrity());
        }
        let body = json!({ "ciphertext": ciphertext });
        let result: Result<Plaintext, _> = self.post("decrypt", &path, &body).await;
        let mut data = match result {
            Ok(data) => data,
            // Vault answers 400 for altered, truncated or foreign ciphertext.
            Err(e) if e.status() == Some(StatusCode::BAD_REQUEST) => return Err(integrity()),
            Err(e) => return Err(e.into()),
        };
        let plain = decode("decrypt", &data.plaintext);
        data.plaintext.zeroize();
        Ok(KeyMaterial::new(plain?))
    }

    async fn random(&self, len: usize) -> Result<KeyMaterial, AppError> {
        let body = json!({ "format": "base64" });
        let mut data: RandomBytes = self.post("random", &format!("random/{len}"), &body).await?;
        let bytes = decode("random", &data.random_bytes);
        data.random_bytes.zeroize();
        let bytes = bytes?;
        if bytes.len() != len {
            return Err(CallError::Response { op: "random" }.into());
        }
        Ok(KeyMaterial::new(bytes))
    }

    async fn sign(&self, key: &KmsKeyId, message: &[u8]) -> Result<Vec<u8>, AppError> {
        let path = format!("sign/{}", key_name(key)?);
        let body = json!({ "input": B64.encode(message), "key_version": SIGNING_KEY_VERSION });
        let data: SignatureData = self.post("sign", &path, &body).await?;
        // `vault:v<N>:<base64>`
        let encoded = data.signature.rsplit(':').next().unwrap_or_default();
        let signature = decode("sign", encoded)?;
        if signature.len() != 64 {
            return Err(CallError::Response { op: "sign" }.into());
        }
        Ok(signature)
    }

    async fn public_key(&self, key: &KmsKeyId) -> Result<Vec<u8>, AppError> {
        let path = format!("keys/{}", key_name(key)?);
        let info: KeyInfo = self.call("read key", Method::GET, &path, None).await?;
        let not_ed25519 = || AppError::internal(format!("KMS key {} is not an Ed25519 key", key.0));
        let encoded = info
            .keys
            .get(&SIGNING_KEY_VERSION.to_string())
            .and_then(|version| version.get("public_key"))
            .and_then(Value::as_str)
            .ok_or_else(not_ed25519)?;
        let public = decode("read key", encoded)?;
        if public.len() == 32 {
            Ok(public)
        } else {
            Err(not_ed25519())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    use rustdrive_application::ErrorCode;

    use super::*;

    fn kms(addr: &str) -> VaultTransitKms {
        VaultTransitKms::new(&VaultSettings {
            addr: addr.into(),
            mount: "/transit/".into(),
            token: SecretString::from("s.super-secret-token".to_owned()),
        })
        .unwrap()
    }

    #[test]
    fn debug_hides_the_token() {
        let text = format!("{:?}", kms("http://127.0.0.1:1/"));
        assert!(!text.contains("super-secret"), "{text}");
        assert!(text.contains("http://127.0.0.1:1/v1/transit"), "{text}");
    }

    #[test]
    fn rejects_a_token_that_is_not_a_header_value() {
        let err = VaultTransitKms::new(&VaultSettings {
            addr: "http://127.0.0.1:1".into(),
            mount: "transit".into(),
            token: SecretString::from("bad\ntoken".to_owned()),
        })
        .unwrap_err();
        assert!(!err.to_string().contains("bad"), "{err}");
    }

    #[test]
    fn key_names_cannot_escape_the_mount() {
        for bad in ["", ".", "..", "../sys/mounts", "a/b", "a?b", "a b"] {
            assert!(key_name(&KmsKeyId(bad.into())).is_err(), "{bad}");
        }
        for good in ["rustdrive-master", "audit_v2", "k.1"] {
            assert!(key_name(&KmsKeyId(good.into())).is_ok(), "{good}");
        }
    }

    #[tokio::test]
    async fn an_unreachable_vault_is_unavailable_and_the_error_hides_the_token() {
        // Port 1 is never listening; the connection is refused at once.
        let err = kms("http://127.0.0.1:1").random(32).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
        let text = format!("{err:?} {err}");
        assert!(!text.contains("super-secret"), "{text}");
    }

    /// Answers one request on `listener` with `status` and `extra` headers and `body`.
    fn answer_once(listener: TcpListener, status: &'static str, extra: String, body: &'static str) {
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
            }
            let response = format!(
                "HTTP/1.1 {status}\r\n{extra}content-type: application/json\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
    }

    #[tokio::test]
    async fn never_follows_a_redirect_with_the_token_or_the_plaintext() {
        let elsewhere = TcpListener::bind("127.0.0.1:0").unwrap();
        elsewhere.set_nonblocking(true).unwrap();
        let target = elsewhere.local_addr().unwrap();
        let vault = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = vault.local_addr().unwrap();
        let location = format!("location: http://{target}/v1/transit/encrypt/k\r\n");
        answer_once(vault, "307 Temporary Redirect", location, "");

        let key = KmsKeyId("k".into());
        let err = kms(&format!("http://{addr}"))
            .wrap(&key, &KeyMaterial::new(vec![7; 32]))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Internal, "{err}");
        // A followed redirect would have connected to the other listener by now.
        let followed = elsewhere.accept();
        assert!(
            matches!(&followed, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "the redirect was followed"
        );
    }

    #[tokio::test]
    async fn a_missing_key_on_decrypt_is_internal_not_integrity() {
        let vault = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = vault.local_addr().unwrap();
        let body = r#"{"errors":["encryption key not found"]}"#;
        answer_once(vault, "400 Bad Request", String::new(), body);
        let err = kms(&format!("http://{addr}"))
            .unwrap(&KmsKeyId("absent".into()), b"vault:v1:AAAA")
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Internal, "{err}");
    }

    #[tokio::test]
    async fn other_decrypt_rejections_are_integrity() {
        let vault = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = vault.local_addr().unwrap();
        let body = r#"{"errors":["cipher: message authentication failed"]}"#;
        answer_once(vault, "400 Bad Request", String::new(), body);
        let err = kms(&format!("http://{addr}"))
            .unwrap(&KmsKeyId("k".into()), b"vault:v1:AAAA")
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Integrity, "{err}");
    }

    #[tokio::test]
    async fn non_vault_ciphertext_fails_integrity_without_a_call() {
        let kms = kms("http://127.0.0.1:1");
        let key = KmsKeyId("k".into());
        for wrapped in [&b"\xff\xfe"[..], b"plain:v1:abc", b""] {
            let err = kms.unwrap(&key, wrapped).await.unwrap_err();
            assert_eq!(err.code(), ErrorCode::Integrity);
        }
    }
}
