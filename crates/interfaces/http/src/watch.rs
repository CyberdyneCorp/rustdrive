//! The change stream's shared state (`GET /v1/changes/watch`, decisions C3 and C4 of phase 5).
//!
//! The api role builds one [`WatchHub`] per shard it serves, each over that shard's event bus
//! (phase 8, T12), and installs them with [`layer_shards`] ([`layer`] for a single hub). The
//! watch handler reads them as a request extension and opens a stream on the hub of the
//! request's shard. They are not part of [`crate::AppState`], so the router tests that never
//! stream need not build one.
//!
//! A tenant's streams end when its placement moves it to another shard ([`ShardHubs::follow`],
//! the catalog listener): the client reconnects with `Last-Event-ID` and is routed to the new
//! shard, where the tenant's events keep their numbers. A notification lost while the listener
//! reconnects does not keep a stream on the old shard for long: its next read enters the old
//! shard's tenant gate, which refuses a departed tenant, and the failed read ends the stream.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{Extension, Router};
use futures::{Stream, StreamExt as _};
use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_directory::{PlacementChange, TenantDirectory};
use rustdrive_application::usecases::changes::watch::WatchStream;
pub use rustdrive_application::usecases::changes::watch::{WatchHub, WatchSettings};
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::ShardId;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::metrics::SSE_STREAMS;

/// Relocations queued per stream before it ends to be safe.
const RELOCATIONS: usize = 256;

/// Makes `hub` the change-stream hub of every shard (a node with one shard, and tests).
pub fn layer(router: Router, hub: WatchHub) -> Router {
    layer_shards(router, ShardHubs::single(hub))
}

/// Makes the per-shard `hubs` available to the watch handler.
pub fn layer_shards(router: Router, hubs: ShardHubs) -> Router {
    router.layer(Extension(hubs))
}

/// The node's change-stream hubs, one per served shard, and the end of a tenant's streams when
/// it moves. Clones share them.
#[derive(Debug, Clone)]
pub struct ShardHubs {
    inner: Arc<Hubs>,
}

#[derive(Debug)]
struct Hubs {
    by_shard: BTreeMap<ShardId, WatchHub>,
    /// The hub of every shard on a single-hub node.
    any: Option<WatchHub>,
    relocations: broadcast::Sender<Relocation>,
}

/// `tenant` now lives on `shard` (`None`: unknown, so every stream of it ends).
#[derive(Debug, Clone)]
struct Relocation {
    tenant: TenantId,
    shard: Option<ShardId>,
}

impl ShardHubs {
    /// One hub serving every shard.
    pub fn single(hub: WatchHub) -> Self {
        Self::build(BTreeMap::new(), Some(hub))
    }

    /// One hub per shard.
    pub fn new(hubs: impl IntoIterator<Item = (ShardId, WatchHub)>) -> Self {
        Self::build(hubs.into_iter().collect(), None)
    }

    fn build(by_shard: BTreeMap<ShardId, WatchHub>, any: Option<WatchHub>) -> Self {
        Self {
            inner: Arc::new(Hubs {
                by_shard,
                any,
                relocations: broadcast::channel(RELOCATIONS).0,
            }),
        }
    }

    /// The hub of `shard`, when this node serves it.
    pub fn hub(&self, shard: &ShardId) -> Option<&WatchHub> {
        self.inner.by_shard.get(shard).or(self.inner.any.as_ref())
    }

    /// Ends every stream of every hub and refuses new ones (shutdown).
    pub fn shutdown(&self) {
        self.inner.any.iter().for_each(WatchHub::shutdown);
        self.inner.by_shard.values().for_each(WatchHub::shutdown);
    }

    /// `tenant` now lives on `shard`: its streams on any other shard end. `None` ends all of
    /// them (the placement could not be read, or is gone).
    pub fn relocated(&self, tenant: TenantId, shard: Option<ShardId>) {
        // No stream open: nobody to tell.
        let _ = self.inner.relocations.send(Relocation { tenant, shard });
    }

    /// Follows the catalog's placement changes (`directory`, uncached): each changed tenant's
    /// placement is read again and its streams on other shards end. Listening has started when
    /// this returns; the task runs until the notifications end or it is aborted. A resync (lost
    /// notifications) ends nothing: the tenant gate ends a stream left on the old shard.
    pub async fn follow(
        &self,
        directory: Arc<dyn TenantDirectory>,
    ) -> Result<JoinHandle<()>, AppError> {
        let mut changes = directory.subscribe().await?;
        let hubs = self.clone();
        Ok(tokio::spawn(async move {
            while let Some(change) = changes.next().await {
                let PlacementChange::Tenant(tenant) = change else {
                    continue;
                };
                let shard = match directory.placement(tenant).await {
                    Ok(placement) => placement.map(|p| p.shard),
                    Err(err) => {
                        tracing::warn!(error = ?err, "placement unreadable; ending its streams");
                        None
                    }
                };
                hubs.relocated(tenant, shard);
            }
        }))
    }

