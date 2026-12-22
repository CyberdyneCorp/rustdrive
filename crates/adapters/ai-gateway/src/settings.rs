//! What the operator configures, and what is refused before any request.

use std::time::Duration;

use reqwest::Url;
use secrecy::SecretString;

/// The deadline of one request, its answer included (AI4).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_mins(2);

/// The names the gateway knows the models by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelNames {
    /// Describes texts.
    pub chat: String,
    /// Describes pictures.
    pub vision: String,
    /// Reads the text in pictures.
    pub ocr: String,
    /// Embeds texts; needed by search by meaning only.
    pub embeddings: Option<String>,
}

/// One gateway.
#[derive(Clone)]
pub struct GatewaySettings {
    /// The base of the API, usually ending in `/v1`.
    pub base_url: String,
    pub api_key: SecretString,
    /// Accept an `http://` address: files then cross the network unencrypted.
    pub allow_http: bool,
    pub models: ModelNames,
    pub timeout: Duration,
}

/// Neither the address, which may name a private host, nor the key.
impl std::fmt::Debug for GatewaySettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewaySettings")
            .field("allow_http", &self.allow_http)
            .field("models", &self.models)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// Why the settings are refused. Quotes no setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    #[error("the model gateway's address is not an https:// URL")]
    Address,
    #[error(
        "the model gateway's address must not hold a user name, a password, a query or a fragment"
    )]
    AddressParts,
    #[error("the model gateway's address is plain http, which must be allowed explicitly")]
    PlainHttp,
    #[error("the model gateway's key is empty or has characters a header cannot hold")]
    Key,
    #[error("the model gateway's HTTP client cannot start")]
    Client,
}

/// The address of `path` below the configured base.
pub(crate) fn endpoint(settings: &GatewaySettings, path: &str) -> Result<Url, SettingsError> {
    let base = Url::parse(&settings.base_url).map_err(|_| SettingsError::Address)?;
    match base.scheme() {
        "https" => {}
        "http" if settings.allow_http => {}
        "http" => return Err(SettingsError::PlainHttp),
        _ => return Err(SettingsError::Address),
    }
    let credentials = !base.username().is_empty() || base.password().is_some();
    if credentials || base.query().is_some() || base.fragment().is_some() {
        return Err(SettingsError::AddressParts);
    }
    let base = base.as_str().trim_end_matches('/');
    Url::parse(&format!("{base}/{path}")).map_err(|_| SettingsError::Address)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(base_url: &str, allow_http: bool) -> GatewaySettings {
        GatewaySettings {
            base_url: base_url.to_owned(),
            api_key: "sk-secret".into(),
            allow_http,
            models: ModelNames {
                chat: "chat".into(),
                vision: "vision".into(),
                ocr: "ocr".into(),
                embeddings: None,
            },
            timeout: DEFAULT_TIMEOUT,
        }
    }

    #[test]
    fn which_addresses_are_accepted() {
        let ok = Ok("https://models.example/v1/chat");
        let cases = [
            ("https://models.example/v1", false, ok),
            ("https://models.example/v1/", false, ok),
            ("HTTPS://models.example/v1", false, ok),
            (
                "http://models.example/v1",
                false,
                Err(SettingsError::PlainHttp),
            ),
            (
                "http://127.0.0.1:4000",
                true,
                Ok("http://127.0.0.1:4000/chat"),
            ),
            ("ftp://models.example", true, Err(SettingsError::Address)),
            ("models.example/v1", true, Err(SettingsError::Address)),
            ("", true, Err(SettingsError::Address)),
            (
                "https://user:pass@models.example",
                false,
                Err(SettingsError::AddressParts),
            ),
            (
                "https://models.example/v1?key=1",
                false,
                Err(SettingsError::AddressParts),
            ),
            (
                "https://models.example/v1#a",
                false,
                Err(SettingsError::AddressParts),
            ),
        ];
        for (base, allow_http, expected) in cases {
            let url = endpoint(&settings(base, allow_http), "chat");
            assert_eq!(
                url.as_ref().map(Url::as_str),
                expected.as_ref().copied(),
                "{base}"
            );
        }
    }

    #[test]
    fn debug_output_shows_neither_address_nor_key() {
        let shown = format!("{:?}", settings("https://models.example/v1", false));
        assert!(
            !shown.contains("models.example") && !shown.contains("sk-secret"),
            "{shown}"
        );
    }
}
