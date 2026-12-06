//! The hooks role's listener: one connection per operation, opened by `Hello { token }`.
//!
//! W1-CORE: the token check, then every request is refused (nothing runs yet).
//! W2-HOOK-RUNTIME serves `Validate` and `Run` with [`crate::engine`].

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use futures::{SinkExt, StreamExt};
use rustdrive_hooks_protocol::{
    CallerMessage, CodecError, PROTOCOL_VERSION, WorkerFramed, WorkerMessage, worker,
};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;

/// What the server needs.
pub struct ServerSettings {
    /// `hooks.token`: a caller must present it in `Hello`.
    pub token: String,
}

impl fmt::Debug for ServerSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerSettings").finish_non_exhaustive()
    }
}

impl ServerSettings {
    /// Constant-time comparison with the configured token.
    fn accepts(&self, presented: &str) -> bool {
        bool::from(self.token.as_bytes().ct_eq(presented.as_bytes()))
    }
}

/// The answer to a request this build cannot serve.
pub const NOT_IN_BUILD: &str = "the hooks role cannot run components in this build";

/// Accepts connections on `listener` until `stop` completes; each connection is served on
/// its own task.
pub async fn serve(
    listener: TcpListener,
    settings: Arc<ServerSettings>,
    stop: impl Future<Output = ()>,
) -> std::io::Result<()> {
    tokio::pin!(stop);
    loop {
        tokio::select! {
            () = &mut stop => return Ok(()),
            accepted = listener.accept() => {
                let (stream, peer) = accepted?;
                let settings = settings.clone();
                tokio::spawn(async move {
                    if let Err(err) = connection(stream, &settings).await {
                        tracing::debug!(%peer, error = %err, "hook connection failed");
                    }
                });
            }
        }
    }
}

/// Serves one connection.
async fn connection<T: AsyncRead + AsyncWrite + Unpin>(
    io: T,
    settings: &ServerSettings,
) -> Result<(), CodecError> {
    let mut framed = worker(io);
    let refusal = match framed.next().await.transpose()? {
        Some(CallerMessage::Hello { version, token }) => hello(settings, version, &token),
        Some(_) => Some("the first message must be hello"),
        None => return Ok(()),
    };
    if let Some(reason) = refusal {
        return refuse(&mut framed, reason).await;
    }
    match framed.next().await.transpose()? {
        Some(_) => refuse(&mut framed, NOT_IN_BUILD).await,
        None => Ok(()),
    }
}

/// Why a hello is refused, if it is.
fn hello(settings: &ServerSettings, version: u32, token: &str) -> Option<&'static str> {
    if version != PROTOCOL_VERSION {
        return Some("unsupported protocol version");
    }
    (!settings.accepts(token)).then_some("invalid token")
}

async fn refuse<T: AsyncRead + AsyncWrite + Unpin>(
    framed: &mut WorkerFramed<T>,
    reason: &str,
) -> Result<(), CodecError> {
    let refused = WorkerMessage::Refused {
        reason: reason.to_owned(),
    };
    framed.send(refused).await
}

#[cfg(test)]
mod tests {
    use rustdrive_hooks_protocol::caller;
    use tokio::net::TcpStream;
    use tokio::sync::oneshot;

    use super::*;

    async fn start() -> (std::net::SocketAddr, oneshot::Sender<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let settings = Arc::new(ServerSettings {
            token: "s3cret".into(),
        });
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        tokio::spawn(serve(listener, settings, async move {
            let _ = stop_rx.await;
        }));
        (addr, stop_tx)
    }

    async fn ask(addr: std::net::SocketAddr, messages: Vec<CallerMessage>) -> WorkerMessage {
        let mut framed = caller(TcpStream::connect(addr).await.unwrap());
        for message in messages {
            framed.send(message).await.unwrap();
        }
        framed.next().await.unwrap().unwrap()
    }

    fn hello(token: &str) -> CallerMessage {
        CallerMessage::Hello {
            version: PROTOCOL_VERSION,
            token: token.into(),
        }
    }

    #[tokio::test]
    async fn a_wrong_token_or_a_missing_hello_is_refused() {
        let (addr, _stop) = start().await;
        let refused = ask(addr, vec![hello("guess")]).await;
        let expected = WorkerMessage::Refused {
            reason: "invalid token".into(),
        };
        assert_eq!(refused, expected);
        let skipped = ask(addr, vec![CallerMessage::Validate { size: 1 }]).await;
        assert!(matches!(skipped, WorkerMessage::Refused { .. }));
        let old = CallerMessage::Hello {
            version: PROTOCOL_VERSION + 1,
            token: "s3cret".into(),
        };
        assert!(matches!(
            ask(addr, vec![old]).await,
            WorkerMessage::Refused { .. }
        ));
    }

    #[tokio::test]
    async fn an_authenticated_request_is_refused_until_components_can_run() {
        let (addr, _stop) = start().await;
        let answer = ask(
            addr,
            vec![hello("s3cret"), CallerMessage::Validate { size: 4 }],
        )
        .await;
        let expected = WorkerMessage::Refused {
            reason: NOT_IN_BUILD.into(),
        };
        assert_eq!(answer, expected);
    }

    #[test]
    fn the_token_never_shows_in_debug_output() {
        let settings = ServerSettings {
            token: "s3cret".into(),
        };
        assert!(!format!("{settings:?}").contains("s3cret"));
    }
}
