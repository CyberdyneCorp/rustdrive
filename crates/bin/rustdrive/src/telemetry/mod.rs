//! Telemetry (phase 7, decision S13): JSON logs ([`crate::logging`]), OpenTelemetry traces
//! over OTLP/HTTP ([`otel`]), Sentry error reports ([`sentry`]) and the redaction deny list
//! they all apply ([`redact`]). Traces and error reports are off until
//! `observability.otlp_endpoint` and `observability.sentry_dsn` are set; logs always carry the
//! trace ID, so a log line, its error report and its trace can be matched.

pub mod otel;
pub mod redact;
pub mod sentry;

use ::sentry::ClientInitGuard;
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing::Subscriber;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;

use crate::config::Config;
use crate::logging;

/// Who is reporting: `service` is the role list of `serve` (`api,worker`) or the command
/// (`migrate`, `admin`), `node` the host name (the pod name on Kubernetes): `HOSTNAME`, else
/// the kernel's host name on Linux, else `unknown`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub service: String,
    pub node: String,
}

impl Identity {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            node: host_name(std::env::var("HOSTNAME").ok(), &KERNEL_HOST_NAME_FILES),
        }
    }
}

/// Where Linux keeps the host name when `HOSTNAME` is not exported (systemd units, plain
/// shells): the kernel's, then the configured one.
const KERNEL_HOST_NAME_FILES: [&str; 2] = ["/proc/sys/kernel/hostname", "/etc/hostname"];

/// `env` when set, else the first non-empty file of `files`, else `unknown`.
fn host_name(env: Option<String>, files: &[&str]) -> String {
    let non_empty = |name: String| {
        let name = name.trim().to_owned();
        (!name.is_empty()).then_some(name)
    };
    env.and_then(non_empty)
        .or_else(|| {
            files
                .iter()
                .find_map(|file| std::fs::read_to_string(file).ok().and_then(non_empty))
        })
        .unwrap_or_else(|| "unknown".to_owned())
}

/// What must outlive the process's work: flushed by [`Telemetry::shutdown`].
#[must_use = "shut telemetry down to flush the last spans and reports"]
pub struct Telemetry {
    provider: SdkTracerProvider,
    sentry: Option<ClientInitGuard>,
}

impl std::fmt::Debug for Telemetry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Telemetry")
            .field("sentry", &self.sentry.is_some())
            .finish_non_exhaustive()
    }
}

impl Telemetry {
    /// Exports the spans still buffered and sends the pending error reports. Call it from
    /// outside the runtime's worker threads while the runtime is still alive.
    pub fn shutdown(self) {
        if let Err(err) = self.provider.shutdown() {
            tracing::warn!(error = %err, "flushing traces failed");
        }
        drop(self.sentry);
    }
}

/// Installs the global subscriber and the W3C propagator. Must be called inside the Tokio
/// runtime (the span exporter runs on it). A second call (tests) keeps the first subscriber.
pub fn init(config: &Config, service: &str) -> anyhow::Result<Telemetry> {
    config.observability.ensure_valid()?;
    let identity = Identity::new(service);
    let provider = otel::provider(&config.observability, &identity)?;
    let sentry = sentry::init(&config.observability, &identity);
    let _ = subscriber(
        config,
        &identity,
        &provider,
        sentry.is_some(),
        std::io::stderr,
    )
    .try_init();
    rustdrive_application::trace_context::install(Box::new(otel::W3cPropagator::default()));
    Ok(Telemetry { provider, sentry })
}

/// The subscriber: logs to `writer`, spans to `provider`, errors to Sentry when `errors`.
pub fn subscriber<W>(
    config: &Config,
    identity: &Identity,
    provider: &SdkTracerProvider,
    errors: bool,
    writer: W,
) -> impl Subscriber + for<'a> LookupSpan<'a> + Send + Sync
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    tracing_subscriber::registry()
        .with(logging::layer(&config.log, identity, writer))
        .with(otel::layer(provider))
        .with(errors.then(sentry::layer))
}

#[cfg(test)]
mod tests;
