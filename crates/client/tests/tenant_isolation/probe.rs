//! The routing probe (phase 8, decision T24 item 7): while an outsider of another shard
//! sweeps, tenant A's shard must hand out no connection at all.
//!
//! The isolation sweep alone cannot see a routing bug: a request of tenant B sent to A's shard
//! still filters by B's tenant ID, so it usually answers as if B had no data. The probe counts
//! the connections each pool of A's shard hands out (`AcquireCounter`, built into the shard's
//! pools by the `testing` feature of `rustdrive-postgres`). With workers off and the placement
//! cache warm nothing else uses those pools, so any acquisition inside the window is one of
//! the outsider's calls running a statement on the wrong shard.

use rustdrive_postgres::testing::{AcquireCounter, AcquireWindow};

/// The counted pools of one shard.
#[derive(Debug, Clone)]
pub(crate) struct ShardPools {
    pub(crate) shard: &'static str,
    pub(crate) pools: Vec<AcquireCounter>,
}

impl ShardPools {
    /// Starts counting `who`'s calls. Connections taken before (the event bus's `LISTEN`,
    /// opened at start-up and held) are outside the window.
    pub(crate) fn watch(&self, who: &'static str) -> Watch {
        Watch {
            who,
            shard: self.shard,
            windows: self.pools.iter().map(AcquireCounter::window).collect(),
        }
    }
}

/// One outsider's sweep under the probe.
#[derive(Debug)]
pub(crate) struct Watch {
    who: &'static str,
    shard: &'static str,
    windows: Vec<AcquireWindow>,
}

impl Watch {
    /// Connections handed out by the shard's pools since the watch started.
    pub(crate) fn acquired(&self) -> u64 {
        self.windows.iter().map(AcquireWindow::acquired).sum()
    }

    /// Why the outsider's sweep was misrouted, if it was.
    pub(crate) fn finish(self) -> Option<String> {
        let acquired = self.acquired();
        (acquired > 0).then(|| {
            format!(
                "{}: the sweep acquired {acquired} connection(s) from shard {}'s pools",
                self.who, self.shard
            )
        })
    }
}

/// The instrument itself: a window counts each statement's connection, whether the pool
/// reuses an idle one or opens a new one, and not the `LISTEN` connection taken before it.
#[tokio::test]
async fn the_probe_counts_every_acquisition_inside_its_window() {
    use rustdrive_application::ports::EventBus;
    use rustdrive_postgres::{Database, PgEventBus};

    let Some((url, _guard)) = crate::postgres::fresh_database().await else {
        return crate::skip("the routing probe's instrument test");
    };
    let (db, counter) = Database::connect_lazy_counted(&crate::postgres::settings(&url)).unwrap();
    let bus = PgEventBus::new(&db);
    let _listening = bus.subscribe().await.unwrap();
    assert!(
        counter.total() >= 1,
        "the LISTEN connection came from the pool"
    );

    let pools = ShardPools {
        shard: "s0",
        pools: vec![counter],
    };
    let watch = pools.watch("probe");
    assert_eq!(
        watch.acquired(),
        0,
        "the held LISTEN connection is outside the window"
    );
    let one = || sqlx::query("SELECT 1").execute(db.pool());
    // The listener took its connection out of the pool, so two statements at once open two
    // new connections (`after_connect`); the third reuses an idle one (`before_acquire`).
    let (first, second) = tokio::join!(one(), one());
    first.unwrap();
    second.unwrap();
    one().await.unwrap();
    assert_eq!(watch.acquired(), 3);
    let finding = watch.finish().unwrap();
    assert_eq!(
        finding,
        "probe: the sweep acquired 3 connection(s) from shard s0's pools"
    );
}
