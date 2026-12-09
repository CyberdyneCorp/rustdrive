//! The hooks role's listener: one connection per operation, opened by `Hello { token }`, then
//! either `Validate` (the component follows in parts; the answer is `Validated` or `Invalid`)
//! or `Run` (the component follows only after `NeedComponent`; host calls go back to the
//! caller; the answer is `Done`). A caller that breaks the protocol is `Refused` and the
//! connection closes.

use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rustdrive_hooks_protocol::{
    Assembler, CallerMessage, CodecError, PROTOCOL_VERSION, WireLimits, WireOutcome, WireReport,
    WorkerMessage, worker,
};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tracing::Instrument;

use crate::limits::clamp;
use crate::link::BoxLink;
use crate::run::RunInput;
use crate::runtime::{Runtime, is_sha256, sha256_hex};
use crate::validate::HookPre;

/// How long a caller may stay silent before its run starts: before its `Hello`, its request,
/// the `Component` answer and each `ComponentPart`. Once the run starts, its budget bounds it.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(5);

/// The pause after a failed accept, so a lasting failure (out of file descriptors) does not
/// spin.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(50);

const MIB: u64 = 1024 * 1024;

/// The defaults of `hooks.*`: the most a caller may ask of one run.
pub const DEFAULT_CEILINGS: WireLimits = WireLimits {
    fuel: 5_000_000_000,
    memory_bytes: 64 * MIB,
    budget_ms: 30_000,
    max_read_bytes: 16 * MIB,
};

/// The default of `hooks.max_component_bytes`.
pub const DEFAULT_MAX_COMPONENT_BYTES: u64 = 16 * MIB;

/// The default of `hooks.compiled_cache_entries`.
pub const DEFAULT_CACHE_ENTRIES: usize = 64;

/// What the server needs.
pub struct ServerSettings {
    /// `hooks.token`: a caller must present it in `Hello`. An empty token accepts no one.
    pub token: String,
    /// A caller silent this long before its run starts is refused and the connection closed
    /// (see [`IDLE_TIMEOUT`]).
    pub idle_timeout: Duration,
    /// The largest component accepted, for validation or a run.
    pub max_component_bytes: u64,
    /// How many compiled components stay cached.
    pub compiled_cache_entries: usize,
    /// The most a caller may ask of one run; larger limits are lowered to these.
    pub ceilings: WireLimits,
    /// The span a run executes in, given the caller's `traceparent` (phase 7, S13). The binary
    /// makes it a child of the caller's span; the default ignores the caller's context.
    pub run_span: fn(Option<&str>) -> tracing::Span,
}

/// The default [`ServerSettings::run_span`]: a span of its own.
fn untraced_run_span(_traceparent: Option<&str>) -> tracing::Span {
    tracing::info_span!("hook.execute")
}

impl fmt::Debug for ServerSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerSettings")
            .field("idle_timeout", &self.idle_timeout)
            .field("max_component_bytes", &self.max_component_bytes)
            .field("compiled_cache_entries", &self.compiled_cache_entries)
            .field("ceilings", &self.ceilings)
            .finish_non_exhaustive()
    }
}

impl ServerSettings {
    /// The settings for `token` with the defaults of `hooks.*`.
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            idle_timeout: IDLE_TIMEOUT,
            max_component_bytes: DEFAULT_MAX_COMPONENT_BYTES,
            compiled_cache_entries: DEFAULT_CACHE_ENTRIES,
            ceilings: DEFAULT_CEILINGS,
            run_span: untraced_run_span,
        }
    }

    /// Constant-time comparison with the configured token; an empty token matches nothing.
    fn accepts(&self, presented: &str) -> bool {
        !self.token.is_empty() && bool::from(self.token.as_bytes().ct_eq(presented.as_bytes()))
    }
}

/// Accepts connections on `listener` until `stop` completes, with a new [`Runtime`].
pub async fn serve(
    listener: TcpListener,
    settings: Arc<ServerSettings>,
    stop: impl Future<Output = ()>,
) -> std::io::Result<()> {
    let runtime = Runtime::new(settings.compiled_cache_entries).map_err(std::io::Error::other)?;
    serve_with(listener, settings, Arc::new(runtime), stop).await
}

