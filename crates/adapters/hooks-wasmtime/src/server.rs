//! The hooks role's listener: one connection per operation, opened by `Hello { token }`.
//!
//! W1-CORE: the token check, then every request is refused (nothing runs yet).
//! W2-HOOK-RUNTIME serves `Validate` and `Run` with [`crate::engine`].

use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use rustdrive_hooks_protocol::{
    CallerMessage, CodecError, PROTOCOL_VERSION, WorkerFramed, WorkerMessage, worker,
};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};

/// How long a new connection may stay silent before its `Hello`.
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// The pause after a failed accept, so a lasting failure (out of file descriptors) does not
/// spin.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(50);

/// What the server needs.
pub struct ServerSettings {
    /// `hooks.token`: a caller must present it in `Hello`. An empty token accepts no one.
    pub token: String,
    /// A connection without a `Hello` after this long is refused and closed.
    pub hello_timeout: Duration,
}

impl fmt::Debug for ServerSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerSettings").finish_non_exhaustive()
    }
}

impl ServerSettings {
    /// The settings for `token` with the default [`HELLO_TIMEOUT`].
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            hello_timeout: HELLO_TIMEOUT,
        }
    }

    /// Constant-time comparison with the configured token; an empty token matches nothing.
    fn accepts(&self, presented: &str) -> bool {
        !self.token.is_empty() && bool::from(self.token.as_bytes().ct_eq(presented.as_bytes()))
    }
}

/// The answer to a request this build cannot serve.
pub const NOT_IN_BUILD: &str = "the hooks role cannot run components in this build";

/// Accepts connections on `listener` until `stop` completes; each connection is served on
/// its own task. A failed accept (an aborted connection, no file descriptor left) is logged
/// and the loop goes on after a short pause.
pub async fn serve(
    listener: TcpListener,
    settings: Arc<ServerSettings>,
    stop: impl Future<Output = ()>,
) -> std::io::Result<()> {
    tokio::pin!(stop);
    loop {
        tokio::select! {
            () = &mut stop => return Ok(()),
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => spawn_connection(stream, peer, settings.clone()),
                Err(err) => {
                    tracing::warn!(error = %err, "accepting a hook connection failed");
                    tokio::time::sleep(ACCEPT_BACKOFF).await;
                }
            },
        }
    }
}

fn spawn_connection(stream: TcpStream, peer: SocketAddr, settings: Arc<ServerSettings>) {
    tokio::spawn(async move {
        if let Err(err) = connection(stream, &settings).await {
            tracing::debug!(%peer, error = %err, "hook connection failed");
        }
    });
}

/// Serves one connection.
async fn connection<T: AsyncRead + AsyncWrite + Unpin>(
    io: T,
    settings: &ServerSettings,
) -> Result<(), CodecError> {
    let mut framed = worker(io);
    let Ok(first) = tokio::time::timeout(settings.hello_timeout, framed.next()).await else {
        return refuse(&mut framed, "no hello in time").await;
    };
    let refusal = match first.transpose()? {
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
            hello_timeout: Duration::from_millis(200),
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

    #[tokio::test]
    async fn a_silent_connection_is_closed_and_the_server_keeps_accepting() {
        let (addr, _stop) = start().await;
        let mut silent = caller(TcpStream::connect(addr).await.unwrap());
        let answer = tokio::time::timeout(Duration::from_secs(5), silent.next())
            .await
            .expect("the server gives up on a silent peer");
        let expected = WorkerMessage::Refused {
            reason: "no hello in time".into(),
        };
        assert_eq!(answer.unwrap().unwrap(), expected);
        assert!(silent.next().await.is_none(), "and closes the connection");
        let answer = ask(
            addr,
            vec![hello("s3cret"), CallerMessage::Validate { size: 4 }],
        )
        .await;
        assert!(matches!(answer, WorkerMessage::Refused { reason } if reason == NOT_IN_BUILD));
    }

    #[test]
    fn an_empty_token_accepts_no_one() {
        let settings = ServerSettings::new("");
        assert!(!settings.accepts(""));
        assert_eq!(settings.hello_timeout, HELLO_TIMEOUT);
        assert!(ServerSettings::new("s3cret").accepts("s3cret"));
    }

    #[test]
    fn the_token_never_shows_in_debug_output() {
        let settings = ServerSettings::new("s3cret");
        assert!(!format!("{settings:?}").contains("s3cret"));
    }
}
