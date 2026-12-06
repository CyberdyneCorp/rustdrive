//! `serve --role hooks` (decision C14 of phase 5): the WebAssembly sandbox behind
//! `hooks.listen`. It needs only `hooks.*`: no database, blob store, KMS or identity.
//!
//! W1-CORE: the listener and the token check (`rustdrive_hooks_wasmtime::server`); every
//! request is refused until W2-HOOK-RUNTIME serves validation and runs.

use std::sync::Arc;

use anyhow::Context;
use rustdrive_hooks_wasmtime::ServerSettings;
use secrecy::ExposeSecret;

use crate::config::Config;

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
    let settings = Arc::new(ServerSettings {
        token: token.expose_secret().to_owned(),
    });
    let addr = config.hooks.listen;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind hooks listener on {addr}"))?;
    tracing::info!(%addr, "hooks listening");
    Ok(async move {
        rustdrive_hooks_wasmtime::serve(listener, settings, stopped)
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
        stop_tx.send(()).unwrap();
        task.await.unwrap().unwrap();
    }
}