/// Accepts connections on `listener` until `stop` completes; each connection is served on
/// its own task. A failed accept (an aborted connection, no file descriptor left) is logged
/// and the loop goes on after a short pause.
pub async fn serve_with(
    listener: TcpListener,
    settings: Arc<ServerSettings>,
    runtime: Arc<Runtime>,
    stop: impl Future<Output = ()>,
) -> std::io::Result<()> {
    tokio::pin!(stop);
    loop {
        tokio::select! {
            () = &mut stop => return Ok(()),
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => {
                    spawn_connection(stream, peer, settings.clone(), runtime.clone());
                }
                Err(err) => {
                    tracing::warn!(error = %err, "accepting a hook connection failed");
                    tokio::time::sleep(ACCEPT_BACKOFF).await;
                }
            },
        }
    }
}

fn spawn_connection(
    stream: TcpStream,
    peer: SocketAddr,
    settings: Arc<ServerSettings>,
    runtime: Arc<Runtime>,
) {
    tokio::spawn(async move {
        if let Err(err) = connection(stream, &settings, &runtime).await {
            tracing::debug!(%peer, error = %err, "hook connection failed");
        }
    });
}

/// Serves one connection.
pub async fn connection<T>(
    io: T,
    settings: &ServerSettings,
    runtime: &Runtime,
) -> Result<(), CodecError>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut link: BoxLink = Box::new(worker(io));
    let Some(first) = within(&mut link, settings.idle_timeout).await else {
        return refuse(&mut link, "no hello in time").await;
    };
    let refusal = match first? {
        Some(CallerMessage::Hello { version, token }) => hello(settings, version, &token),
        Some(_) => Some("the first message must be hello"),
        None => return Ok(()),
    };
    if let Some(reason) = refusal {
        return refuse(&mut link, reason).await;
    }
    let Some(request) = within(&mut link, settings.idle_timeout).await else {
        return refuse(&mut link, "no request in time").await;
    };
    match request? {
        Some(CallerMessage::Validate { size }) => validate(link, settings, runtime, size).await,
        Some(CallerMessage::Run {
            sha256,
            trigger,
            file,
            limits,
            traceparent,
        }) => {
            let limits = clamp(limits, settings.ceilings);
            let input = RunInput {
                trigger,
                file,
                limits,
            };
            let span = (settings.run_span)(traceparent.as_deref());
            run(link, settings, runtime, &sha256, input)
                .instrument(span)
                .await
        }
        Some(_) => refuse(&mut link, "expected validate or run").await,
        None => Ok(()),
    }
}

/// The caller's next message, waited for at most `wait`; `None` when the caller stays silent.
async fn within(
    link: &mut BoxLink,
    wait: Duration,
) -> Option<Result<Option<CallerMessage>, CodecError>> {
    tokio::time::timeout(wait, link.recv()).await.ok()
}

/// Why a hello is refused, if it is.
fn hello(settings: &ServerSettings, version: u32, token: &str) -> Option<&'static str> {
    if version != PROTOCOL_VERSION {
        return Some("unsupported protocol version");
    }
    (!settings.accepts(token)).then_some("invalid token")
}

async fn validate(
    mut link: BoxLink,
    settings: &ServerSettings,
    runtime: &Runtime,
    size: u64,
) -> Result<(), CodecError> {
    let wasm = match receive_component(&mut link, settings, size).await? {
        Ok(wasm) => wasm,
        Err(reason) => return refuse(&mut link, &reason).await,
    };
    let answer = match runtime.validate(wasm).await {
        Ok(valid) => WorkerMessage::Validated {
            world: valid.world,
            version: valid.version,
        },
        Err(mismatch) => WorkerMessage::Invalid { mismatch },
    };
    link.send(answer).await
}

