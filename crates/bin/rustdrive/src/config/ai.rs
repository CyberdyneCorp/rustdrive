//! `ai.*` (change `ai-metadata-pipeline`, decisions AI2 to AI5 and AI15): the operator's half of
//! turning AI insights on. Off by default; on, startup asks for the gateway, who runs it and,
//! on the worker, the key and the models. An organization's consent is the other half.
//!
//! Timeouts and answer sizes are fixed in the gateway's adapter, which gets its settings from
//! [`AiConfig::gateway_settings`].

use std::path::PathBuf;

use rustdrive_ai_gateway::{DEFAULT_TIMEOUT, GatewaySettings, HttpModelGateway, ModelNames};
use rustdrive_application::insights::AiSettings;
use rustdrive_domain::{AiProvider, AiProviderId, NoticeHash};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use super::mcp::is_http_url;
use super::{Config, ConfigError, redacted};

/// The longest `ai.provider_notice`, in characters: the consent screen shows all of it.
const MAX_NOTICE_CHARS: usize = 4000;

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AiConfig {
    /// Off: nothing is sent, made or shown; stored insights stay until purged.
    pub enabled: bool,
    /// The OpenAI-compatible gateway, with its version path (`https://llm.example.com/v1`).
    pub base_url: Option<String>,
    /// Accepts an `http://` gateway, on a private network only: files travel unencrypted.
    pub allow_http: bool,
    /// The gateway's key, read by the worker role.
    #[serde(serialize_with = "redacted")]
    pub api_key: Option<SecretString>,
    pub api_key_file: Option<PathBuf>,
    /// A short name of who runs the gateway. A change asks every organization for consent again.
    pub provider_id: Option<String>,
    /// Who runs the gateway, where, and what it keeps, as admins read it before they consent. A
    /// change asks every organization for consent again.
    pub provider_notice: Option<String>,
    pub models: AiModelsConfig,
    /// The most bytes of a text that are sent; the rest is cut.
    pub max_text_bytes: u64,
    /// Files an organization may ask for per UTC day.
    pub daily_files_per_tenant: u32,
}

/// `ai.models.*`: the gateway's names of the models.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AiModelsConfig {
    /// Summaries, languages and labels.
    pub chat: Option<String>,
    /// Descriptions of pictures.
    pub vision: Option<String>,
    /// The text in pictures and scanned pages.
    pub ocr: Option<String>,
}

impl Default for AiConfig {
    fn default() -> Self {
        let app = AiSettings::default();
        Self {
            enabled: app.enabled,
            base_url: None,
            allow_http: false,
            api_key: None,
            api_key_file: None,
            provider_id: None,
            provider_notice: None,
            models: AiModelsConfig::default(),
            max_text_bytes: app.max_text_bytes,
            daily_files_per_tenant: app.daily_files_per_tenant,
        }
    }
}

fn is_blank(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim().is_empty())
}

fn is_https(url: &str) -> bool {
    url.starts_with("https://")
}

/// Whether the host part of `url` carries credentials (`https://user:key@host`).
fn has_credentials(url: &str) -> bool {
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = after_scheme.split('/').next().unwrap_or_default();
    host.contains('@')
}

