//! Layered configuration: defaults, then an optional TOML file, then `RUSTDRIVE_*` environment
//! variables (`__` separates sections, e.g. `RUSTDRIVE_API__LISTEN`).
//!
//! Secrets come only from the environment or from files named by `*_file` settings, never from the
//! TOML file itself and never from command-line arguments.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use figment::Figment;
use figment::providers::{Env, Format, Toml};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};

use crate::roles::{Role, RoleSet};

/// Settings that hold secrets. They may not appear in the TOML file.
const SECRET_KEYS: &[&str] = &["database.url", "blob.secret_access_key"];

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub api: ApiConfig,
    pub database: DatabaseConfig,
    pub blob: BlobConfig,
    pub identity: IdentityConfig,
    pub shutdown: ShutdownConfig,
    pub log: LogConfig,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ApiConfig {
    pub listen: SocketAddr,
    /// Upper bound for one readiness probe, in milliseconds.
    pub probe_timeout_ms: u64,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 8080)),
            probe_timeout_ms: 2000,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct DatabaseConfig {
    #[serde(serialize_with = "redacted")]
    pub url: Option<SecretString>,
    pub url_file: Option<PathBuf>,
    pub max_connections: u32,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: None,
            url_file: None,
            max_connections: 10,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct BlobConfig {
    pub endpoint: Option<String>,
    pub region: String,
    pub bucket: String,
    pub access_key_id: Option<String>,
    #[serde(serialize_with = "redacted")]
    pub secret_access_key: Option<SecretString>,
    pub secret_access_key_file: Option<PathBuf>,
    pub force_path_style: bool,
    pub allow_http: bool,
}

impl Default for BlobConfig {
    fn default() -> Self {
        Self {
            endpoint: None,
            region: "us-east-1".into(),
            bucket: "rustdrive".into(),
            access_key_id: None,
            secret_access_key: None,
            secret_access_key_file: None,
            force_path_style: true,
            allow_http: false,
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct IdentityConfig {
    /// OpenID issuer URL of Pyloros.
    pub issuer: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShutdownConfig {
    /// After a stop signal, keep serving while `/readyz` answers 503, so load balancers stop
    /// routing here before the listener closes.
    pub readiness_grace_seconds: u64,
    /// Then wait at most this long for in-flight requests.
    pub drain_seconds: u64,
}

impl Default for ShutdownConfig {
    fn default() -> Self {
        Self {
            readiness_grace_seconds: 5,
            drain_seconds: 30,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    #[default]
    Json,
    Pretty,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogConfig {
    pub format: LogFormat,
    /// `tracing` filter directive, e.g. `info` or `rustdrive=debug,info`.
    pub level: String,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            format: LogFormat::Json,
            level: "info".into(),
        }
    }
}

#[allow(clippy::ref_option, reason = "serde's serialize_with passes &T")]
fn redacted<S: Serializer>(value: &Option<SecretString>, s: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(_) => s.serialize_str("[redacted]"),
        None => s.serialize_none(),
    }
}

/// Configuration errors. Messages name settings, never their values.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("invalid configuration: {0}")]
    Invalid(String),
    #[error(
        "{key} holds a secret and may not be set in the config file; use RUSTDRIVE_{env} or {key}_file"
    )]
    SecretInFile { key: &'static str, env: String },
    #[error("cannot read {key}_file: {reason}")]
    SecretFile { key: &'static str, reason: String },
    #[error("missing required settings for the selected roles: {}", .0.join(", "))]
    Missing(Vec<&'static str>),
}

impl Config {
    /// Loads defaults, then `file` (if given), then the environment.
    pub fn load(file: Option<&Path>) -> Result<Self, ConfigError> {
        // Only `RUSTDRIVE_<SECTION>__<KEY>` names are settings. Other `RUSTDRIVE_*` variables
        // (`RUSTDRIVE_CONFIG`, test fixtures) are not, and must not fail as unknown settings.
        let env = Env::prefixed("RUSTDRIVE_")
            .filter(|key| key.as_str().contains("__"))
            .split("__");
        let mut figment = Figment::new();
        if let Some(path) = file {
            let from_file = Figment::from(Toml::file_exact(path));
            for key in SECRET_KEYS {
                if from_file.contains(key) {
                    let env = key.replace('.', "__").to_uppercase();
                    return Err(ConfigError::SecretInFile { key, env });
                }
            }
            figment = figment.merge(Toml::file_exact(path));
        }
        let mut config: Self = figment
            .merge(env)
            .extract()
            .map_err(|e| ConfigError::Invalid(describe(&e)))?;
        config.resolve_secret_files()?;
        Ok(config)
    }

    fn resolve_secret_files(&mut self) -> Result<(), ConfigError> {
        if self.database.url.is_none()
            && let Some(path) = &self.database.url_file
        {
            self.database.url = Some(read_secret("database.url", path)?);
        }
        if self.blob.secret_access_key.is_none()
            && let Some(path) = &self.blob.secret_access_key_file
        {
            self.blob.secret_access_key = Some(read_secret("blob.secret_access_key", path)?);
        }
        Ok(())
    }

    /// Checks that every setting the selected roles need is present.
    pub fn validate_for(&self, roles: &RoleSet) -> Result<(), ConfigError> {
        let mut missing = Vec::new();
        let needs_db = roles.contains(Role::Api) || roles.contains(Role::Worker);
        if needs_db && self.database.url.is_none() {
            missing.push("database.url");
        }
        if roles.contains(Role::Api) {
            if self.blob.endpoint.is_none() {
                missing.push("blob.endpoint");
            }
            if self.blob.access_key_id.is_none() {
                missing.push("blob.access_key_id");
            }
            if self.blob.secret_access_key.is_none() {
                missing.push("blob.secret_access_key");
            }
            if self.identity.issuer.is_none() {
                missing.push("identity.issuer");
            }
        }
        if missing.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::Missing(missing))
        }
    }

    pub fn database_url(&self) -> Option<&str> {
        self.database.url.as_ref().map(ExposeSecret::expose_secret)
    }
}

fn read_secret(key: &'static str, path: &Path) -> Result<SecretString, ConfigError> {
    std::fs::read_to_string(path)
        .map(|s| SecretString::from(s.trim_end_matches(['\n', '\r']).to_owned()))
        .map_err(|e| ConfigError::SecretFile {
            key,
            reason: e.kind().to_string(),
        })
}

/// Figment errors can quote values; keep only the path and kind.
fn describe(err: &figment::Error) -> String {
    let path = err.path.join(".");
    let kind = match &err.kind {
        // `actual` quotes the value, which may be a misplaced secret: name only the expected type.
        figment::error::Kind::InvalidType(_, expected)
        | figment::error::Kind::InvalidValue(_, expected) => format!("expected {expected}"),
        figment::error::Kind::UnknownField(field, _) => format!("unknown setting `{field}`"),
        other => other.to_string(),
    };
    if path.is_empty() {
        kind
    } else {
        format!("{path}: {kind}")
    }
}

/// Every setting key, dotted, as documented in `docs/operations.md`.
#[cfg(test)]
fn documented_keys() -> Vec<String> {
    let value = serde_json::to_value(Config::default()).unwrap_or_default();
    let mut keys = Vec::new();
    flatten("", &value, &mut keys);
    keys
}

#[cfg(test)]
fn flatten(prefix: &str, value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                let key = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten(&key, v, out);
            }
        }
        _ => out.push(prefix.to_owned()),
    }
}

