//! AI insights (change `ai-metadata-pipeline`, release 1): consent, asking for a file's
//! insights, the `ai.process` job that makes them, `ai.sweep`, and what ends them.
//!
//! This code decides when a person's file leaves the installation and when what is known about
//! it disappears, so each rule has one place:
//!
//! | Module | Decides |
//! | --- | --- |
//! | `consent` | An organization's consent: status, giving, withdrawing (AI2, AI17) |
//! | `standing` | Whether a file may be sent, or a result stored, right now (AI3, AI10) |
//! | `request` | Asking, reading and deleting (AI3, AI11, AI15) |
//! | `describable` | Which files of a listing may be asked for (`canDescribe`, AI18) |
//! | `job` | `ai.process`: read, check the asker's access, record the transfer, send, check, encrypt, commit (AI6 to AI10) |
//! | `gateway` | The model gateway behind a circuit breaker, with its metrics (AI15, AI16) |
//! | `document` | The stored form of insights (AI8) |
//! | `purge` | Dropping insights in audited batches (deletion path P34) |
//! | `sweep` | `ai.sweep`: lapses, expired consents, contents without an eligible file, work that waits (P36, AI15) |
//!
//! Nothing here logs, stores in a job, or puts in an event or error the text of a file, a
//! prompt or an answer: identifiers, reasons, sizes and times only (AI16).

mod consent;
mod describable;
mod document;
mod gateway;
mod job;
mod purge;
mod request;
mod standing;
mod sweep;
#[cfg(any(test, feature = "fakes"))]
pub mod testing;
#[cfg(test)]
mod tests;

pub use consent::{AiStatus, USAGE_DAYS, give_consent, status, tenant_status, withdraw_consent};
pub use describable::describable;
pub use gateway::{Breaker, GuardedGateway, OUTAGES_TO_OPEN, PROBE_INTERVAL};
pub use job::{AiProcessJob, WAIT_FOR_GATEWAY};
pub use purge::{PURGE_BATCH, PurgeCause, PurgeReport, purge_insights};
pub use request::{
    InsightsAnswer, InsightsView, PERSON_RATE, delete_insights, read_insights, request_insights,
    supports,
};
pub use standing::Asked;
pub use sweep::AiSweep;

/// The version of what makes insights, stored with each record. **Raise it with every change to
/// the prompts (`adapters/ai-gateway`), to what is read or its limits (AI6), or to the checks of
/// an answer (`domain/model_answer.rs`)**: files refused by an earlier version may then be asked
/// for again, and existing insights are shown as made by an earlier one. Nothing is sent on its
/// own because of it.
pub const PIPELINE_VERSION: u32 = 1;

/// The job kind.
pub const AI_KIND: &str = "ai.process";
/// Attempts of one `ai.process` job; the last sends nothing and only records the failure.
pub const MAX_ATTEMPTS: u32 = 3;
/// Jobs at once across the shard's workers (`jobs.kinds."ai.process".max_running`, AI15): each
/// mostly waits for the gateway while it holds one of the worker's slots.
pub const MAX_RUNNING: u32 = 1;
