//! The model gateway as the job uses it: every request is counted and timed, and a circuit
//! breaker keeps a gateway that is down, or that refuses the key, from being asked for each file
//! (AI15).
//!
//! After [`OUTAGES_TO_OPEN`] requests in a row that met an outage, or one refused key, the
//! breaker opens. While it is open no file is sent: once per [`PROBE_INTERVAL`] a built-in
//! sample is, and the first answer closes the breaker again. The caller asks
//! [`GuardedGateway::ready`] before it reads a file or records a transfer.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rustdrive_domain::{Description, InsightReason, LabelName, Timestamp, Transcript};

use crate::insights::metrics::{self, Asked};
use crate::ports::Clock;
use crate::ports::model_gateway::{
    GatewayError, ModelAnswer, ModelContent, ModelGateway, ModelOperation, ModelPicture,
    OutputBudget, TokenUsage,
};

/// Outages in a row that open the breaker.
pub const OUTAGES_TO_OPEN: u32 = 5;
/// The pause between two probes while it is open.
pub const PROBE_INTERVAL: Duration = Duration::from_mins(1);

/// Whether the gateway may be asked. One per process, shared by the shards it works.
#[derive(Debug, Default)]
pub struct Breaker {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// Outages since the last answer.
    outages: u32,
    open: Option<Open>,
}

#[derive(Debug, Clone, Copy)]
struct Open {
    reason: InsightReason,
    /// What failed, which is what a probe asks for.
    operation: ModelOperation,
    probe_at: Timestamp,
}

/// What [`Breaker::admit`] lets through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Admission {
    Files,
    /// A sample for this operation, by this caller only.
    Probe(ModelOperation),
    Nothing(InsightReason),
}

impl Breaker {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn admit(&self, now: Timestamp) -> Admission {
        match &mut self.lock().open {
            None => Admission::Files,
            Some(open) if now >= open.probe_at => {
                open.probe_at = now + PROBE_INTERVAL;
                Admission::Probe(open.operation)
            }
            Some(open) => Admission::Nothing(open.reason),
        }
    }

    /// Notes how a request ended.
    fn note(&self, operation: ModelOperation, error: Option<&GatewayError>, now: Timestamp) {
        let mut state = self.lock();
        let Some(reason) = error.and_then(waiting_reason) else {
            *state = State::default();
            metrics::set_gateway_up(true);
            return;
        };
        state.outages += 1;
        let refused = reason == InsightReason::GatewayRefused;
        if state.open.is_some() || refused || state.outages >= OUTAGES_TO_OPEN {
            state.open = Some(Open {
                reason,
                operation,
                probe_at: now + PROBE_INTERVAL,
            });
            metrics::set_gateway_up(false);
        }
    }
}

/// Why a request that failed with `error` is worth asking again without a change to the file;
/// `None` when the gateway did its part.
pub(super) fn waiting_reason(error: &GatewayError) -> Option<InsightReason> {
    match error {
        GatewayError::Unavailable { status: 429, .. } => Some(InsightReason::GatewayBusy),
        GatewayError::KeyRefused { .. } => Some(InsightReason::GatewayRefused),
        error if error.is_outage() => Some(InsightReason::GatewayDown),
        _ => None,
    }
}

/// The gateway behind the [`Breaker`].
#[derive(Debug, Clone)]
pub struct GuardedGateway {
    inner: Arc<dyn ModelGateway>,
    breaker: Arc<Breaker>,
    clock: Arc<dyn Clock>,
}

impl GuardedGateway {
    pub fn new(inner: Arc<dyn ModelGateway>, breaker: Arc<Breaker>, clock: Arc<dyn Clock>) -> Self {
        Self {
            inner,
            breaker,
            clock,
        }
    }

    /// Whether files may be sent now, or why they wait. Sends at most a probe.
    pub(super) async fn ready(&self) -> Result<(), InsightReason> {
        let operation = match self.breaker.admit(self.clock.now()) {
            Admission::Files => return Ok(()),
            Admission::Nothing(reason) => return Err(reason),
            Admission::Probe(operation) => operation,
        };
        let started = Instant::now();
        let answer = self.inner.probe(operation).await;
        let error = answer.as_ref().err();
        metrics::record_request(Asked::Probe, error, started.elapsed());
        self.breaker.note(operation, error, self.clock.now());
        match error.and_then(waiting_reason) {
            None => Ok(()),
            Some(reason) => Err(reason),
        }
    }

    pub(super) async fn describe(
        &self,
        content: &ModelContent,
        labels: &[LabelName],
        budget: OutputBudget,
    ) -> Result<ModelAnswer<Description>, GatewayError> {
        let started = Instant::now();
        let answer = self.inner.describe(content, labels, budget).await;
        self.record(operation_of(content), &answer, started);
        answer
    }

    pub(super) async fn transcribe(
        &self,
        picture: &ModelPicture,
        budget: OutputBudget,
    ) -> Result<ModelAnswer<Transcript>, GatewayError> {
        let started = Instant::now();
        let answer = self.inner.transcribe(picture, budget).await;
        self.record(ModelOperation::Transcribe, &answer, started);
        answer
    }

    fn record<T>(
        &self,
        operation: ModelOperation,
        answer: &Result<ModelAnswer<T>, GatewayError>,
        started: Instant,
    ) {
        let error = answer.as_ref().err();
        let asked = Asked::Model(operation);
        metrics::record_request(asked, error, started.elapsed());
        metrics::record_tokens(operation, tokens_of(answer));
        self.breaker.note(operation, error, self.clock.now());
    }
}

/// The operation that describes `content`.
pub(super) fn operation_of(content: &ModelContent) -> ModelOperation {
    match content {
        ModelContent::Text(_) => ModelOperation::DescribeText,
        ModelContent::Picture(_) => ModelOperation::DescribePicture,
    }
}

/// What a request spent: an answer that cannot be used was paid for too.
pub(super) fn tokens_of<T>(answer: &Result<ModelAnswer<T>, GatewayError>) -> TokenUsage {
    match answer {
        Ok(answer) => answer.usage,
        Err(GatewayError::BadAnswer { usage, .. }) => *usage,
        Err(_) => TokenUsage::default(),
    }
}