#[cfg(test)]
#[allow(clippy::result_large_err, reason = "figment::Jail's closure signature")]
mod tests {
    use super::*;
    use figment::Jail;

    /// Runs `f` with an isolated environment and working directory.
    fn jailed(f: impl FnOnce(&mut Jail) -> figment::error::Result<()>) {
        Jail::expect_with(f);
    }

    #[test]
    fn defaults_apply_without_file_or_env() {
        jailed(|_| {
            let c = Config::load(None).unwrap();
            assert_eq!(c.api.listen.port(), 8080);
            assert_eq!(c.shutdown.drain_seconds, 30);
            Ok(())
        });
    }

    #[test]
    fn environment_overrides_file() {
        jailed(|jail| {
            jail.create_file("rd.toml", "[api]\nlisten = \"127.0.0.1:8080\"\n")?;
            let c = Config::load(Some(Path::new("rd.toml"))).unwrap();
            assert_eq!(c.api.listen.port(), 8080);
            jail.set_env("RUSTDRIVE_API__LISTEN", "127.0.0.1:9090");
            let c = Config::load(Some(Path::new("rd.toml"))).unwrap();
            assert_eq!(c.api.listen.port(), 9090);
            Ok(())
        });
    }

    // Regression: RUSTDRIVE_CONFIG (the CLI's own flag) and other non-setting RUSTDRIVE_*
    // variables were parsed as unknown settings and stopped the process.
    #[test]
    fn non_setting_variables_are_ignored() {
        jailed(|jail| {
            jail.set_env("RUSTDRIVE_CONFIG", "/etc/rustdrive.toml");
            jail.set_env("RUSTDRIVE_TEST_DATABASE_URL", "postgres://x");
            let c = Config::load(None).unwrap();
            assert_eq!(c.api.listen.port(), 8080);
            jail.set_env("RUSTDRIVE_APII__LISTEN", "127.0.0.1:1");
            let err = Config::load(None).unwrap_err().to_string();
            assert!(
                err.contains("apii"),
                "typo in a section name must still fail: {err}"
            );
            Ok(())
        });
    }