impl AiConfig {
    /// The settings an enabled feature still needs: who receives the files on every node that
    /// reads the database, the key and the models on the worker, which sends them.
    pub fn missing(&self, needs_db: bool, worker: bool) -> Vec<&'static str> {
        let on = self.enabled && needs_db;
        let sends = self.enabled && worker;
        let key = self.api_key.as_ref().map(ExposeSecret::expose_secret);
        let models = &self.models;
        [
            ("ai.base_url", on, self.base_url.as_deref()),
            ("ai.provider_id", on, self.provider_id.as_deref()),
            ("ai.provider_notice", on, self.provider_notice.as_deref()),
            ("ai.api_key", sends, key),
            ("ai.models.chat", sends, models.chat.as_deref()),
            ("ai.models.vision", sends, models.vision.as_deref()),
            ("ai.models.ocr", sends, models.ocr.as_deref()),
        ]
        .into_iter()
        .filter_map(|(key, needed, value)| (needed && is_blank(value)).then_some(key))
        .collect()
    }

    /// The bounds checked at startup, as `(key, value, min, max)`.
    pub fn limits(&self) -> [(&'static str, u64, u64, u64); 2] {
        [
            ("ai.max_text_bytes", self.max_text_bytes, 1000, 1_000_000),
            (
                "ai.daily_files_per_tenant",
                self.daily_files_per_tenant.into(),
                1,
                1_000_000,
            ),
        ]
    }

    /// The provider an organization consents to; `None` until both settings are there and the
    /// ID is valid ([`Config::ensure_ai_settings`] refuses an invalid one).
    fn provider(&self) -> Option<AiProvider> {
        let id = AiProviderId::parse(self.provider_id.as_deref()?).ok()?;
        let notice = NoticeHash::of(self.provider_notice.as_deref()?);
        Some(AiProvider { id, notice })
    }

    pub fn settings(&self) -> AiSettings {
        AiSettings {
            enabled: self.enabled,
            provider: self.provider(),
            notice: self.provider_notice.clone().unwrap_or_default(),
            encrypted_transport: self.base_url.as_deref().is_none_or(is_https),
            max_text_bytes: self.max_text_bytes,
            daily_files_per_tenant: self.daily_files_per_tenant,
            // The binary knows what it embeds (`crate::thumbnails::with_decoder`).
            pictures: false,
        }
    }

    /// What the gateway's adapter needs; `None` while the feature is off or a setting that only
    /// the worker has is missing.
    pub fn gateway_settings(&self) -> Option<GatewaySettings> {
        if !self.enabled {
            return None;
        }
        Some(GatewaySettings {
            base_url: self.base_url.clone()?,
            api_key: self.api_key.clone()?,
            allow_http: self.allow_http,
            models: ModelNames {
                chat: self.models.chat.clone()?,
                vision: self.models.vision.clone()?,
                ocr: self.models.ocr.clone()?,
                // Search by meaning is not there yet.
                embeddings: None,
            },
            timeout: DEFAULT_TIMEOUT,
        })
    }

    /// Whether the adapter takes the settings, where they are complete; sends nothing.
    fn ensure_gateway_starts(&self) -> Result<(), ConfigError> {
        let Some(settings) = self.gateway_settings() else {
            return Ok(());
        };
        HttpModelGateway::new(&settings)
            .map(drop)
            .map_err(|e| ConfigError::Invalid(format!("ai: {e}")))
    }

    /// `ai.base_url`, never quoted in the error: a misplaced key may be in it.
    fn ensure_valid_url(&self) -> Result<(), ConfigError> {
        let Some(url) = self.base_url.as_deref() else {
            return Ok(());
        };
        let problem = if !is_http_url(url) {
            "must be an https:// URL without a query"
        } else if has_credentials(url) {
            "must not contain credentials: the key belongs in ai.api_key_file"
        } else if !is_https(url) && !self.allow_http {
            "must be an https:// URL (ai.allow_http accepts http:// on a private network)"
        } else {
            return Ok(());
        };
        Err(ConfigError::Invalid(format!("ai.base_url {problem}")))
    }

    fn ensure_valid_provider(&self) -> Result<(), ConfigError> {
        if let Some(id) = &self.provider_id {
            AiProviderId::parse(id)
                .map_err(|e| ConfigError::Invalid(format!("ai.provider_id: {e}")))?;
        }
        let notice = self.provider_notice.as_deref().unwrap_or_default();
        if notice.chars().count() > MAX_NOTICE_CHARS {
            return Err(ConfigError::Invalid(format!(
                "ai.provider_notice must be at most {MAX_NOTICE_CHARS} characters"
            )));
        }
        Ok(())
    }

    /// Files would travel unencrypted.
    fn sends_unencrypted(&self) -> bool {
        self.enabled && self.base_url.as_deref().is_some_and(|url| !is_https(url))
    }
}

