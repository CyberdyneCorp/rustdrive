//! `HooksClient`: `validate` and `run` over one connection each, answering the hooks role's
//! `NeedComponent`, `ReadChunk`, `GetMetadata` and `HttpFetch` from the run's
//! `ComponentSource`, `HookHost` and the caller's egress guard.
//!
//! How a run ends for the caller:
//!
//! - no hooks role reachable, or the hello refused (a token mismatch): `Err` 503, no run;
//! - `Done`: the hooks role's report;
//! - the connection drops or breaks the protocol before `Done` (the hooks role crashed or was
//!   killed): outcome `crashed`;
//! - no `Done` within the run's budget plus [`ClientSettings::grace`] (the hooks role hangs):
//!   outcome `timeout`. A pre-commit run, which an upload request waits for, gets at most
//!   [`PRE_COMMIT_GRACE`] of it.
//!
//! The hook's `log` lines reach only the run's report (a test run returns them), never the
//! caller's own log: they may quote the tenant's decrypted content.
//!
//! A run's failure never takes the caller down: the connection is the only shared state.
//!
//! Each run is a `hook.run` span; its W3C context travels in the `Run` frame (phase 7, S13), so
//! the hooks role's work joins the caller's trace.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use rustdrive_application::AppError;
use rustdrive_application::ports::{
    AnnotationWrite, ComponentInfo, EgressClient, FileInfo, HookHost, HookLimits, HookRun,
    HookRunner, LogLine, RunReport,
};
use rustdrive_application::trace_context;
use rustdrive_domain::{HookTrigger, RunOutcome};
use rustdrive_hooks_protocol::{
    CallerFramed, CallerMessage, MAX_CHUNK_BYTES, PROTOCOL_VERSION, WireFile, WireLimits,
    WireOutcome, WireReport, WireTrigger, WorkerMessage, caller, parts,
};
use tokio::net::TcpStream;
use tracing::Instrument;

use crate::{fetch, metrics};

/// The most grace a pre-commit run gets beyond its budget: an upload request waits for it.
pub const PRE_COMMIT_GRACE: Duration = Duration::from_secs(1);

/// How to reach the hooks role.
#[derive(Clone)]
pub struct ClientSettings {
    /// `host:port` (`hooks.endpoint`).
    pub endpoint: String,
    /// `hooks.token`, sent in every hello.
    pub token: String,
    pub connect_timeout: Duration,
    /// Time allowed beyond a run's budget for the protocol and the component's transfer
    /// before the caller stops waiting.
    pub grace: Duration,
    /// The longest a validation may take.
    pub validate_timeout: Duration,
}

impl ClientSettings {
    /// Defaults for `endpoint` and `token`: 2 s to connect, 5 s of grace, 30 s to validate.
    pub fn new(endpoint: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            token: token.into(),
            connect_timeout: Duration::from_secs(2),
            grace: Duration::from_secs(5),
            validate_timeout: Duration::from_secs(30),
        }
    }
}

impl fmt::Debug for ClientSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientSettings")
            .field("endpoint", &self.endpoint)
            .field("token", &"<redacted>")
            .finish_non_exhaustive()
    }
}

/// The `HookRunner` of every role that runs hooks without hosting the sandbox.
#[derive(Debug, Clone)]
pub struct HooksClient {
    settings: Arc<ClientSettings>,
    egress: Arc<dyn EgressClient>,
}

type Conn = CallerFramed<TcpStream>;

/// Why a session ended without a report.
enum Ended {
    /// The hooks role refused the hello.
    Refused(String),
    /// The connection dropped or broke the protocol.
    Lost(String),
    /// The caller could not serve a request (the component's bytes).
    Caller(AppError),
}

impl HooksClient {
    pub fn new(settings: ClientSettings, egress: Arc<dyn EgressClient>) -> Self {
        Self {
            settings: Arc::new(settings),
            egress,
        }
    }

    /// The time beyond a run's budget the caller waits for `trigger`.
    fn grace(&self, trigger: HookTrigger) -> Duration {
        match trigger {
            HookTrigger::PreCommit => self.settings.grace.min(PRE_COMMIT_GRACE),
            HookTrigger::PostCommit | HookTrigger::Test => self.settings.grace,
        }
    }

    fn unreachable(&self, why: impl fmt::Display) -> AppError {
        AppError::unavailable(format!(
            "the hooks role at {} is unreachable: {why}",
            self.settings.endpoint
        ))
    }

    /// A connection that said hello.
    async fn connect(&self) -> Result<Conn, AppError> {
        let connecting = TcpStream::connect(&self.settings.endpoint);
        let stream = tokio::time::timeout(self.settings.connect_timeout, connecting)
            .await
            .map_err(|_| self.unreachable("connection timed out"))?
            .map_err(|e| self.unreachable(e))?;
        let _ = stream.set_nodelay(true);
        let mut conn = caller(stream);
        let hello = CallerMessage::Hello {
            version: PROTOCOL_VERSION,
            token: self.settings.token.clone(),
        };
        conn.send(hello).await.map_err(|e| self.unreachable(e))?;
        Ok(conn)
    }

