//! The consistency token through the router (T10): the router checks a request's token against
//! the tenant's placement epoch, so an earlier placement's token reads the primary, and a
//! phase-7 token keeps its replica read for a tenant that never moved.

use std::sync::Arc;

use rustdrive_domain::shard::{
    Placement, PlacementEpoch, PlacementState, Shard, ShardId, short_id_for,
};
use rustdrive_domain::{OrgId, TenantId};

use crate::consistency as read_scope;
use crate::fakes::FakeWorld;
use crate::fakes::tenant_directory::FakeTenantDirectory;
use crate::tenancy::consistency::{self, ConsistencyToken, Placement as TokenPlacement};
use crate::tenancy::{ShardServices, TenantRouter};
use crate::uow::{ReadConsistency, WalPosition};

/// Routes `tenant` for a `GET` that sent `token`, as the API layer and the extractor do, and
/// returns the request's read consistency afterwards and the placement its response token names.
async fn routed(
    router: &TenantRouter,
    tenant: TenantId,
    token: &str,
) -> (ReadConsistency, PlacementEpoch) {
    let (read, placement) = routed_to(router, tenant, token).await;
    (read, placement.epoch())
}

async fn routed_to(
    router: &TenantRouter,
    tenant: TenantId,
    token: &str,
) -> (ReadConsistency, TokenPlacement) {
    let token: ConsistencyToken = token.parse().unwrap();
    let placement = TokenPlacement::default();
    let request = async {
        router.services(tenant).await.unwrap();
        read_scope::current()
    };
    let scoped = consistency::scope(Some(token.epoch), placement.clone(), request);
    let (read, _) = read_scope::scope(ReadConsistency::AtLeast(token.position), scoped).await;
    (read, placement)
}

fn at(position: u64) -> ReadConsistency {
    ReadConsistency::AtLeast(WalPosition::new(position))
}

#[tokio::test]
async fn a_phase_7_token_keeps_replica_reads_for_a_never_moved_tenant() {
    let world = FakeWorld::new();
    let router = TenantRouter::single(world.services.clone());
    let (read, epoch) = routed(&router, world.tenant(), "0/2A").await;
    assert_eq!((read, epoch), (at(0x2A), PlacementEpoch::FIRST));
    let (read, _) = routed(&router, world.tenant(), "e1:0/2A").await;
    assert_eq!(read, at(0x2A));
    // An epoch the tenant never had is another placement's.
    let (read, _) = routed(&router, world.tenant(), "e2:0/2A").await;
    assert_eq!(read, ReadConsistency::Primary);
}

#[tokio::test]
async fn a_token_from_before_a_move_reads_the_primary() {
    let world = FakeWorld::new();
    let s1 = ShardId::parse("s1").unwrap();
    let directory = Arc::new(FakeTenantDirectory::new(world.ids.clone()));
    directory.add_shard(Shard::open(s1.clone()));
    let tenant = world.tenant();
    directory.put_placement(Placement {
        tenant,
        org: OrgId::new("org-moved"),
        short_id: short_id_for(tenant),
        shard: s1.clone(),
        epoch: PlacementEpoch(2),
        state: PlacementState::Active,
    });
    let shard = ShardServices::unbound(s1.clone(), world.services.clone());
    let router = TenantRouter::new([shard], directory);

    for old in ["16/B374D848", "e1:16/B374D848"] {
        let (read, epoch) = routed(&router, tenant, old).await;
        assert_eq!(
            (read, epoch),
            (ReadConsistency::Primary, PlacementEpoch(2)),
            "{old}"
        );
    }
    let (read, epoch) = routed(&router, tenant, "e2:16/B374D848").await;
    assert_eq!((read, epoch), (at(0x16_B374_D848), PlacementEpoch(2)));
    // The response token's position is read on the tenant's shard.
    let (_, placement) = routed_to(&router, tenant, "e2:0/1").await;
    assert_eq!(placement.shard(), Some(s1));
}

#[tokio::test]
async fn a_tenant_less_key_on_a_single_shard_names_its_shard() {
    let world = FakeWorld::new();
    let router = TenantRouter::single(world.services.clone());
    let placement = TokenPlacement::default();
    let request = async {
        let kind = rustdrive_domain::shard::RoutingKeyKind::ShareLink;
        router.route(kind, "key").await.unwrap();
    };
    consistency::scope(None, placement.clone(), request).await;
    assert_eq!(placement.shard(), Some(ShardId::single()));
    assert_eq!(placement.epoch(), PlacementEpoch::FIRST);
}