async fn run(
    mut link: BoxLink,
    settings: &ServerSettings,
    runtime: &Runtime,
    sha256: &str,
    input: RunInput,
) -> Result<(), CodecError> {
    if !is_sha256(sha256) {
        return refuse(&mut link, "the sha256 is not lower-case hex").await;
    }
    let pre = match runtime.cached(sha256) {
        Some(pre) => pre,
        None => match fetch_component(&mut link, settings, runtime, sha256).await? {
            Loaded::Ready(pre) => pre,
            Loaded::Refuse(reason) => return refuse(&mut link, &reason).await,
            Loaded::Unusable(report) => return link.send(WorkerMessage::Done { report }).await,
        },
    };
    let (report, mut link) = runtime.run(&pre, link, input).await;
    link.send(WorkerMessage::Done { report }).await
}

/// The component of a run, asked of the caller.
enum Loaded {
    Ready(Arc<HookPre>),
    /// The caller broke the protocol or sent other bytes than the SHA-256 names.
    Refuse(String),
    /// The bytes are the component, but it does not compile or link in this build.
    Unusable(WireReport),
}

async fn fetch_component(
    link: &mut BoxLink,
    settings: &ServerSettings,
    runtime: &Runtime,
    sha256: &str,
) -> Result<Loaded, CodecError> {
    link.send(WorkerMessage::NeedComponent).await?;
    let Some(answer) = within(link, settings.idle_timeout).await else {
        return Ok(Loaded::Refuse(
            "the component did not arrive in time".into(),
        ));
    };
    let Some(CallerMessage::Component { size }) = answer? else {
        return Ok(Loaded::Refuse("expected the component".into()));
    };
    let wasm = match receive_component(link, settings, size).await? {
        Ok(wasm) => wasm,
        Err(reason) => return Ok(Loaded::Refuse(reason)),
    };
    if sha256_hex(&wasm) != sha256 {
        return Ok(Loaded::Refuse(
            "the component does not match its sha256".into(),
        ));
    }
    Ok(match runtime.load(sha256, wasm).await {
        Ok(pre) => Loaded::Ready(pre),
        Err(mismatch) => Loaded::Unusable(WireReport {
            error: Some(format!("the component cannot run: {mismatch}")),
            ..WireReport::ended(WireOutcome::Failed)
        }),
    })
}

/// A component announced with `size`, from its `ComponentPart`s, each within the idle timeout;
/// `Err` with the reason to refuse the caller.
async fn receive_component(
    link: &mut BoxLink,
    settings: &ServerSettings,
    size: u64,
) -> Result<Result<Bytes, String>, CodecError> {
    let mut assembler = match Assembler::new(size, settings.max_component_bytes) {
        Ok(assembler) => assembler,
        Err(err) => return Ok(Err(err.to_string())),
    };
    if size == 0 {
        return Ok(Ok(Bytes::new()));
    }
    loop {
        let Some(next) = within(link, settings.idle_timeout).await else {
            return Ok(Err("the component did not arrive in time".into()));
        };
        let Some(CallerMessage::ComponentPart { data }) = next? else {
            return Ok(Err("expected a component part".into()));
        };
        match assembler.push(&data) {
            Ok(Some(whole)) => return Ok(Ok(whole)),
            Ok(None) => {}
            Err(err) => return Ok(Err(err.to_string())),
        }
    }
}

async fn refuse(link: &mut BoxLink, reason: &str) -> Result<(), CodecError> {
    let refused = WorkerMessage::Refused {
        reason: reason.to_owned(),
    };
    link.send(refused).await
}

#[cfg(test)]
mod tests {
    use futures::{SinkExt, StreamExt};
    use rustdrive_hooks_protocol::{WireFile, WireTrigger, caller};
    use tokio::net::TcpStream;
    use tokio::sync::oneshot;

    use super::*;

