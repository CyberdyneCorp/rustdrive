//! Prometheus metrics recorded by the core and shared by every interface (phase 7, decision
//! S12; the contract is `deploy/observability/metrics.yaml`).
//!
//! Recorded through the `metrics` facade: the binary installs the Prometheus recorder, and
//! without one (tests, one-shot commands) every call here is a no-op. The HTTP request metrics
//! live in `rustdrive-http`, the job metrics in [`crate::jobs::metrics`].
//!
//! Throughput counts **plaintext** bytes through the encrypting and decrypting streams, per
//! node and per [`Interface`]: what a 1 GB download moves.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures::TryStreamExt as _;

use crate::content::PlainStream;
use crate::ports::blob_store::ByteStream;

/// Plaintext bytes received by uploads on this node, by `interface`.
pub const UPLOAD_BYTES: &str = "rustdrive_upload_bytes_total";
/// Plaintext bytes sent by downloads on this node, by `interface`.
pub const DOWNLOAD_BYTES: &str = "rustdrive_download_bytes_total";
/// Authorization checks that reached the backend (cache misses), by `backend`.
pub const AUTHZ_CHECK_DURATION: &str = "rustdrive_authz_check_duration_seconds";
/// Decision-cache lookups, by `result` (`hit`, `miss`).
pub const AUTHZ_CACHE_REQUESTS: &str = "rustdrive_authz_cache_requests_total";
/// Webhook delivery attempts, by `outcome`.
pub const WEBHOOK_DELIVERIES: &str = "rustdrive_webhook_deliveries_total";
/// Webhook subscriptions disabled after sustained failures.
pub const WEBHOOK_AUTO_DISABLED: &str = "rustdrive_webhook_auto_disabled_total";
/// Database pool connections, by `pool` and `state`.
pub const DB_POOL_CONNECTIONS: &str = "rustdrive_db_pool_connections";
/// Operator API requests by endpoint and outcome (tui-console K11.9).
pub const OPERATOR_REQUESTS: &str = "rustdrive_operator_requests_total";

/// The outcomes [`OPERATOR_REQUESTS`] counts.
pub const OPERATOR_OUTCOMES: [&str; 6] = [
    "ok",
    "unauthenticated",
    "denied",
    "rate_limited",
    "unavailable",
    "error",
];

/// Buckets of [`AUTHZ_CHECK_DURATION`], in seconds (the contract's).
pub const AUTHZ_BUCKETS: &[f64] = &[0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0];

/// Where content entered or left the node: the `interface` label of the throughput counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interface {
    /// The REST API (`/v1/files`, uploads, versions).
    Api,
    /// Public share links and file requests.
    Share,
    S3,
    Dav,
    Mcp,
    /// Published sites (downloads only).
    Sites,
}

impl Interface {
    pub fn as_str(self) -> &'static str {
        match self {
            Interface::Api => "api",
            Interface::Share => "share",
            Interface::S3 => "s3",
            Interface::Dav => "dav",
            Interface::Mcp => "mcp",
            Interface::Sites => "sites",
        }
    }
}

/// This process's plaintext bytes received and sent, every interface together: the operator
/// overview's node figures (tui-console K13), readable without a metrics recorder.
static NODE_UPLOADED: AtomicU64 = AtomicU64::new(0);
static NODE_DOWNLOADED: AtomicU64 = AtomicU64::new(0);

/// Counts `bytes` received by an upload through `interface`.
pub fn record_upload(interface: Interface, bytes: usize) {
    NODE_UPLOADED.fetch_add(bytes as u64, Ordering::Relaxed);
    metrics::counter!(UPLOAD_BYTES, "interface" => interface.as_str()).increment(bytes as u64);
}

/// Counts `bytes` sent by a download through `interface`.
pub fn record_download(interface: Interface, bytes: usize) {
    NODE_DOWNLOADED.fetch_add(bytes as u64, Ordering::Relaxed);
    metrics::counter!(DOWNLOAD_BYTES, "interface" => interface.as_str()).increment(bytes as u64);
}

/// Plaintext bytes `(received, sent)` by this process since it started.
pub fn node_transfer_totals() -> (u64, u64) {
    (
        NODE_UPLOADED.load(Ordering::Relaxed),
        NODE_DOWNLOADED.load(Ordering::Relaxed),
    )
}

