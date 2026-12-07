//! The phase-7 `observability.*` settings (decision S13): traces exported over OTLP/HTTP and
//! error reports sent to Sentry. Each is off until its endpoint or DSN is set. The fields live on
//! [`ObservabilityConfig`], next to `observability.metrics_addr`.

// The tracing pipeline (`telemetry/`) builds on these crates; they are pinned as one matching
// set with this configuration (Cargo.toml) and referenced here until it lands.
use opentelemetry as _;
use opentelemetry_otlp as _;
use opentelemetry_sdk as _;
use tracing_opentelemetry as _;

use secrecy::ExposeSecret;

use super::mcp::is_http_url;
use super::{ConfigError, ObservabilityConfig};

impl ObservabilityConfig {
    /// Checks the endpoint, the sample ratio, the namespace and the DSN. Messages name the
    /// setting, never its value: a DSN holds the project's key.
    pub fn ensure_valid(&self) -> Result<(), ConfigError> {
        let invalid = |message: &str| Err(ConfigError::Invalid(message.into()));
        if self
            .otlp_endpoint
            .as_deref()
            .is_some_and(|u| !is_http_url(u))
        {
            return invalid("observability.otlp_endpoint must be an http:// or https:// URL");
        }
        if !(0.0..=1.0).contains(&self.trace_sample_ratio) {
            return invalid("observability.trace_sample_ratio must be between 0 and 1");
        }
        if self.service_namespace.trim().is_empty() {
            return invalid("observability.service_namespace must not be blank");
        }
        let dsn = self.sentry_dsn.as_ref().map(ExposeSecret::expose_secret);
        if dsn.is_some_and(|dsn| dsn.parse::<sentry::types::Dsn>().is_err()) {
            return invalid("observability.sentry_dsn is not a Sentry DSN");
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::result_large_err, reason = "figment::Jail's closure signature")]
mod tests {
    use std::path::Path;

    use secrecy::SecretString;

    use super::*;
    use crate::config::Config;

    #[test]
    fn the_sentry_dsn_is_a_secret_read_from_its_file() {
        figment::Jail::expect_with(|jail| {
            jail.create_file(
                "rustdrive.toml",
                "[observability]\nsentry_dsn = \"https://key@sentry.example.com/1\"\n",
            )?;
            let err = Config::load(Some(Path::new("rustdrive.toml"))).unwrap_err();
            assert!(
                err.to_string().contains("observability.sentry_dsn"),
                "{err}"
            );
            jail.create_file("dsn", "https://key@sentry.example.com/1\n")?;
            jail.set_env("RUSTDRIVE_OBSERVABILITY__SENTRY_DSN_FILE", "dsn");
            jail.set_env(
                "RUSTDRIVE_OBSERVABILITY__OTLP_ENDPOINT",
                "http://otel-collector:4318",
            );
            jail.set_env("RUSTDRIVE_OBSERVABILITY__TRACE_SAMPLE_RATIO", "0.5");
            let c = Config::load(None).unwrap();
            let dsn = c.observability.sentry_dsn.as_ref().unwrap().expose_secret();
            assert_eq!(dsn, "https://key@sentry.example.com/1");
            let endpoint = c.observability.otlp_endpoint.as_deref();
            assert_eq!(endpoint, Some("http://otel-collector:4318"));
            assert!((c.observability.trace_sample_ratio - 0.5).abs() < f64::EPSILON);
            c.observability.ensure_valid().unwrap();
            let shown = format!(
                "{:?} {}",
                c.observability,
                serde_json::json!(c.observability)
            );
            assert!(!shown.contains("key@"), "{shown}");
            Ok(())
        });
    }

    fn error(config: &ObservabilityConfig) -> String {
        config.ensure_valid().unwrap_err().to_string()
    }

    #[test]
    fn telemetry_is_off_by_default_and_the_defaults_are_valid() {
        let config = ObservabilityConfig::default();
        assert!(config.otlp_endpoint.is_none() && config.sentry_dsn.is_none());
        assert!((config.trace_sample_ratio - 0.1).abs() < f64::EPSILON);
        assert_eq!(config.service_namespace, "rustdrive");
        config.ensure_valid().unwrap();
    }

    #[test]
    fn endpoint_ratio_namespace_and_dsn_are_checked() {
        let mut config = ObservabilityConfig {
            otlp_endpoint: Some("http://otel-collector:4318".into()),
            trace_sample_ratio: 1.0,
            sentry_dsn: Some(SecretString::from("https://public@sentry.example.com/42")),
            ..ObservabilityConfig::default()
        };
        config.ensure_valid().unwrap();

        config.otlp_endpoint = Some("otel-collector:4317".into());
        assert!(error(&config).contains("observability.otlp_endpoint"));
        config.otlp_endpoint = None;

        for ratio in [-0.1, 1.5, f64::NAN] {
            config.trace_sample_ratio = ratio;
            assert!(error(&config).contains("observability.trace_sample_ratio"));
        }
        config.trace_sample_ratio = 0.0;

        config.service_namespace = " ".into();
        assert!(error(&config).contains("observability.service_namespace"));
        config.service_namespace = "rustdrive".into();

        config.sentry_dsn = Some(SecretString::from("not-a-dsn-secret-key"));
        let err = error(&config);
        assert!(err.contains("observability.sentry_dsn"), "{err}");
        assert!(!err.contains("secret-key"), "{err}");
    }
}