    async fn validation(&self, wasm: Bytes) -> Result<ComponentInfo, AppError> {
        let mut conn = self.connect().await?;
        let size = wasm.len() as u64;
        let lost = |e| self.unreachable(e);
        conn.send(CallerMessage::Validate { size })
            .await
            .map_err(lost)?;
        for part in parts(&wasm) {
            conn.send(part).await.map_err(lost)?;
        }
        match next(&mut conn).await {
            Ok(WorkerMessage::Validated { world, version }) => Ok(ComponentInfo {
                world,
                wit_version: version,
            }),
            Ok(WorkerMessage::Invalid { mismatch }) => Err(AppError::invalid_component(mismatch)),
            Ok(WorkerMessage::Refused { reason }) => Err(self.unreachable(reason)),
            Ok(_) => Err(self.unreachable("unexpected answer to a validation")),
            Err(why) => Err(self.unreachable(why)),
        }
    }

    /// The report of `run` over a connection that said hello.
    async fn session(
        &self,
        conn: &mut Conn,
        run: &HookRun,
        host: &dyn HookHost,
    ) -> Result<RunReport, Ended> {
        let start = CallerMessage::Run {
            sha256: run.sha256.clone(),
            trigger: wire_trigger(run.trigger),
            file: wire_file(&run.file),
            limits: wire_limits(&run.limits),
            traceparent: trace_context::current(),
        };
        conn.send(start)
            .await
            .map_err(|e| Ended::Lost(e.to_string()))?;
        loop {
            match next(conn).await.map_err(Ended::Lost)? {
                WorkerMessage::Done { report } => return Ok(report_of(report)),
                WorkerMessage::Refused { reason } => return Err(Ended::Refused(reason)),
                request => self.answer(conn, run, host, request).await?,
            }
        }
    }

    /// Answers one request of a running component.
    async fn answer(
        &self,
        conn: &mut Conn,
        run: &HookRun,
        host: &dyn HookHost,
        request: WorkerMessage,
    ) -> Result<(), Ended> {
        let answer = match request {
            WorkerMessage::NeedComponent => return send_component(conn, run).await,
            WorkerMessage::ReadChunk { offset, len } => {
                let len = len.min(u32::try_from(MAX_CHUNK_BYTES).unwrap_or(u32::MAX));
                match host.read_chunk(offset, len).await {
                    Ok(data) => CallerMessage::Chunk { data },
                    Err(message) => CallerMessage::ChunkError { message },
                }
            }
            WorkerMessage::GetMetadata { namespace } => match host.get_metadata(&namespace).await {
                Ok(doc) => CallerMessage::Metadata { doc },
                Err(message) => CallerMessage::MetadataError { message },
            },
            WorkerMessage::HttpFetch { request } => CallerMessage::Fetched {
                result: fetch::serve(&*self.egress, &run.allowlist, request).await,
            },
            // Kept in the report the hooks role sends with `Done`, not in the caller's log.
            WorkerMessage::Log { .. } => return Ok(()),
            other => {
                return Err(Ended::Lost(format!(
                    "unexpected message during a run: {other:?}"
                )));
            }
        };
        conn.send(answer)
            .await
            .map_err(|e| Ended::Lost(e.to_string()))
    }
}

/// The next message; why there is none.
async fn next(conn: &mut Conn) -> Result<WorkerMessage, String> {
    match conn.next().await {
        Some(Ok(message)) => Ok(message),
        Some(Err(e)) => Err(e.to_string()),
        None => Err("the hooks role closed the connection".to_owned()),
    }
}

async fn send_component(conn: &mut Conn, run: &HookRun) -> Result<(), Ended> {
    let wasm = run.source.wasm().await.map_err(Ended::Caller)?;
    let lost = |e: rustdrive_hooks_protocol::CodecError| Ended::Lost(e.to_string());
    let size = wasm.len() as u64;
    conn.send(CallerMessage::Component { size })
        .await
        .map_err(lost)?;
    for part in parts(&wasm) {
        conn.send(part).await.map_err(lost)?;
    }
    Ok(())
}

#[async_trait]
impl HookRunner for HooksClient {
    async fn validate(&self, wasm: &[u8]) -> Result<ComponentInfo, AppError> {
        let validating = self.validation(Bytes::copy_from_slice(wasm));
        tokio::time::timeout(self.settings.validate_timeout, validating)
            .await
            .unwrap_or_else(|_| Err(self.unreachable("the validation did not finish in time")))
    }

    async fn run(&self, run: HookRun, host: &dyn HookHost) -> Result<RunReport, AppError> {
        let span = tracing::info_span!(
            "hook.run",
            otel.kind = "client",
            hook.trigger = ?run.trigger,
            hook.sha256 = %run.sha256,
        );
        self.traced_run(run, host).instrument(span).await
    }
}

