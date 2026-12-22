//! The sweep's stack over the in-memory fakes: tenant A is the world's seeded tenant, tenant B
//! a second tenant row with its own keys and a personal drive for its `alice`.

use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld, test_tenant};
use rustdrive_application::ports::Clock;
use rustdrive_application::usecases::ai::testing as ai;
use rustdrive_application::usecases::thumbnails::testing as thumbnails;
use rustdrive_application::usecases::upload::testing::{provision_keys, provision_tenant_keys};
use rustdrive_domain::{
    Drive, DriveId, DriveKind, NewNode, Node, NodeId, NodeKind, NodeName, Scope, SubjectId,
    TenantId,
};
use uuid::Uuid;

use crate::seed::{chain_audit, dead_job};
use crate::support::serve;
use crate::{ADMIN_A, ALICE_A, ALICE_B, MALLORY_A, Stack};

const TENANT_B: TenantId = TenantId::from_uuid(Uuid::from_u128(0xB));

pub(crate) struct FakeStack {
    world: FakeWorld,
    base: String,
}

impl FakeStack {
    pub(crate) async fn new() -> Self {
        let mut world = FakeWorld::new();
        // Thumbnails and AI on, so their routes run their whole path for an outsider.
        thumbnails::turn_on(&mut world);
        ai::turn_on(&mut world.services.settings);
        provision_keys(&world).await;
        world.personal_drive("alice").await;
        world.personal_drive("mallory").await;
        seed_tenant_b(&world).await;

        let auth = FakeAuthenticator::default();
        auth.insert(ALICE_A, world.ctx("alice"));
        auth.insert(ADMIN_A, world.admin_ctx("root"));
        auth.insert(MALLORY_A, world.ctx("mallory"));
        let mut alice_b = world.admin_ctx("alice");
        alice_b.tenant = TENANT_B;
        assert!(alice_b.scopes.contains(&Scope::Admin));
        auth.insert(ALICE_B, alice_b);

        let base = serve(world.services.clone(), auth).await;
        Self { world, base }
    }
}

impl Stack for FakeStack {
    fn base(&self) -> &str {
        &self.base
    }

    fn tenant_a(&self) -> Uuid {
        self.world.tenant().as_uuid()
    }

    async fn seed_admin_data(&self) -> Uuid {
        let job = dead_job(&self.world.services, self.world.tenant()).await;
        // The fake audit log is fed by hand; the real one reads the events table.
        let state = self.world.uow.state().await;
        for event in state.events.events {
            self.world.audit.push_event(event);
        }
        chain_audit(&self.world.services).await;
        job
    }
}

/// Tenant B's row, keys, and `alice`'s personal drive with its root folder.
async fn seed_tenant_b(world: &FakeWorld) {
    let at = world.clock.now();
    let mut row = test_tenant(TENANT_B, at);
    row.short_id = "t1".into();
    let alice = SubjectId::new("alice");
    let drive = DriveId::from_uuid(Uuid::from_u128(0xB0));
    let root = Node::root(
        TENANT_B,
        drive,
        NewNode {
            id: NodeId::from_uuid(Uuid::from_u128(0xB1)),
            kind: NodeKind::Folder,
            name: NodeName::parse("My Drive").unwrap(),
            created_by: alice.clone(),
            at,
        },
    );
    {
        let state = world.uow.shared_state();
        let mut state = state.lock().await;
        state.tenants.tenants.insert(TENANT_B, row);
        state.drives.drives.insert(
            drive,
            Drive {
                id: drive,
                tenant: TENANT_B,
                kind: DriveKind::Personal {
                    owner: alice.clone(),
                },
                name: "My Drive".into(),
                slug: rustdrive_domain::DriveSlug::personal(drive),
                root: root.id,
                created_by: alice,
                created_at: at,
            },
        );
        state.tree.nodes.insert(root.id, root);
    }
    provision_tenant_keys(world, TENANT_B).await;
}