    async fn start() -> (std::net::SocketAddr, oneshot::Sender<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let settings = Arc::new(ServerSettings {
            idle_timeout: Duration::from_millis(200),
            ..ServerSettings::new("s3cret")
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

    fn part(data: &'static [u8]) -> CallerMessage {
        CallerMessage::ComponentPart {
            data: Bytes::from_static(data),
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
    async fn bytes_that_are_not_a_component_are_invalid() {
        let (addr, _stop) = start().await;
        let validate = CallerMessage::Validate { size: 4 };
        let answer = ask(addr, vec![hello("s3cret"), validate, part(b"nope")]).await;
        let WorkerMessage::Invalid { mismatch } = answer else {
            panic!("{answer:?}");
        };
        assert!(
            mismatch.contains("not a WebAssembly component"),
            "{mismatch}"
        );
    }

    #[tokio::test]
    async fn a_caller_breaking_the_protocol_is_refused() {
        let (addr, _stop) = start().await;
        let too_large = CallerMessage::Validate { size: u64::MAX };
        let answer = ask(addr, vec![hello("s3cret"), too_large]).await;
        assert!(
            matches!(answer, WorkerMessage::Refused { .. }),
            "{answer:?}"
        );
        let chunk = CallerMessage::Chunk { data: Bytes::new() };
        let answer = ask(addr, vec![hello("s3cret"), chunk]).await;
        assert!(
            matches!(answer, WorkerMessage::Refused { .. }),
            "{answer:?}"
        );
        let run = CallerMessage::Run {
            sha256: "ABC".into(),
            trigger: WireTrigger::PreCommit,
            file: WireFile {
                node_id: "n".into(),
                version_id: "v".into(),
                name: "a".into(),
                mime: "text/plain".into(),
                size: 1,
                path: "/a".into(),
            },
            limits: DEFAULT_CEILINGS,
            traceparent: None,
        };
        let answer = ask(addr, vec![hello("s3cret"), run]).await;
        let expected = WorkerMessage::Refused {
            reason: "the sha256 is not lower-case hex".into(),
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
        let validate = CallerMessage::Validate { size: 4 };
        let answer = ask(addr, vec![hello("s3cret"), validate, part(b"nope")]).await;
        assert!(
            matches!(answer, WorkerMessage::Invalid { .. }),
            "{answer:?}"
        );
    }

    /// Sends `messages`, then stays silent: the server's answers until it closes.
    async fn go_silent(
        addr: std::net::SocketAddr,
        messages: Vec<CallerMessage>,
    ) -> Vec<WorkerMessage> {
        let mut framed = caller(TcpStream::connect(addr).await.unwrap());
        for message in messages {
            framed.send(message).await.unwrap();
        }
        let mut answers = Vec::new();
        let read_all = async {
            while let Some(Ok(answer)) = framed.next().await {
                answers.push(answer);
            }
        };
        tokio::time::timeout(Duration::from_secs(5), read_all)
            .await
            .expect("the server gives up on a silent caller");
        answers
    }

    fn refused(reason: &str) -> WorkerMessage {
        WorkerMessage::Refused {
            reason: reason.into(),
        }
    }

    #[tokio::test]
    async fn a_caller_silent_before_its_run_is_refused_at_every_step() {
        let (addr, _stop) = start().await;
        let after_hello = go_silent(addr, vec![hello("s3cret")]).await;
        assert_eq!(after_hello, [refused("no request in time")]);

        let validate = CallerMessage::Validate { size: 8 };
        let mid_component = go_silent(addr, vec![hello("s3cret"), validate, part(b"half")]).await;
        assert_eq!(
            mid_component,
            [refused("the component did not arrive in time")]
        );

        let run = CallerMessage::Run {
            sha256: "0".repeat(64),
            trigger: WireTrigger::PreCommit,
            file: WireFile {
                node_id: "n".into(),
                version_id: "v".into(),
                name: "a".into(),
                mime: "text/plain".into(),
                size: 1,
                path: "/a".into(),
            },
            limits: DEFAULT_CEILINGS,
            traceparent: None,
        };
        let no_component = go_silent(addr, vec![hello("s3cret"), run]).await;
        assert_eq!(
            no_component,
            [
                WorkerMessage::NeedComponent,
                refused("the component did not arrive in time")
            ]
        );
    }

    #[test]
    fn an_empty_token_accepts_no_one() {
        let settings = ServerSettings::new("");
        assert!(!settings.accepts(""));
        assert_eq!(settings.idle_timeout, IDLE_TIMEOUT);
        assert_eq!(settings.ceilings, DEFAULT_CEILINGS);
        assert!(ServerSettings::new("s3cret").accepts("s3cret"));
    }

    #[test]
    fn the_token_never_shows_in_debug_output() {
        let settings = ServerSettings::new("s3cret");
        assert!(!format!("{settings:?}").contains("s3cret"));
    }
}
