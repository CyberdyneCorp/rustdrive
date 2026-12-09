//! `serve --role hooks` (decision C14 of phase 5): the WebAssembly sandbox behind
//! `hooks.listen`. It needs only `hooks.*`: no database, blob store, KMS or identity. It
//! validates components and runs them for its callers (`rustdrive_hooks_wasmtime`).

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use rustdrive_hooks_protocol::WireLimits;
use rustdrive_hooks_wasmtime::{Runtime, ServerSettings};
use secrecy::ExposeSecret;

use crate::config::{Config, HooksConfig};

/// The server settings from `hooks.*`. A caller chooses each run's limits within these: the
/// budget ceiling is the longer of the two triggers' budgets.
fn server_settings(hooks: &HooksConfig, token: &str) -> ServerSettings {
    ServerSettings {
        max_component_bytes: hooks.max_component_bytes,
        compiled_cache_entries: usize::try_from(hooks.compiled_cache_entries).unwrap_or(usize::MAX),
        ceilings: WireLimits {
            fuel: hooks.fuel_per_run,
            memory_bytes: hooks.memory_bytes,
            budget_ms: hooks.pre_commit_budget_ms.max(hooks.post_commit_budget_ms),
            max_read_bytes: hooks.max_read_bytes,
        },
        run_span,
        ..ServerSettings::new(token)
    }
}

/// A run's span, a child of the caller's `hook.run` span when the `Run` frame carries its
/// trace context (phase 7, S13).
pub(crate) fn run_span(traceparent: Option<&str>) -> tracing::Span {
    let span = tracing::info_span!("hook.execute", otel.kind = "server");
    rustdrive_application::trace_context::set_parent(&span, traceparent);
    span
}

/// Binds `hooks.listen`; the returned future serves until `stopped` completes.
pub async fn run_hooks(
    config: &Config,
    stopped: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<impl Future<Output = anyhow::Result<()>> + Send + 'static> {
    let token = config
        .hooks
        .token
        .as_ref()
        .context("hooks.token is required by the hooks role")?;
    let settings = Arc::new(server_settings(&config.hooks, token.expose_secret().trim()));
    let runtime = Runtime::new(settings.compiled_cache_entries)
        .map_err(|e| anyhow::anyhow!("start the WebAssembly runtime: {e:#}"))?;
    let addr = config.hooks.listen;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind hooks listener on {addr}"))?;
    tracing::info!(
        %addr,
        budget = ?Duration::from_millis(settings.ceilings.budget_ms),
        "hooks listening"
    );
    Ok(async move {
        rustdrive_hooks_wasmtime::serve_with(listener, settings, Arc::new(runtime), stopped)
            .await
            .context("hooks server")
    })
}

#[cfg(test)]
mod tests {
    use futures::{SinkExt, StreamExt};
    use rustdrive_hooks_protocol::{CallerMessage, PROTOCOL_VERSION, WorkerMessage, caller};
    use secrecy::SecretString;

    use super::*;

    fn hooks_only(token: Option<&str>) -> Config {
        let mut config = Config::default();
        config.hooks.listen = "127.0.0.1:0".parse().unwrap();
        config.hooks.token = token.map(|t| SecretString::from(t.to_owned()));
        config
    }

    #[test]
    fn the_server_settings_come_from_hooks_settings() {
        let hooks = HooksConfig {
            fuel_per_run: 7,
            memory_bytes: 8 * 1024 * 1024,
            pre_commit_budget_ms: 2000,
            post_commit_budget_ms: 30_000,
            max_read_bytes: 9,
            max_component_bytes: 10,
            compiled_cache_entries: 11,
            ..HooksConfig::default()
        };
        let settings = server_settings(&hooks, "t0ken");
        let expected = WireLimits {
            fuel: 7,
            memory_bytes: 8 * 1024 * 1024,
            budget_ms: 30_000,
            max_read_bytes: 9,
        };
        assert_eq!(settings.ceilings, expected);
        assert_eq!(settings.max_component_bytes, 10);
        assert_eq!(settings.compiled_cache_entries, 11);
        assert_eq!(settings.token, "t0ken");
    }

    #[tokio::test]
    async fn the_hooks_role_refuses_to_start_without_a_token() {
        let err = run_hooks(&hooks_only(None), std::future::pending())
            .await
            .err()
            .unwrap();
        assert!(err.to_string().contains("hooks.token"), "{err}");
    }

    #[tokio::test]
    async fn the_hooks_role_serves_with_only_its_own_settings() {
        // An unused port: bind, read it, release it for the role.
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = probe.local_addr().unwrap();
        drop(probe);
        let mut config = hooks_only(Some("t0ken"));
        config.hooks.listen = addr;
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let served = run_hooks(&config, async move {
            let _ = stop_rx.await;
        })
        .await
        .unwrap();
        let task = tokio::spawn(served);
        let mut framed = caller(tokio::net::TcpStream::connect(addr).await.unwrap());
        let hello = CallerMessage::Hello {
            version: PROTOCOL_VERSION,
            token: "wrong".into(),
        };
        framed.send(hello).await.unwrap();
        let answer = framed.next().await.unwrap().unwrap();
        assert!(
            matches!(answer, WorkerMessage::Refused { .. }),
            "{answer:?}"
        );

        // With the token, it validates: bytes that are not a component are invalid.
        let mut framed = caller(tokio::net::TcpStream::connect(addr).await.unwrap());
        let hello = CallerMessage::Hello {
            version: PROTOCOL_VERSION,
            token: "t0ken".into(),
        };
        framed.send(hello).await.unwrap();
        framed
            .send(CallerMessage::Validate { size: 2 })
            .await
            .unwrap();
        let part = CallerMessage::ComponentPart { data: "no".into() };
        framed.send(part).await.unwrap();
        let answer = framed.next().await.unwrap().unwrap();
        assert!(
            matches!(answer, WorkerMessage::Invalid { .. }),
            "{answer:?}"
        );

        stop_tx.send(()).unwrap();
        task.await.unwrap().unwrap();
    }
}