impl HooksClient {
    /// [`HookRunner::run`] inside its `hook.run` span, whose context the `Run` frame carries.
    async fn traced_run(&self, run: HookRun, host: &dyn HookHost) -> Result<RunReport, AppError> {
        let started = Instant::now();
        let mut conn = self.connect().await.inspect_err(|_| {
            metrics::record_unavailable(run.trigger);
        })?;
        let deadline = run.limits.budget + self.grace(run.trigger);
        let ended = tokio::time::timeout(deadline, self.session(&mut conn, &run, host)).await;
        let report = match ended {
            Ok(Ok(report)) => report,
            Ok(Err(Ended::Lost(why))) => failed(RunOutcome::Crashed, why),
            Err(_) => failed(RunOutcome::Timeout, "the hooks role did not finish in time"),
            Ok(Err(Ended::Refused(reason))) => {
                metrics::record_unavailable(run.trigger);
                return Err(self.unreachable(reason));
            }
            Ok(Err(Ended::Caller(err))) => return Err(err),
        };
        metrics::record_run(run.trigger, &report, started.elapsed());
        Ok(report)
    }
}

/// A run that ended with `outcome` before the hooks role reported, because of `why`.
fn failed(outcome: RunOutcome, why: impl Into<String>) -> RunReport {
    RunReport {
        error: Some(why.into()),
        ..RunReport::ended(outcome)
    }
}

fn wire_trigger(trigger: HookTrigger) -> WireTrigger {
    match trigger {
        HookTrigger::PreCommit => WireTrigger::PreCommit,
        HookTrigger::PostCommit => WireTrigger::PostCommit,
        HookTrigger::Test => WireTrigger::Test,
    }
}

fn wire_file(file: &FileInfo) -> WireFile {
    WireFile {
        node_id: file.node_id.to_string(),
        version_id: file.version_id.to_string(),
        name: file.name.clone(),
        mime: file.mime.clone(),
        size: file.size,
        path: file.path.clone(),
    }
}

fn wire_limits(limits: &HookLimits) -> WireLimits {
    WireLimits {
        fuel: limits.fuel,
        memory_bytes: limits.memory_bytes,
        budget_ms: u64::try_from(limits.budget.as_millis()).unwrap_or(u64::MAX),
        max_read_bytes: limits.max_read_bytes,
    }
}

fn outcome_of(outcome: WireOutcome) -> RunOutcome {
    match outcome {
        WireOutcome::Accepted => RunOutcome::Accepted,
        WireOutcome::Rejected => RunOutcome::Rejected,
        WireOutcome::Completed => RunOutcome::Completed,
        WireOutcome::Failed => RunOutcome::Failed,
        WireOutcome::Trapped => RunOutcome::Trapped,
        WireOutcome::Timeout => RunOutcome::Timeout,
        WireOutcome::LimitExceeded => RunOutcome::LimitExceeded,
        WireOutcome::Crashed => RunOutcome::Crashed,
    }
}

fn report_of(report: WireReport) -> RunReport {
    RunReport {
        outcome: outcome_of(report.outcome),
        reason: report.reason,
        metadata: report.metadata,
        labels: report.labels,
        annotations: report
            .annotations
            .into_iter()
            .map(|a| AnnotationWrite {
                anchor: a.anchor,
                body: a.body,
            })
            .collect(),
        logs: report
            .logs
            .into_iter()
            .map(|l| LogLine {
                level: l.level,
                message: l.message,
            })
            .collect(),
        fuel: report.fuel,
        duration: Duration::from_millis(report.duration_ms),
        error: report.error,
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_application::fakes::FakeEgress;

    use super::*;

    #[test]
    fn a_pre_commit_run_gets_at_most_a_second_of_grace() {
        let settings = ClientSettings::new("127.0.0.1:1", "t".repeat(32));
        let client = HooksClient::new(settings, Arc::new(FakeEgress::default()));
        assert_eq!(client.grace(HookTrigger::PreCommit), PRE_COMMIT_GRACE);
        assert_eq!(
            client.grace(HookTrigger::PostCommit),
            Duration::from_secs(5)
        );
        assert_eq!(client.grace(HookTrigger::Test), Duration::from_secs(5));
    }

    #[test]
    fn every_wire_outcome_maps_to_its_run_outcome() {
        let wire = [
            WireOutcome::Accepted,
            WireOutcome::Rejected,
            WireOutcome::Completed,
            WireOutcome::Failed,
            WireOutcome::Trapped,
            WireOutcome::Timeout,
            WireOutcome::LimitExceeded,
            WireOutcome::Crashed,
        ];
        let mapped: Vec<RunOutcome> = wire.into_iter().map(outcome_of).collect();
        assert_eq!(mapped, RunOutcome::ALL);
    }

    #[test]
    fn the_token_never_shows_in_debug_output() {
        let settings = ClientSettings::new("127.0.0.1:7070", "a-very-secret-token");
        let text = format!("{settings:?}");
        assert!(!text.contains("secret") && text.contains("127.0.0.1:7070"));
    }
}