/// `body` counting every plaintext chunk it yields as sent through `interface`.
pub fn count_download(interface: Interface, body: PlainStream) -> PlainStream {
    Box::pin(body.inspect_ok(move |chunk| record_download(interface, chunk.len())))
}

/// `body` counting every chunk read from the client as received through `interface`.
pub fn count_upload(interface: Interface, body: ByteStream) -> ByteStream {
    Box::pin(body.inspect_ok(move |chunk| record_upload(interface, chunk.len())))
}

/// Exposes the throughput counters of `interfaces` at zero, so a node's first scrape lists
/// them before any transfer. The uploads of `sites`, which serves only, are not registered.
pub fn register_interfaces(interfaces: &[Interface]) {
    for interface in interfaces {
        if *interface != Interface::Sites {
            record_upload(*interface, 0);
        }
        record_download(*interface, 0);
    }
}

/// The authorization backend a check reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthzBackend {
    Postgres,
    Pyloros,
}

impl AuthzBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthzBackend::Postgres => "postgres",
            AuthzBackend::Pyloros => "pyloros",
        }
    }
}

/// Records one check that reached `backend` and took `elapsed`.
pub fn record_authz_check(backend: AuthzBackend, elapsed: Duration) {
    metrics::histogram!(AUTHZ_CHECK_DURATION, "backend" => backend.as_str())
        .record(elapsed.as_secs_f64());
}

/// Records decision-cache lookups: `hits` answered from the cache, `misses` sent on.
pub fn record_cache_lookups(hits: usize, misses: usize) {
    metrics::counter!(AUTHZ_CACHE_REQUESTS, "result" => "hit").increment(hits as u64);
    metrics::counter!(AUTHZ_CACHE_REQUESTS, "result" => "miss").increment(misses as u64);
}

/// Every outcome label of [`WEBHOOK_DELIVERIES`] (the outcomes of `usecases::webhooks::deliver`).
pub const WEBHOOK_OUTCOMES: [&str; 5] = ["succeeded", "failed", "blocked", "skipped", "abandoned"];

/// Records one recorded delivery attempt, and the subscription it disabled, if any.
pub fn record_webhook_delivery(outcome: &'static str, disabled: bool) {
    metrics::counter!(WEBHOOK_DELIVERIES, "outcome" => outcome).increment(1);
    if disabled {
        metrics::counter!(WEBHOOK_AUTO_DISABLED).increment(1);
    }
}

/// Exposes the webhook counters at zero on a worker.
pub fn register_webhooks() {
    for outcome in WEBHOOK_OUTCOMES {
        metrics::counter!(WEBHOOK_DELIVERIES, "outcome" => outcome).increment(0);
    }
    metrics::counter!(WEBHOOK_AUTO_DISABLED).increment(0);
}

/// Sets the connections of shard `shard`'s database pool `pool` (`primary`, `replica`, `lock`).
pub fn record_pool(shard: &str, pool: &'static str, size: u32, idle: usize) {
    let idle = u32::try_from(idle).unwrap_or(u32::MAX).min(size);
    let gauge = |state: &'static str, value: u32| {
        let shard = shard.to_owned();
        metrics::gauge!(DB_POOL_CONNECTIONS, "pool" => pool, "state" => state, "shard" => shard)
            .set(value);
    };
    gauge("idle", idle);
    gauge("in_use", size - idle);
}

/// Counts one operator request to `endpoint` (a route template) with `outcome` (one of
/// [`OPERATOR_OUTCOMES`]).
pub fn record_operator_request(endpoint: &'static str, outcome: &'static str) {
    metrics::counter!(OPERATOR_REQUESTS, "endpoint" => endpoint, "outcome" => outcome).increment(1);
}

/// HELP texts of the metrics recorded here and in [`crate::jobs::metrics`].
pub fn describe() {
    use metrics::{Unit, describe_counter, describe_gauge, describe_histogram};
    describe_counter!(
        UPLOAD_BYTES,
        Unit::Bytes,
        "Plaintext bytes received by uploads on this node, through the encrypting stream"
    );
    describe_counter!(
        DOWNLOAD_BYTES,
        Unit::Bytes,
        "Plaintext bytes sent by downloads on this node, through the decrypting stream"
    );
    describe_histogram!(
        AUTHZ_CHECK_DURATION,
        Unit::Seconds,
        "Duration of authorization checks that reached the backend (cache misses), by backend"
    );
    describe_counter!(AUTHZ_CACHE_REQUESTS, "Decision-cache lookups, by result");
    describe_counter!(WEBHOOK_DELIVERIES, "Webhook delivery attempts, by outcome");
    describe_counter!(
        WEBHOOK_AUTO_DISABLED,
        "Webhook subscriptions disabled automatically after repeated failures"
    );
    describe_gauge!(
        DB_POOL_CONNECTIONS,
        "Database pool connections, by pool and state"
    );
    describe_counter!(
        OPERATOR_REQUESTS,
        "Operator API requests, by endpoint and outcome"
    );
    crate::jobs::metrics::describe();
    crate::tenancy::describe_metrics();
}

