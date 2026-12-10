//! The L18 metrics of the running online moves this replicator reports on: each move's last
//! progress, kept until its teardown, so the gauges cover running moves only.
//!
//! Per source shard, the lag and retained-WAL gauges show the largest value among its running
//! moves (one at most with `move.online.max_per_source_shard = 1`) and 0 once none runs. A
//! move whose walsender reports no `flush_lag` (idle and caught up, or a role without
//! `pg_read_all_stats`) counts as 0 s behind, as the mover's lag limits count it; the
//! sync-table gauge counts the tables of every running move; the error counter grows by what
//! each move's subscription counted since its last report. A move is forgotten by the teardown
//! of either side on the node that reported it.

use std::collections::{BTreeMap, BTreeSet};

use rustdrive_application::ports::tenant_moves::MoveId;
use rustdrive_application::ports::tenant_replicator::{
    ReplicatedMove, ReplicationProgress, SyncState,
};

const LAG_BYTES: &str = "rustdrive_tenant_move_replication_lag_bytes";
const LAG_SECONDS: &str = "rustdrive_tenant_move_replication_lag_seconds";
const RETAINED_WAL: &str = "rustdrive_tenant_move_retained_wal_bytes";
const SYNC_TABLES: &str = "rustdrive_tenant_move_sync_tables";
const APPLY_ERRORS: &str = "rustdrive_tenant_move_apply_errors_total";

/// The error kinds of [`APPLY_ERRORS`].
const ERROR_KINDS: [&str; 3] = ["apply", "sync", "conflict"];

/// One move's last report.
#[derive(Debug, Clone)]
struct Sample {
    shard: String,
    lag_bytes: u64,
    lag_seconds: Option<f64>,
    retained_wal_bytes: u64,
    /// Tables per [`SyncState::ALL`].
    tables: [usize; 5],
    /// Counts per [`ERROR_KINDS`].
    errors: [u64; 3],
}

impl Sample {
    fn of(m: &ReplicatedMove, p: &ReplicationProgress) -> Self {
        Self {
            shard: m.from.as_str().to_owned(),
            lag_bytes: p.lag_bytes,
            lag_seconds: p.lag.map(|lag| lag.as_secs_f64()),
            retained_wal_bytes: p.retained_wal_bytes,
            tables: SyncState::ALL
                .map(|state| p.tables.iter().filter(|t| t.state == state).count()),
            errors: [p.apply_errors, p.sync_errors, p.conflicts.unwrap_or(0)],
        }
    }
}

/// The running moves' last reports.
#[derive(Debug, Default)]
pub struct Reported {
    moves: BTreeMap<MoveId, Sample>,
}

impl Reported {
    /// Records `m`'s progress `p` and updates the metrics.
    pub fn record(&mut self, m: &ReplicatedMove, p: &ReplicationProgress) {
        let sample = Sample::of(m, p);
        let last = self.moves.get(&m.id).map_or([0; 3], |s| s.errors);
        // Incremented by 0 too: every kind has a series from the first report, so an alert's
        // `increase()` sees the first error.
        for ((kind, count), last) in ERROR_KINDS.into_iter().zip(sample.errors).zip(last) {
            let new = count.saturating_sub(last);
            metrics::counter!(APPLY_ERRORS, "shard" => sample.shard.clone(), "kind" => kind)
                .increment(new);
        }
        let shard = sample.shard.clone();
        self.moves.insert(m.id, sample);
        self.publish(&BTreeSet::from([shard]));
    }

    /// Forgets move `id` (torn down) and updates the metrics.
    pub fn forget(&mut self, id: MoveId) {
        if let Some(sample) = self.moves.remove(&id) {
            self.publish(&BTreeSet::from([sample.shard]));
        }
    }