impl Config {
    /// The bounds, the gateway's URL and the provider; warns about an unencrypted gateway (AI4).
    pub(crate) fn ensure_ai_settings(&self) -> Result<(), ConfigError> {
        for (key, value, min, max) in self.ai.limits() {
            if !(min..=max).contains(&value) {
                return Err(ConfigError::Invalid(format!(
                    "{key} must be between {min} and {max}, not {value}"
                )));
            }
        }
        self.ai.ensure_valid_url()?;
        self.ai.ensure_valid_provider()?;
        self.ai.ensure_gateway_starts()?;
        if self.ai.sends_unencrypted() {
            tracing::warn!(
                "ai.allow_http is set and ai.base_url is http://: files are sent to the model \
                 gateway unencrypted (private networks only)"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::result_large_err, reason = "figment::Jail's closure signature")]
mod tests {
    use figment::Jail;
    use rustdrive_application::insights::AiSettings;
    use rustdrive_domain::NoticeHash;
    use secrecy::ExposeSecret;

    use super::MAX_NOTICE_CHARS;
    use crate::config::Config;

    const KEY: &str = "sk-not-a-real-key";
    const NOTICE: &str = "Run by Example Org in Lisbon. Nothing is stored or logged.";

    /// Every setting an enabled worker needs.
    const COMPLETE: [(&str, &str); 8] = [
        ("ENABLED", "true"),
        ("BASE_URL", "https://llm.example.com/v1"),
        ("API_KEY", KEY),
        ("PROVIDER_ID", "example"),
        ("PROVIDER_NOTICE", NOTICE),
        ("MODELS__CHAT", "chat-v1"),
        ("MODELS__VISION", "vision-v1"),
        ("MODELS__OCR", "ocr-v1"),
    ];

    fn set(jail: &mut Jail, settings: &[(&str, &str)]) {
        for (variable, value) in settings {
            jail.set_env(format!("RUSTDRIVE_AI__{variable}"), value);
        }
    }

    /// The configuration with [`COMPLETE`] and then `changes`.
    fn complete_with(jail: &mut Jail, changes: &[(&str, &str)]) -> Config {
        jail.clear_env();
        set(jail, &COMPLETE);
        set(jail, changes);
        Config::load(None).unwrap()
    }

    #[test]
    fn ai_is_off_by_default_and_needs_nothing() {
        Jail::expect_with(|_| {
            let c = Config::load(None).unwrap();
            assert!(!c.ai.enabled);
            c.ensure_ai_settings().unwrap();
            assert_eq!(c.ai.missing(true, true), [""; 0]);
            assert_eq!(c.app_settings().ai, AiSettings::default());
            assert_eq!(c.ai.max_text_bytes, 200_000);
            assert_eq!(c.ai.daily_files_per_tenant, 500);
            Ok(())
        });
    }

    #[test]
    fn enabling_it_names_every_missing_setting() {
        Jail::expect_with(|jail| {
            jail.set_env("RUSTDRIVE_AI__ENABLED", "true");
            let c = Config::load(None).unwrap();
            let who = ["ai.base_url", "ai.provider_id", "ai.provider_notice"];
            let sends = [
                "ai.api_key",
                "ai.models.chat",
                "ai.models.vision",
                "ai.models.ocr",
            ];
            assert_eq!(c.ai.missing(true, true), [&who[..], &sends[..]].concat());
            assert_eq!(c.ai.missing(true, false), who, "only the worker sends");
            assert_eq!(c.ai.missing(false, false), [""; 0], "a hooks node");
            for (variable, key) in [
                ("PROVIDER_NOTICE", "ai.provider_notice"),
                ("API_KEY", "ai.api_key"),
                ("MODELS__OCR", "ai.models.ocr"),
            ] {
                let c = complete_with(jail, &[(variable, " ")]);
                assert_eq!(c.ai.missing(true, true), [key], "blank is missing");
            }
            let c = complete_with(jail, &[]);
            assert_eq!(c.ai.missing(true, true), [""; 0]);
            Ok(())
        });
    }

    #[test]
    fn the_settings_name_the_provider_and_hash_the_notice() {
        Jail::expect_with(|jail| {
            let c = complete_with(
                jail,
                &[("MAX_TEXT_BYTES", "50000"), ("DAILY_FILES_PER_TENANT", "9")],
            );
            c.ensure_ai_settings().unwrap();
            let s = c.app_settings().ai;
            let provider = s.active_provider().unwrap();
            assert_eq!(provider.id.as_str(), "example");
            assert_eq!(provider.notice, NoticeHash::of(NOTICE));
            assert_eq!(s.notice, NOTICE);
            assert!(s.encrypted_transport);
            assert_eq!((s.max_text_bytes, s.daily_files_per_tenant), (50_000, 9));
            Ok(())
        });
    }

    #[test]
    fn the_gateway_must_be_https_unless_http_is_allowed() {
        Jail::expect_with(|jail| {
            let http = ("BASE_URL", "http://10.0.0.5:4000/v1");
            let c = complete_with(jail, &[http]);
            let err = c.ensure_ai_settings().unwrap_err().to_string();
            assert!(err.contains("ai.allow_http"), "{err}");
            let c = complete_with(jail, &[http, ("ALLOW_HTTP", "true")]);
            c.ensure_ai_settings().unwrap();
            assert!(c.ai.sends_unencrypted());
            assert!(!c.app_settings().ai.encrypted_transport);
            let c = complete_with(jail, &[("ALLOW_HTTP", "true")]);
            assert!(!c.ai.sends_unencrypted(), "allowed, not used");
            Ok(())
        });
    }

    #[test]
    fn an_invalid_url_is_refused_without_quoting_it() {
        Jail::expect_with(|jail| {
            for url in [
                "llm.example.com",
                "ftp://llm.example.com",
                "https://",
                "https://llm.example.com/v1?key=sk-secret",
                "https://user:sk-secret@llm.example.com/v1",
            ] {
                let c = complete_with(jail, &[("BASE_URL", url)]);
                let err = c.ensure_ai_settings().unwrap_err().to_string();
                assert!(err.contains("ai.base_url"), "{err}");
                assert!(!err.contains("sk-secret"), "{err}");
            }
            Ok(())
        });
    }

    #[test]
    fn the_adapter_gets_its_settings_only_where_they_are_complete() {
        Jail::expect_with(|jail| {
            let settings = complete_with(jail, &[]).ai.gateway_settings().unwrap();
            assert_eq!(settings.base_url, "https://llm.example.com/v1");
            assert_eq!(settings.api_key.expose_secret(), KEY);
            assert!(!settings.allow_http);
            assert_eq!(settings.models.chat, "chat-v1");
            assert_eq!(settings.models.vision, "vision-v1");
            assert_eq!(settings.models.ocr, "ocr-v1");
            assert_eq!(settings.models.embeddings, None);

            let off = complete_with(jail, &[("ENABLED", "false")]);
            assert!(off.ai.gateway_settings().is_none(), "off");
            let mut server = complete_with(jail, &[]);
            server.ai.api_key = None;
            assert!(server.ai.gateway_settings().is_none(), "no key");
            server.ensure_ai_settings().unwrap();
            Ok(())
        });
    }

    #[test]
    fn a_key_no_header_can_hold_is_refused_without_quoting_it() {
        Jail::expect_with(|jail| {
            let c = complete_with(jail, &[("API_KEY", "sk-not\nreal")]);
            let err = c.ensure_ai_settings().unwrap_err().to_string();
            assert!(err.contains("key"), "{err}");
            assert!(!err.contains("sk-not"), "{err}");
            Ok(())
        });
    }

    #[test]
    fn values_out_of_bounds_are_refused() {
        Jail::expect_with(|jail| {
            let long = "n".repeat(MAX_NOTICE_CHARS + 1);
            for (variable, value, key) in [
                ("MAX_TEXT_BYTES", "999", "ai.max_text_bytes"),
                ("MAX_TEXT_BYTES", "1000001", "ai.max_text_bytes"),
                ("DAILY_FILES_PER_TENANT", "0", "ai.daily_files_per_tenant"),
                (
                    "DAILY_FILES_PER_TENANT",
                    "1000001",
                    "ai.daily_files_per_tenant",
                ),
                ("PROVIDER_ID", "Example Org", "ai.provider_id"),
                ("PROVIDER_NOTICE", long.as_str(), "ai.provider_notice"),
            ] {
                let c = complete_with(jail, &[(variable, value)]);
                let err = c.ensure_ai_settings().unwrap_err().to_string();
                assert!(err.contains(key), "{err}");
            }
            jail.clear_env();
            jail.set_env("RUSTDRIVE_AI__UNKNOWN", "1");
            assert!(Config::load(None).is_err());
            Ok(())
        });
    }

    #[test]
    fn the_key_comes_from_the_environment_or_a_file_and_is_never_printed() {
        Jail::expect_with(|jail| {
            let c = complete_with(jail, &[]);
            assert!(!format!("{c:?}").contains(KEY));
            let printed = serde_json::to_string(&c).unwrap();
            assert!(!printed.contains(KEY), "{printed}");
            let shown = serde_json::to_value(&c).unwrap();
            assert_eq!(shown["ai"]["api_key"], "[redacted]");

            jail.clear_env();
            jail.create_file("key", "from-a-file\n")?;
            jail.set_env("RUSTDRIVE_AI__API_KEY_FILE", "key");
            let c = Config::load(None).unwrap();
            let key = c.ai.api_key.as_ref().unwrap();
            assert_eq!(key.expose_secret(), "from-a-file");

            let in_file = format!("[ai]\napi_key = \"{KEY}\"\n");
            jail.create_file("rustdrive.toml", &in_file)?;
            let path = std::path::Path::new("rustdrive.toml");
            let err = Config::load(Some(path)).unwrap_err().to_string();
            assert!(err.contains("ai.api_key") && !err.contains(KEY), "{err}");
            Ok(())
        });
    }
}