    /// Starts listening for `tenant` leaving `shard`: take it before opening the stream, so a
    /// cut-over while the stream opens is not missed.
    pub fn relocation(&self, tenant: TenantId, shard: ShardId) -> Relocated {
        Relocated {
            tenant,
            shard,
            relocations: self.inner.relocations.subscribe(),
        }
    }

    /// `stream` of `tenant` on `shard`, ending when the tenant is relocated elsewhere.
    pub fn until_relocated(
        &self,
        tenant: TenantId,
        shard: ShardId,
        stream: WatchStream,
    ) -> WatchStream {
        self.relocation(tenant, shard).ends(stream)
    }
}

/// Listens for a tenant leaving a shard, from [`ShardHubs::relocation`] on.
#[derive(Debug)]
pub struct Relocated {
    tenant: TenantId,
    shard: ShardId,
    relocations: broadcast::Receiver<Relocation>,
}

impl Relocated {
    /// `stream`, ending when the tenant is (or was, since this listener started) relocated
    /// elsewhere.
    pub fn ends(self, stream: WatchStream) -> WatchStream {
        let Self {
            tenant,
            shard,
            mut relocations,
        } = self;
        let moved = async move {
            loop {
                match relocations.recv().await {
                    Ok(r) if r.tenant == tenant && r.shard.as_ref() != Some(&shard) => return,
                    Ok(_) => {}
                    // Relocations were missed: one of them may have been this tenant's.
                    Err(broadcast::error::RecvError::Lagged(_)) => return,
                    Err(broadcast::error::RecvError::Closed) => {
                        std::future::pending::<()>().await;
                    }
                }
            }
        };
        Box::pin(stream.take_until(moved))
    }
}

/// One open stream in `rustdrive_sse_streams` (phase 7, S12), until it is dropped: the client
/// went away, the stream ended, or the node shut it down.
#[derive(Debug)]
struct OpenStream;

impl OpenStream {
    fn open() -> Self {
        metrics::gauge!(SSE_STREAMS).increment(1.0);
        Self
    }
}

impl Drop for OpenStream {
    fn drop(&mut self) {
        metrics::gauge!(SSE_STREAMS).decrement(1.0);
    }
}