#[cfg(test)]
pub(crate) mod testing {
    //! A local Prometheus-like recorder for the tests of this crate: every series rendered as
    //! `name{labels} value` lines, as a scrape shows them.

    use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};

    /// Runs `f` with a fresh recorder installed for this thread (a current-thread runtime) and
    /// returns what it recorded.
    pub async fn recorded<F: Future>(f: F) -> (F::Output, Recorded) {
        let recorder = PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        let guard = metrics::set_default_local_recorder(&recorder);
        let out = f.await;
        drop(guard);
        (out, Recorded(handle))
    }

    pub struct Recorded(PrometheusHandle);

    impl Recorded {
        /// The value of the series `name{labels}` (labels in recording order); `None` when the
        /// series was never registered. A histogram's count is its `_count` series.
        pub fn value(&self, name: &str, labels: &[(&str, &str)]) -> Option<f64> {
            let labels: Vec<String> = labels.iter().map(|(k, v)| format!("{k}=\"{v}\"")).collect();
            let series = if labels.is_empty() {
                format!("{name} ")
            } else {
                format!("{name}{{{}}} ", labels.join(","))
            };
            self.0
                .render()
                .lines()
                .find_map(|line| line.strip_prefix(series.as_str()))
                .and_then(|value| value.trim().parse().ok())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use futures::StreamExt as _;
    use testing::recorded;

    #[tokio::test]
    async fn streams_count_the_bytes_they_yield_per_interface() {
        let ((), got) = recorded(async {
            let chunks = [
                Ok(Bytes::from_static(b"abc")),
                Ok(Bytes::from_static(b"de")),
            ];
            let body: PlainStream = Box::pin(futures::stream::iter(chunks));
            let _: Vec<_> = count_download(Interface::S3, body).collect().await;
            let chunks = [Ok(Bytes::from_static(b"hello"))];
            let body: ByteStream = Box::pin(futures::stream::iter(chunks));
            let _: Vec<_> = count_upload(Interface::Dav, body).collect().await;
        })
        .await;
        let download = got.value(DOWNLOAD_BYTES, &[("interface", "s3")]);
        assert_eq!(download, Some(5.0));
        assert_eq!(got.value(UPLOAD_BYTES, &[("interface", "dav")]), Some(5.0));
        assert_eq!(got.value(UPLOAD_BYTES, &[("interface", "s3")]), None);
    }

    #[tokio::test]
    async fn registered_interfaces_start_at_zero() {
        let ((), got) = recorded(async {
            register_interfaces(&[Interface::Api, Interface::Share, Interface::Sites]);
        })
        .await;
        for interface in ["api", "share", "sites"] {
            let labels = [("interface", interface)];
            assert_eq!(got.value(DOWNLOAD_BYTES, &labels), Some(0.0), "{interface}");
        }
        assert_eq!(
            got.value(UPLOAD_BYTES, &[("interface", "share")]),
            Some(0.0)
        );
        assert_eq!(got.value(UPLOAD_BYTES, &[("interface", "sites")]), None);
    }

    #[tokio::test]
    async fn pool_gauges_split_idle_and_in_use_per_shard() {
        let ((), got) = recorded(async {
            record_pool("s0", "lock", 5, 2);
            record_pool("s1", "lock", 4, 4);
        })
        .await;
        let value = |shard, state| {
            let labels = [("pool", "lock"), ("state", state), ("shard", shard)];
            got.value(DB_POOL_CONNECTIONS, &labels)
        };
        assert_eq!(
            (value("s0", "idle"), value("s0", "in_use")),
            (Some(2.0), Some(3.0))
        );
        assert_eq!(
            (value("s1", "idle"), value("s1", "in_use")),
            (Some(4.0), Some(0.0))
        );
    }
}
