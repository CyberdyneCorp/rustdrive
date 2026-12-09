//! Background jobs (tasks 9.1, 9.2): handlers, the registry the worker loop runs, retries with
//! exponential backoff, cluster-wide singletons, and the admin use cases.
//!
//! - [`JobHandler`]: one per job kind; registered in a [`JobRegistry`] with the kind's
//!   cluster-wide concurrency cap and maximum attempts (both overridable per kind).
//! - [`JobRunner`]: a worker's steps (claim, heartbeat, run, acknowledge) over the
//!   [`JobQueue`](crate::ports::JobQueue) port. The binary's worker loop drives it.
//! - [`SingletonTask`] and [`SingletonRunner`]: periodic tasks that run on one node at a time
//!   through the [`SingletonLock`](crate::ports::SingletonLock) port.
//! - [`admin`]: list jobs and requeue dead ones (`drive.admin.jobs`).
//! - [`metrics`]: queue gauges, outcome counters and the singleton-held gauge (phase 7).
//!
//! Use cases enqueue follow-up work with `tx.jobs().enqueue(..)` in the transaction of the
//! change that causes it.

pub mod admin;
pub mod backoff;
pub mod handler;
pub mod metrics;
pub mod pending;
pub mod registry;
pub mod runner;
pub mod singleton;
#[cfg(any(test, feature = "fakes"))]
pub mod testing;

pub use backoff::Backoff;
pub use handler::{JobError, JobHandler};
pub use pending::{PendingJob, PendingSingleton};
pub use registry::{DEFAULT_MAX_ATTEMPTS, JobRegistry, KindOverrides};
pub use runner::{Finished, JobRunner, WorkerSettings};
pub use singleton::{SingletonRunner, SingletonTask, Step};