/// `stream`, counted in `rustdrive_sse_streams` while it lives.
pub(crate) fn counted<S: Stream>(stream: S) -> impl Stream<Item = S::Item> {
    let open = OpenStream::open();
    stream.map(move |item| {
        let _open = &open;
        item
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use metrics_exporter_prometheus::PrometheusBuilder;
    use rustdrive_application::fakes::FakeEventBus;
    use rustdrive_application::fakes::tenant_directory::FakeTenantDirectory;
    use rustdrive_application::ports::id_gen::UuidV7Ids;
    use rustdrive_application::usecases::changes::watch::{WatchItem, WatchRequest};
    use rustdrive_domain::OrgId;
    use rustdrive_domain::shard::{Placement, PlacementEpoch, PlacementState};

    use super::*;

    #[tokio::test]
    async fn a_stream_counts_until_it_is_dropped() {
        let recorder = PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        let _guard = metrics::set_default_local_recorder(&recorder);
        let gauge = || {
            let text = handle.render();
            let line = text
                .lines()
                .find(|l| l.starts_with("rustdrive_sse_streams "));
            line.map(str::to_owned)
        };
        let a = counted(futures::stream::iter([1, 2]));
        let b = counted(futures::stream::pending::<u8>());
        assert_eq!(gauge().as_deref(), Some("rustdrive_sse_streams 2"));
        let items: Vec<_> = a.collect().await;
        assert_eq!(items, [1, 2]);
        assert_eq!(
            gauge().as_deref(),
            Some("rustdrive_sse_streams 1"),
            "collected and dropped"
        );
        drop(b);
        assert_eq!(gauge().as_deref(), Some("rustdrive_sse_streams 0"));
    }

    fn shard(id: &str) -> ShardId {
        ShardId::parse(id).unwrap()
    }

    fn hub() -> WatchHub {
        WatchHub::new(Arc::new(FakeEventBus::default()), WatchSettings::default())
    }

    fn tenant(n: u128) -> TenantId {
        TenantId::from_uuid(uuid::Uuid::from_u128(n))
    }

    /// A stream that never yields on its own: only a relocation ends it.
    fn endless() -> WatchStream {
        Box::pin(futures::stream::pending::<Result<WatchItem, AppError>>())
    }

    async fn ends(stream: &mut WatchStream) -> bool {
        tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .is_ok_and(|item| item.is_none())
    }

    #[test]
    fn each_shard_has_its_hub_and_a_single_hub_serves_every_shard() {
        let (s0, s1) = (hub(), hub());
        let hubs = ShardHubs::new([(shard("s0"), s0), (shard("s1"), s1)]);
        assert!(hubs.hub(&shard("s0")).is_some());
        assert!(hubs.hub(&shard("s2")).is_none(), "not served here");
        let single = ShardHubs::single(hub());
        assert!(single.hub(&shard("s9")).is_some());
    }

    #[tokio::test]
    async fn a_relocation_ends_only_that_tenants_streams_on_other_shards() {
        let hubs = ShardHubs::new([(shard("s0"), hub()), (shard("s1"), hub())]);
        let mut moving = hubs.until_relocated(tenant(1), shard("s0"), endless());
        let mut other = hubs.until_relocated(tenant(2), shard("s0"), endless());

        hubs.relocated(tenant(1), Some(shard("s0")));
        let still = tokio::time::timeout(Duration::from_millis(100), moving.next()).await;
        assert!(still.is_err(), "same shard: a state change, not a move");

        hubs.relocated(tenant(1), Some(shard("s1")));
        assert!(ends(&mut moving).await, "cut over to s1");
        let open = tokio::time::timeout(Duration::from_millis(100), other.next()).await;
        assert!(open.is_err(), "another tenant's stream stays open");
    }

    #[tokio::test]
    async fn the_placement_listener_ends_streams_at_cut_over() {
        let directory = Arc::new(FakeTenantDirectory::new(Arc::new(UuidV7Ids)));
        let placement = Placement {
            tenant: tenant(1),
            org: OrgId::new("org-a"),
            short_id: "abcdefabcdef".into(),
            shard: shard("s0"),
            epoch: PlacementEpoch::FIRST,
            state: PlacementState::Active,
        };
        directory.put_placement(placement.clone());
        let hubs = ShardHubs::new([(shard("s0"), hub()), (shard("s1"), hub())]);
        let task = hubs.follow(directory.clone()).await.unwrap();
        let mut stream = hubs.until_relocated(tenant(1), shard("s0"), endless());

        // Fencing changes the state, not the shard: the stream stays.
        directory.put_placement(Placement {
            state: PlacementState::Moving,
            ..placement.clone()
        });
        let still = tokio::time::timeout(Duration::from_millis(200), stream.next()).await;
        assert!(still.is_err(), "reads keep working during the fence");

        directory.put_placement(Placement {
            shard: shard("s1"),
            epoch: PlacementEpoch::FIRST.next(),
            ..placement
        });
        assert!(ends(&mut stream).await, "ended at cut-over");
        task.abort();
    }

    /// A cut-over while the stream opens (after the listener started) still ends it.
    #[tokio::test]
    async fn a_relocation_while_the_stream_opens_ends_it() {
        let hubs = ShardHubs::new([(shard("s0"), hub()), (shard("s1"), hub())]);
        let relocation = hubs.relocation(tenant(1), shard("s0"));
        hubs.relocated(tenant(1), Some(shard("s1")));
        let mut stream = relocation.ends(endless());
        assert!(ends(&mut stream).await);
    }

    #[tokio::test]
    async fn an_unreadable_placement_ends_the_tenants_streams() {
        let hubs = ShardHubs::single(hub());
        let mut stream = hubs.until_relocated(tenant(1), shard("s0"), endless());
        hubs.relocated(tenant(1), None);
        assert!(ends(&mut stream).await);
    }

    #[tokio::test]
    async fn shutdown_reaches_every_shards_hub() {
        let (s0, s1) = (hub(), hub());
        let hubs = ShardHubs::new([(shard("s0"), s0.clone()), (shard("s1"), s1.clone())]);
        hubs.shutdown();
        let world = rustdrive_application::fakes::FakeWorld::new();
        let services = Arc::new(world.services.clone());
        for hub in [s0, s1] {
            let opened = hub
                .open(
                    services.clone(),
                    world.ctx("alice"),
                    WatchRequest::default(),
                )
                .await;
            assert!(opened.is_err(), "refused after shutdown");
        }
    }
}