    #[test]
    fn secret_from_environment_is_accepted() {
        jailed(|jail| {
            jail.set_env("RUSTDRIVE_DATABASE__URL", "postgres://u:p@h/db");
            let c = Config::load(None).unwrap();
            assert_eq!(c.database_url(), Some("postgres://u:p@h/db"));
            Ok(())
        });
    }

    #[test]
    fn secret_in_file_is_rejected_without_printing_it() {
        jailed(|jail| {
            jail.create_file(
                "rd.toml",
                "[database]\nurl = \"postgres://u:hunter2@h/db\"\n",
            )?;
            let err = Config::load(Some(Path::new("rd.toml")))
                .unwrap_err()
                .to_string();
            assert!(err.contains("database.url"), "{err}");
            assert!(err.contains("RUSTDRIVE_DATABASE__URL"), "{err}");
            assert!(!err.contains("hunter2"), "{err}");
            Ok(())
        });
    }

    #[test]
    fn secret_file_is_read_and_trimmed() {
        jailed(|jail| {
            jail.create_file("db-url", "postgres://u:p@h/db\n")?;
            jail.create_file("rd.toml", "[database]\nurl_file = \"db-url\"\n")?;
            let c = Config::load(Some(Path::new("rd.toml"))).unwrap();
            assert_eq!(c.database_url(), Some("postgres://u:p@h/db"));
            Ok(())
        });
    }

    #[test]
    fn unknown_setting_is_rejected() {
        jailed(|jail| {
            jail.create_file("rd.toml", "[api]\nlistne = \"127.0.0.1:1\"\n")?;
            let err = Config::load(Some(Path::new("rd.toml")))
                .unwrap_err()
                .to_string();
            assert!(err.contains("listne"), "{err}");
            Ok(())
        });
    }

    #[test]
    fn invalid_value_error_does_not_echo_it() {
        jailed(|jail| {
            jail.set_env("RUSTDRIVE_DATABASE__MAX_CONNECTIONS", "not-a-number-s3cr3t");
            let err = Config::load(None).unwrap_err().to_string();
            assert!(err.contains("database.max_connections"), "{err}");
            assert!(!err.contains("s3cr3t"), "{err}");
            Ok(())
        });
    }

    #[test]
    fn missing_settings_are_named() {
        let c = Config::default();
        let roles: RoleSet = "api,worker".parse().unwrap();
        let err = c.validate_for(&roles).unwrap_err().to_string();
        for key in ["database.url", "blob.endpoint", "identity.issuer"] {
            assert!(err.contains(key), "{err}");
        }
        let worker_only: RoleSet = "worker".parse().unwrap();
        let err = c.validate_for(&worker_only).unwrap_err().to_string();
        assert!(
            err.contains("database.url") && !err.contains("blob.endpoint"),
            "{err}"
        );
    }

    #[test]
    fn debug_and_serialized_output_redact_secrets() {
        let mut c = Config::default();
        c.database.url = Some(SecretString::from("postgres://u:hunter2@h/db".to_owned()));
        c.blob.secret_access_key = Some(SecretString::from("s3-secret".to_owned()));
        let debug = format!("{c:?}");
        let json = serde_json::to_string(&c).unwrap();
        for text in [debug, json] {
            assert!(
                !text.contains("hunter2") && !text.contains("s3-secret"),
                "{text}"
            );
        }
    }

    #[test]
    fn every_setting_is_documented() {
        let doc = include_str!("../../../../docs/operations.md");
        let missing: Vec<_> = documented_keys()
            .into_iter()
            .filter(|k| !doc.contains(&format!("`{k}`")))
            .collect();
        assert!(missing.is_empty(), "undocumented settings: {missing:?}");
    }
}