    /// Sets the gauges of `shards` and the sync-table counts from the running moves.
    #[allow(
        clippy::cast_precision_loss,
        reason = "gauges of byte and table counts"
    )]
    fn publish(&self, shards: &BTreeSet<String>) {
        for shard in shards {
            let running: Vec<&Sample> = self.moves.values().filter(|s| &s.shard == shard).collect();
            let max = |value: fn(&Sample) -> u64| running.iter().map(|s| value(s)).max();
            let lag_bytes = max(|s| s.lag_bytes).unwrap_or(0);
            let retained = max(|s| s.retained_wal_bytes).unwrap_or(0);
            metrics::gauge!(LAG_BYTES, "shard" => shard.clone()).set(lag_bytes as f64);
            metrics::gauge!(RETAINED_WAL, "shard" => shard.clone()).set(retained as f64);
            let lag = running
                .iter()
                .filter_map(|s| s.lag_seconds)
                .fold(0.0, f64::max);
            metrics::gauge!(LAG_SECONDS, "shard" => shard.clone()).set(lag);
        }
        for (i, state) in SyncState::ALL.into_iter().enumerate() {
            let tables: usize = self.moves.values().map(|s| s.tables[i]).sum();
            metrics::gauge!(SYNC_TABLES, "state" => state.as_str()).set(tables as f64);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use metrics_exporter_prometheus::PrometheusBuilder;
    use rustdrive_application::ports::tenant_replicator::TableSync;
    use rustdrive_domain::TenantId;
    use rustdrive_domain::shard::ShardId;
    use uuid::Uuid;

    use super::*;

    fn moving(id: u128, from: &str) -> ReplicatedMove {
        ReplicatedMove {
            id: MoveId(Uuid::from_u128(id)),
            tenant: TenantId::from_uuid(Uuid::from_u128(id + 100)),
            from: ShardId::parse(from).unwrap(),
            to: ShardId::parse("s9").unwrap(),
        }
    }

    fn progress(lag_bytes: u64, ready: usize, apply_errors: u64) -> ReplicationProgress {
        let table = TableSync {
            table: "nodes".into(),
            state: SyncState::Ready,
        };
        ReplicationProgress {
            tables: vec![table; ready],
            lag_bytes,
            retained_wal_bytes: lag_bytes * 2,
            lag: Some(Duration::from_millis(250)),
            apply_errors,
            ..ReplicationProgress::default()
        }
    }

    /// Runs `f` against a fresh recorder and returns the rendered metrics.
    fn rendered(f: impl FnOnce()) -> String {
        let recorder = PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, f);
        handle.render()
    }

    fn assert_lines(text: &str, lines: &[&str]) {
        for line in lines {
            assert!(text.contains(line), "{line} in\n{text}");
        }
    }

    #[test]
    fn metrics_name_the_source_shard_and_count_only_new_errors() {
        let m = moving(1, "s0");
        let text = rendered(|| {
            let mut reported = Reported::default();
            reported.record(&m, &progress(42, 1, 2));
            reported.record(&m, &progress(42, 1, 3));
        });
        assert_lines(
            &text,
            &[
                "rustdrive_tenant_move_replication_lag_bytes{shard=\"s0\"} 42",
                "rustdrive_tenant_move_replication_lag_seconds{shard=\"s0\"} 0.25",
                "rustdrive_tenant_move_retained_wal_bytes{shard=\"s0\"} 84",
                "rustdrive_tenant_move_sync_tables{state=\"ready\"} 1",
                "rustdrive_tenant_move_sync_tables{state=\"init\"} 0",
                "rustdrive_tenant_move_apply_errors_total{shard=\"s0\",kind=\"apply\"} 3",
                "rustdrive_tenant_move_apply_errors_total{shard=\"s0\",kind=\"sync\"} 0",
                "rustdrive_tenant_move_apply_errors_total{shard=\"s0\",kind=\"conflict\"} 0",
            ],
        );
        assert!(!text.contains("tenant=") && !text.contains("s9"), "{text}");
    }

    #[test]
    fn a_move_without_flush_lag_reads_as_caught_up_not_as_its_last_lag() {
        let m = moving(1, "s0");
        let mut late = progress(0, 1, 0);
        late.lag = Some(Duration::from_millis(700));
        let mut idle = progress(0, 1, 0);
        idle.lag = None;
        let mut reported = Reported::default();
        let text = rendered(|| {
            reported.record(&m, &late);
            reported.record(&m, &idle);
        });
        assert_lines(
            &text,
            &["rustdrive_tenant_move_replication_lag_seconds{shard=\"s0\"} 0\n"],
        );
    }

    #[test]
    fn sync_tables_add_up_across_moves_and_a_torn_down_move_leaves_no_gauge_behind() {
        let (a, b) = (moving(1, "s0"), moving(2, "s1"));
        let mut reported = Reported::default();
        let running = rendered(|| {
            reported.record(&a, &progress(1000, 2, 0));
            reported.record(&b, &progress(10, 3, 0));
        });
        assert_lines(
            &running,
            &[
                "rustdrive_tenant_move_sync_tables{state=\"ready\"} 5",
                "rustdrive_tenant_move_replication_lag_bytes{shard=\"s0\"} 1000",
                "rustdrive_tenant_move_replication_lag_bytes{shard=\"s1\"} 10",
            ],
        );
        let after = rendered(|| {
            reported.forget(a.id);
            reported.forget(a.id);
        });
        assert_lines(
            &after,
            &[
                "rustdrive_tenant_move_sync_tables{state=\"ready\"} 3",
                "rustdrive_tenant_move_replication_lag_bytes{shard=\"s0\"} 0",
                "rustdrive_tenant_move_replication_lag_seconds{shard=\"s0\"} 0",
                "rustdrive_tenant_move_retained_wal_bytes{shard=\"s0\"} 0",
            ],
        );
        assert!(!after.contains("shard=\"s1\""), "s1 untouched: {after}");
        assert_eq!(
            reported.moves.keys().collect::<Vec<_>>(),
            [&b.id],
            "nothing kept of a forgotten move"
        );
    }
}
