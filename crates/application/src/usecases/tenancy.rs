//! Lazy tenant provisioning (KEK and tenant secrets) and personal drives (task 3.2), placed
//! through the catalog (phase 8, decision T8). Implements [`crate::auth::TenantResolver`].
//!
//! The first request of an organization creates its tenant: a KEK and three tenant secrets
//! (convergence, locator, object; decision A8) are drawn from the KMS and stored wrapped by the
//! master key. The first request of a non-guest user creates their personal drive (decision
//! A12). Every caller is recorded as a user of the tenant (the member directory that grants
//! resolve users through), once per process and user.
//!
//! With a catalog ([`Provisioner::through_catalog`]) a new organization is placed in three
//! steps, each safe to repeat:
//!
//! 1. the catalog stores a `provisioning` placement: a fresh tenant ID and `short_id`, on the
//!    shard the placement policy picks (or the one an operator pre-placed the organization on);
//!    concurrent first requests on every node get the one placement the catalog kept;
//! 2. that shard stores the tenant, its first KEK and `tenant.created` in one transaction (its
//!    residency becomes `active` with the tenant row, migration 1105);
//! 3. the catalog marks the placement `active`.
//!
//! A request that finds the placement still `provisioning` (a crash between the steps, a
//! concurrent first request, an operator pre-placement) runs steps 2 and 3 again; a shard that
//! already holds the tenant skips step 2. Without a catalog ([`Provisioner::new`]: one shard,
//! the single-database form until the router routes through the catalog) the shard alone
//! decides.
//!
//! Every step is safe under concurrent first requests: key material is generated outside any
//! transaction, and the insert is decided by unique indexes ([`TenantDirectory::provision`],
//! [`TenantRepo::insert_if_absent`], [`DriveRepo::insert_if_absent`]); the losers' candidates
//! are dropped.
//!
//! [`TenantRepo::insert_if_absent`]: crate::ports::TenantRepo::insert_if_absent
//! [`DriveRepo::insert_if_absent`]: crate::ports::DriveRepo::insert_if_absent

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::shard::{Placement, PlacementPolicy, PlacementState, short_id_for};
use rustdrive_domain::{
    Cipher, Drive, DriveId, DriveKind, DriveSlug, EventKind, JobId, KekState, KekVersion, NewEvent,
    NodeId, ObjectRef, OrgId, SubjectId, Tenant, TenantId, TenantKek,
};
use tracing::Instrument;

use crate::auth::{Caller, TenantResolver};
use crate::error::AppError;
use crate::outbox::tuples::{enqueue, new_drive, writes};
use crate::outbox::undo::KeepDrive;
use crate::ports::kms::{KeyMaterial, KmsKeyId};
use crate::ports::tenant_directory::TenantDirectory;
use crate::quota;
use crate::tenancy::TenantRouter;
use crate::usecases::Services;

/// Length of KEKs and tenant secrets in bytes.
pub const SECRET_LEN: usize = 32;

/// Name of every new personal drive (and of its root folder).
pub const PERSONAL_DRIVE_NAME: &str = "My Drive";

/// Where new organizations are placed: the catalog and its placement policy (T8).
#[derive(Debug, Clone)]
pub struct PlacementCatalog {
    pub directory: Arc<dyn TenantDirectory>,
    /// The policy for an organization no operator pre-placed (`tenancy.placement`).
    pub policy: PlacementPolicy,
}

/// Resolves an organization to its tenant, provisioning the tenant and the caller's personal
/// drive on first use.
#[derive(Debug, Clone)]
pub struct Provisioner {
    router: Arc<TenantRouter>,
    /// `None`: the router's one shard decides alone.
    catalog: Option<PlacementCatalog>,
    /// The KMS master key that wraps new tenants' KEKs and secrets (`kms.key_id`).
    master_key: KmsKeyId,
    /// Users this process has recorded in the member directory already.
    known: moka::sync::Cache<(TenantId, SubjectId), ()>,
}

/// How many recorded users a process remembers, and for how long; a forgotten one costs one
/// idempotent insert on their next request.
const KNOWN_USERS: u64 = 100_000;
const KNOWN_FOR: Duration = Duration::from_hours(1);

impl Provisioner {
    /// Provisions on the one shard `services` serve, without a catalog.
    pub fn new(services: &Services, master_key: KmsKeyId) -> Self {
        let router = TenantRouter::single(services.clone());
        Self::build(Arc::new(router), None, master_key)
    }

    /// Places new organizations through `catalog` and provisions each on the router's shard of
    /// its placement. `router` must route by the same directory.
    pub fn through_catalog(
        router: Arc<TenantRouter>,
        catalog: PlacementCatalog,
        master_key: KmsKeyId,
    ) -> Self {
        Self::build(router, Some(catalog), master_key)
    }

    fn build(
        router: Arc<TenantRouter>,
        catalog: Option<PlacementCatalog>,
        master_key: KmsKeyId,
    ) -> Self {
        Self {
            router,
            catalog,
            master_key,
            known: moka::sync::Cache::builder()
                .max_capacity(KNOWN_USERS)
                .time_to_live(KNOWN_FOR)
                .build(),
        }
    }

    /// Records `user` as a user of `tenant` (the member directory), once per process.
    pub async fn ensure_user(&self, tenant: TenantId, user: &SubjectId) -> Result<(), AppError> {
        let key = (tenant, user.clone());
        if self.known.contains_key(&key) {
            return Ok(());
        }
        let services = self.router.services(tenant).await?;
        let mut tx = services.uow.begin().await?;
        tx.members()
            .record(tenant, user, services.clock.now())
            .await?;
        tx.commit().await?;
        self.known.insert(key, ());
        Ok(())
    }

    /// The tenant of `org`, created with its first KEK if it does not exist yet.
    pub async fn ensure_tenant(
        &self,
        org: &OrgId,
        actor: &SubjectId,
    ) -> Result<TenantId, AppError> {
        match &self.catalog {
            Some(catalog) => self.ensure_placed(catalog, org, actor).await,
            None => self.ensure_on_sole_shard(org, actor).await,
        }
    }

    /// The personal drive of `owner`, created with its root folder if it does not exist yet,
    /// and in force in the graph: the owner can open it as soon as this returns.
    ///
    /// The creation runs in its own task, so it finishes even when the request that started it
    /// is dropped (its client disconnected): dropped between the commit and the relationship
    /// delivery, it would leave the drive without its relationships until the relay took them
    /// over after the claim lease. A request that finds a drive created moments ago, by a
    /// concurrent first request here or on another node, waits for its relationships too.
    pub async fn ensure_personal_drive(
        &self,
        tenant: TenantId,
        owner: &SubjectId,
    ) -> Result<Drive, AppError> {
        let services = self.router.services(tenant).await?;
        let mut tx = services.uow.begin().await?;
        let found = tx.drives().personal(tenant, owner).await?;
        drop(tx);
        if let Some(drive) = found {
            in_force(&services, &drive).await?;
            return Ok(drive);
        }
        let owner = owner.clone();
        let creation = async move { create_personal_drive(&services, tenant, &owner).await };
        let drive = tokio::spawn(creation.in_current_span())
            .await
            .map_err(|err| AppError::internal(format!("personal drive creation: {err}")))??;
        // The commit ran in the task, outside the request's consistency scope.
        crate::consistency::note_commit();
        Ok(drive)
    }

    /// Records `caller` as a user of `tenant`, which exists, and gives them their personal
    /// drive if their roles get one. Both writes run on the tenant's own (gated) unit of work.
    pub async fn admit(&self, caller: &Caller, tenant: TenantId) -> Result<(), AppError> {
        self.ensure_user(tenant, &caller.subject).await?;
        let gets_personal_drive = caller.roles.iter().any(|r| r.has_personal_drive());
        if gets_personal_drive {
            self.ensure_personal_drive(tenant, &caller.subject).await?;
        }
        Ok(())
    }

    /// The organization's placement, created if missing (step 1), and completed while it is
    /// `provisioning` (steps 2 and 3).
    async fn ensure_placed(
        &self,
        catalog: &PlacementCatalog,
        org: &OrgId,
        actor: &SubjectId,
    ) -> Result<TenantId, AppError> {
        let placement = match catalog.directory.by_org(org).await? {
            Some(placement) => placement,
            None => catalog.directory.provision(org, &catalog.policy).await?,
        };
        if placement.state == PlacementState::Provisioning {
            self.complete(catalog.directory.as_ref(), &placement, actor)
                .await?;
        }
        Ok(placement.tenant)
    }

    /// Steps 2 and 3 of a `provisioning` placement. The shard is reached without a tenant
    /// binding: until step 2 commits it holds no residency for the tenant, so its gate would
    /// refuse a bound transaction.
    async fn complete(
        &self,
        directory: &dyn TenantDirectory,
        placement: &Placement,
        actor: &SubjectId,
    ) -> Result<(), AppError> {
        let shard = self
            .router
            .shard(&placement.shard)
            .ok_or_else(AppError::shard_unavailable)?;
        let services = shard.shard_wide();
        if !holds(services, placement.tenant).await? {
            let short_id = placement.short_id.clone();
            let candidate = self
                .new_tenant(services, placement.tenant, short_id, &placement.org)
                .await?;
            let stored = create_placed(services, candidate, actor).await?;
            if stored != placement.tenant {
                // Never guessed: the catalog rebuild reports such a pair for an operator.
                return Err(AppError::internal(
                    "the placed shard holds the organization under another tenant",
                ));
            }
        }
        directory.activate(placement.tenant).await
    }

    /// Without a catalog: the shard's unique index on the organization decides.
    async fn ensure_on_sole_shard(
        &self,
        org: &OrgId,
        actor: &SubjectId,
    ) -> Result<TenantId, AppError> {
        let shard = self
            .router
            .shards()
            .next()
            .ok_or_else(AppError::shard_unavailable)?;
        let services = shard.shard_wide();
        let mut tx = services.uow.begin().await?;
        if let Some(tenant) = tx.tenants().find_by_org(org).await? {
            return Ok(tenant.id);
        }
        drop(tx);
        let id = TenantId::from_uuid(services.ids.next());
        let candidate = self.new_tenant(services, id, short_id_for(id), org).await?;
        create(services, candidate, actor).await
    }

    /// A new tenant `id` of `org` with the object-key prefix `short_id` and its first KEK, with
    /// fresh key material wrapped by the master key. Through the catalog, `short_id` is the
    /// placement's, which the catalog keeps unique across shards.
    async fn new_tenant(
        &self,
        services: &Services,
        id: TenantId,
        short_id: String,
        org: &OrgId,
    ) -> Result<(Tenant, TenantKek), AppError> {
        let at = services.clock.now();
        let tenant = Tenant {
            id,
            org: org.clone(),
            name: org.as_str().to_owned(),
            short_id,
            cipher: Cipher::default(),
            kms_key_id: self.master_key.0.clone(),
            convergence_secret_wrapped: self.wrapped_secret(services).await?,
            locator_secret_wrapped: self.wrapped_secret(services).await?,
            object_secret_wrapped: self.wrapped_secret(services).await?,
            quota_bytes: None,
            created_at: at,
        };
        let kek = TenantKek {
            tenant: id,
            version: KekVersion::FIRST,
            wrapped: Some(self.wrapped_secret(services).await?),
            kms_key_id: self.master_key.0.clone(),
            state: KekState::Active,
            created_at: at,
        };
        Ok((tenant, kek))
    }

    /// Fresh random key material from the KMS, wrapped by the master key. The plaintext is
    /// dropped (and overwritten) before this returns.
    async fn wrapped_secret(&self, services: &Services) -> Result<Vec<u8>, AppError> {
        let secret: KeyMaterial = services.kms.random(SECRET_LEN).await?;
        services.kms.wrap(&self.master_key, &secret).await
    }
}

/// Whether the shard of `services` holds `tenant` already.
async fn holds(services: &Services, tenant: TenantId) -> Result<bool, AppError> {
    let mut tx = services.uow.begin().await?;
    Ok(tx.tenants().get(tenant).await?.is_some())
}

/// Stores the tenant, its KEK, its quota rows (with its first plan sync queued) and
/// `tenant.created` unless the shard holds a tenant of the organization already, and returns the stored tenant's ID. The store answers with our
/// candidate only when it kept it; otherwise a concurrent first request's tenant won and ours
/// is dropped.
async fn create(
    services: &Services,
    (tenant, kek): (Tenant, TenantKek),
    actor: &SubjectId,
) -> Result<TenantId, AppError> {
    let mut tx = services.uow.begin().await?;
    let stored = tx.tenants().insert_if_absent(&tenant).await?;
    if stored != tenant {
        return Ok(stored.id);
    }
    tx.tenants().insert_kek(&kek).await?;
    let job = JobId::from_uuid(services.ids.next());
    let settings = &services.settings.quotas;
    quota::init_tenant(tx.as_mut(), settings, (tenant.id, job), tenant.created_at).await?;
    let event = NewEvent::new(tenant.id, EventKind::TenantCreated, Some(actor.clone()))
        .field("org", tenant.org.as_str())
        .field("kek_version", kek.version.0);
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(tenant.id)
}

/// Step 2 of a placement: [`create`] with the placement's tenant ID and `short_id`. Requests
/// completing one placement at once insert the same ID, and the shard arbitrates only on the
/// organization, so a loser can fail on the tenant's other unique indexes instead (ID,
/// `short_id`). A failure after which the shard holds the tenant is that race, lost to a
/// request that stored it; any other failure stands.
async fn create_placed(
    services: &Services,
    candidate: (Tenant, TenantKek),
    actor: &SubjectId,
) -> Result<TenantId, AppError> {
    let id = candidate.0.id;
    match create(services, candidate, actor).await {
        Ok(stored) => Ok(stored),
        Err(err) if holds(services, id).await.unwrap_or(false) => {
            tracing::debug!(error = %err, tenant = %id, "a concurrent request stored the placed tenant");
            Ok(id)
        }
        Err(err) => Err(err),
    }
}

/// Creates the personal drive of `owner` with its root folder and delivers its relationships,
/// unless a concurrent request created it first.
async fn create_personal_drive(
    services: &Services,
    tenant: TenantId,
    owner: &SubjectId,
) -> Result<Drive, AppError> {
    let mut tx = services.uow.begin().await?;
    let id = DriveId::from_uuid(services.ids.next());
    let drive = Drive {
        id,
        tenant,
        kind: DriveKind::Personal {
            owner: owner.clone(),
        },
        name: PERSONAL_DRIVE_NAME.to_owned(),
        // Never a bucket: the owner reaches it as `personal` (decision C6 of D-4a.6).
        slug: DriveSlug::personal(id),
        root: NodeId::from_uuid(services.ids.next()),
        created_by: owner.clone(),
        created_at: services.clock.now(),
    };
    if !tx.drives().insert_if_absent(&drive).await? {
        drop(tx);
        let drive = existing_personal_drive(services, tenant, owner).await?;
        in_force(services, &drive).await?;
        return Ok(drive);
    }
    tx.events().append(&drive_created(&drive)).await?;
    let pending = enqueue(tx.as_mut(), writes(new_drive(&drive)?)).await?;
    tx.commit().await?;
    services
        .relationships
        .deliver(tenant, &pending, &KeepDrive)
        .await?;
    Ok(drive)
}

/// Waits until the relationships of `drive` still pending in the outbox reached the graph, or
/// delivers them itself. Only a drive younger than the claim lease can still have them pending
/// on the request path; older ones are the relay's, so the lookup stays off most requests.
async fn in_force(services: &Services, drive: &Drive) -> Result<(), AppError> {
    let relationships = &services.relationships;
    if drive.created_at + relationships.timing().lease <= services.clock.now() {
        return Ok(());
    }
    let mut tx = services.uow.begin().await?;
    let object = ObjectRef::drive(drive.tenant, drive.id);
    let pending = tx.outbox().pending_for(drive.tenant, object).await?;
    drop(tx);
    if pending.is_empty() {
        return Ok(());
    }
    relationships
        .deliver_in_force(drive.tenant, &pending, &KeepDrive)
        .await
}

async fn existing_personal_drive(
    services: &Services,
    tenant: TenantId,
    owner: &SubjectId,
) -> Result<Drive, AppError> {
    let mut tx = services.uow.begin().await?;
    tx.drives()
        .personal(tenant, owner)
        .await?
        .ok_or_else(|| AppError::internal("the concurrently created personal drive vanished"))
}

#[async_trait]
impl TenantResolver for Provisioner {
    async fn resolve(&self, caller: &Caller) -> Result<TenantId, AppError> {
        let tenant = self.ensure_tenant(&caller.org, &caller.subject).await?;
        self.admit(caller, tenant).await?;
        Ok(tenant)
    }
}

/// The `drive.created` event of a new drive.
pub(crate) fn drive_created(drive: &Drive) -> NewEvent {
    let kind = match drive.kind {
        DriveKind::Personal { .. } => "personal",
        DriveKind::Shared => "shared",
    };
    NewEvent::new(
        drive.tenant,
        EventKind::DriveCreated,
        Some(drive.created_by.clone()),
    )
    .field("kind", kind)
    .field("name", drive.name.as_str())
    .field("root", drive.root.to_string())
    .drive(drive.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    use rustdrive_domain::Role;

    use rustdrive_domain::{BulkCheck, Check, Lookup, RelationshipBatch};

    use crate::fakes::{FakeRebac, FakeWorld};
    use crate::outbox::{DeliveryTiming, Relationships};
    use crate::ports::{Decision, Kms, LookupPage, RebacError, RebacPort, ResourcePage};

    fn provisioner(world: &FakeWorld) -> Provisioner {
        Provisioner::new(&world.services, KmsKeyId("fake-master".into()))
    }

    fn caller(org: &str, subject: &str, roles: &[Role]) -> Caller {
        Caller {
            org: OrgId::new(org),
            subject: SubjectId::new(subject),
            roles: roles.iter().copied().collect::<BTreeSet<_>>(),
        }
    }

    #[tokio::test]
    async fn first_request_creates_the_tenant_its_kek_and_a_personal_drive() {
        let world = FakeWorld::new();
        let p = provisioner(&world);

        let tenant = p
            .resolve(&caller("acme", "alice", &[Role::Member]))
            .await
            .unwrap();

        let state = world.uow.state().await;
        let stored = &state.tenants.tenants[&tenant];
        assert_eq!(stored.org, OrgId::new("acme"));
        assert_eq!(stored.kms_key_id, "fake-master");
        let secrets = [
            &stored.convergence_secret_wrapped,
            &stored.locator_secret_wrapped,
            &stored.object_secret_wrapped,
        ];
        assert!(secrets.iter().all(|s| s.starts_with(b"fake:fake-master:")));
        assert!(secrets[0] != secrets[1] && secrets[1] != secrets[2]);
        let kek = &state.tenants.keks[&(tenant, KekVersion::FIRST)];
        assert_eq!(kek.state, KekState::Active);
        let drive = state
            .drives
            .drives
            .values()
            .find(|d| d.tenant == tenant)
            .unwrap();
        assert!(drive.is_personal_of(&SubjectId::new("alice")));
        assert!(state.tree.nodes[&drive.root].is_root());
        assert_eq!(world.uow.events_of(EventKind::TenantCreated).await.len(), 1);
        assert_eq!(world.uow.events_of(EventKind::DriveCreated).await.len(), 1);
    }

    /// A graph whose writes wait until `open` hands out a permit, after telling `entered`.
    #[derive(Debug)]
    struct GatedGraph {
        inner: Arc<FakeRebac>,
        entered: tokio::sync::Notify,
        open: tokio::sync::Semaphore,
    }

    #[async_trait]
    impl RebacPort for GatedGraph {
        async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
            self.inner.check(check).await
        }

        async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
            self.inner.check_bulk(checks).await
        }

        async fn lookup_resources(
            &self,
            lookup: &Lookup,
            page: &LookupPage,
        ) -> Result<ResourcePage, RebacError> {
            self.inner.lookup_resources(lookup, page).await
        }

        async fn write(&self, batch: &RelationshipBatch) -> Result<(), RebacError> {
            self.entered.notify_one();
            let _permit = self.open.acquire().await;
            self.inner.write(batch).await
        }
    }

    fn gated_graph(world: &FakeWorld) -> Arc<GatedGraph> {
        Arc::new(GatedGraph {
            inner: world.rebac.clone(),
            entered: tokio::sync::Notify::new(),
            open: tokio::sync::Semaphore::new(0),
        })
    }

    /// A provisioner whose relationship writes go through `graph`.
    fn gated_provisioner(world: &FakeWorld, graph: &Arc<GatedGraph>) -> Provisioner {
        let mut services = world.services.clone();
        services.relationships =
            Relationships::new(graph.clone(), world.uow.clone(), DeliveryTiming::default());
        Provisioner::new(&services, KmsKeyId("fake-master".into()))
    }

    async fn personal_drive_of(world: &FakeWorld, owner: &str) -> Drive {
        let state = world.uow.state().await;
        state
            .drives
            .drives
            .values()
            .find(|d| d.is_personal_of(&SubjectId::new(owner)))
            .cloned()
            .expect("the personal drive committed")
    }

    /// A first request dropped while its personal drive's relationships are on their way to
    /// the graph (its client went away) still delivers them: the next request must not find
    /// the drive in the database without the owner's access to it.
    #[tokio::test]
    async fn a_new_tenant_gets_its_quota_rows_and_its_first_plan_sync() {
        let mut world = FakeWorld::new();
        let plans = &mut world.services.settings.quotas.plans;
        let free = rustdrive_domain::PlanName::parse("free").unwrap();
        plans.insert(
            free.clone(),
            crate::quota::PlanLimits {
                storage_bytes: 1000,
            },
        );
        let p = provisioner(&world);

        let tenant = p
            .resolve(&caller("acme", "alice", &[Role::Member]))
            .await
            .unwrap();

        let state = world.uow.state().await;
        let row = &state.usage.tenants[&tenant];
        assert_eq!((row.logical, row.reserved), (0, 0));
        assert!(
            row.reconciled_at.is_some(),
            "a new tenant is exact from the start"
        );
        assert_eq!(row.plan, Some(free));
        assert_eq!(
            row.plan_status,
            Some(rustdrive_domain::PlanStatus::Fallback)
        );
        assert_eq!(row.limit(), Some(1000));
        assert_eq!(row.synced_at, None);
        let syncs: Vec<_> = state
            .jobs
            .jobs
            .values()
            .filter(|j| j.tenant == tenant && j.kind == crate::quota::PLAN_SYNC_TENANT_KIND)
            .collect();
        assert_eq!(syncs.len(), 1, "the first plan sync is queued");
    }

    #[tokio::test]
    async fn a_dropped_first_request_still_delivers_the_personal_drive() {
        let world = FakeWorld::new();
        let graph = gated_graph(&world);
        let p = gated_provisioner(&world, &graph);
        let alice = caller("acme", "alice", &[Role::Member]);

        tokio::select! {
            resolved = p.resolve(&alice) => panic!("resolved past a closed graph: {resolved:?}"),
            () = graph.entered.notified() => {}
        }
        graph.open.add_permits(1);

        let tuples = new_drive(&personal_drive_of(&world, "alice").await).unwrap();
        let delivered = async {
            while !tuples.iter().all(|t| world.rebac.contains(t)) {
                tokio::task::yield_now().await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), delivered)
            .await
            .expect("the personal drive's relationships reached the graph");
    }

    /// A request that finds the personal drive a concurrent first request just committed
    /// answers only once the drive's relationships reached the graph, so it never lists the
    /// owner's drives without their personal drive.
    #[tokio::test]
    async fn a_concurrent_first_request_waits_for_the_personal_drive_relationships() {
        let world = FakeWorld::new();
        let graph = gated_graph(&world);
        let p = gated_provisioner(&world, &graph);
        let alice = caller("acme", "alice", &[Role::Member]);

        let first = tokio::spawn({
            let (p, alice) = (p.clone(), alice.clone());
            async move { p.resolve(&alice).await }
        });
        graph.entered.notified().await;
        let second = tokio::spawn({
            let (p, alice) = (p.clone(), alice.clone());
            async move { p.resolve(&alice).await }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            !second.is_finished(),
            "answered before the drive was in force"
        );

        graph.open.add_permits(1);
        let tenant = second.await.unwrap().unwrap();
        let drive = personal_drive_of(&world, "alice").await;
        assert!(
            new_drive(&drive)
                .unwrap()
                .iter()
                .all(|t| world.rebac.contains(t))
        );
        assert_eq!(first.await.unwrap().unwrap(), tenant);
    }

    #[tokio::test]
    async fn wrapped_secrets_unwrap_to_32_bytes() {
        let world = FakeWorld::new();
        let p = provisioner(&world);
        let tenant = p
            .ensure_tenant(&OrgId::new("acme"), &SubjectId::new("a"))
            .await;
        let state = world.uow.state().await;
        let stored = &state.tenants.tenants[&tenant.unwrap()];
        let key = KmsKeyId(stored.kms_key_id.clone());
        let plain = world
            .kms
            .unwrap(&key, &stored.object_secret_wrapped)
            .await
            .unwrap();
        assert_eq!(plain.expose().len(), SECRET_LEN);
    }

    #[tokio::test]
    async fn later_requests_reuse_the_tenant_and_the_drive() {
        let world = FakeWorld::new();
        let p = provisioner(&world);
        let alice = caller("acme", "alice", &[Role::Member]);

        let first = p.resolve(&alice).await.unwrap();
        let second = p.resolve(&alice).await.unwrap();
        let bob = p
            .resolve(&caller("acme", "bob", &[Role::Admin]))
            .await
            .unwrap();

        assert_eq!(first, second);
        assert_eq!(first, bob);
        let state = world.uow.state().await;
        let drives = state.drives.drives.values().filter(|d| d.tenant == first);
        assert_eq!(drives.count(), 2);
        assert_eq!(world.uow.events_of(EventKind::TenantCreated).await.len(), 1);
    }

    #[tokio::test]
    async fn guests_get_a_tenant_but_no_personal_drive() {
        let world = FakeWorld::new();
        let p = provisioner(&world);

        let tenant = p
            .resolve(&caller("acme", "gina", &[Role::Guest]))
            .await
            .unwrap();

        let state = world.uow.state().await;
        assert!(state.tenants.tenants.contains_key(&tenant));
        assert!(!state.drives.drives.values().any(|d| d.tenant == tenant));
    }

    #[tokio::test]
    async fn callers_without_any_role_get_no_personal_drive() {
        let world = FakeWorld::new();
        let tenant = provisioner(&world)
            .resolve(&caller("acme", "nobody", &[]))
            .await
            .unwrap();
        let state = world.uow.state().await;
        assert!(!state.drives.drives.values().any(|d| d.tenant == tenant));
    }

    #[tokio::test]
    async fn concurrent_first_requests_create_one_tenant_and_one_drive() {
        let world = FakeWorld::new();
        let p = provisioner(&world);
        let alice = caller("acme", "alice", &[Role::Member]);

        let tasks: Vec<_> = (0..10)
            .map(|_| {
                let (p, alice) = (p.clone(), alice.clone());
                tokio::spawn(async move { p.resolve(&alice).await })
            })
            .collect();
        let mut tenants = BTreeSet::new();
        for t in tasks {
            tenants.insert(t.await.unwrap().unwrap());
        }

        assert_eq!(tenants.len(), 1);
        let tenant = *tenants.first().unwrap();
        let state = world.uow.state().await;
        assert_eq!(
            state
                .tenants
                .tenants
                .values()
                .filter(|t| t.org.as_str() == "acme")
                .count(),
            1
        );
        let drives = state.drives.drives.values().filter(|d| d.tenant == tenant);
        assert_eq!(drives.count(), 1);
    }

    /// Every caller, guests included, becomes a user of the tenant that grants can name; the
    /// directory is written once per process and user.
    #[tokio::test]
    async fn callers_are_recorded_in_the_member_directory_once() {
        let world = FakeWorld::new();
        let p = provisioner(&world);
        let tenant = p
            .resolve(&caller("acme", "gina", &[Role::Guest]))
            .await
            .unwrap();
        p.resolve(&caller("acme", "alice", &[Role::Member]))
            .await
            .unwrap();
        let first_seen = world.uow.state().await.members.users[&(tenant, SubjectId::new("gina"))];
        world.clock.advance(std::time::Duration::from_secs(5));
        world.uow.fail_next_commit();
        p.resolve(&caller("acme", "gina", &[Role::Guest]))
            .await
            .expect("a known user needs no write");

        let state = world.uow.state().await;
        let users: Vec<&str> = state
            .members
            .users
            .keys()
            .map(|(_, s)| s.as_str())
            .collect();
        assert_eq!(users, ["alice", "gina"]);
        assert_eq!(
            state.members.users[&(tenant, SubjectId::new("gina"))],
            first_seen
        );
    }

    #[test]
    fn short_ids_are_the_random_tail_of_the_tenant_id() {
        let id = TenantId::from_uuid(uuid::Uuid::from_u128(
            0x0123_4567_89ab_cdef_0011_2233_4455_6677,
        ));
        assert_eq!(short_id_for(id), "223344556677");
    }
}

/// Placement through the catalog (phase 8, T8): two fake shards behind a fake catalog.
#[cfg(test)]
mod placement_tests {
    use super::*;
    use std::collections::BTreeSet;

    use rustdrive_domain::Role;
    use rustdrive_domain::shard::{Shard, ShardId, ShardState};

    use crate::fakes::tenant_directory::FakeTenantDirectory;
    use crate::fakes::{FakeIds, FakeWorld};
    use crate::tenancy::{DirectoryCache, ShardServices};

    fn s(id: &str) -> ShardId {
        ShardId::parse(id).unwrap()
    }

    fn member(org: &str, subject: &str) -> Caller {
        Caller {
            org: OrgId::new(org),
            subject: SubjectId::new(subject),
            roles: BTreeSet::from([Role::Member]),
        }
    }

    /// Shards `s0` and `s1`, each a fake world, and the catalog that places tenants on them.
    struct Cluster {
        shards: [FakeWorld; 2],
        catalog: Arc<FakeTenantDirectory>,
    }

    impl Cluster {
        fn new(shards: [Shard; 2]) -> Self {
            // Tenant IDs apart from the IDs the shards draw.
            let ids = FakeIds::default();
            ids.continue_after(0x10_0000);
            let catalog = Arc::new(FakeTenantDirectory::new(Arc::new(ids)));
            for shard in shards {
                catalog.add_shard(shard);
            }
            Self {
                shards: [FakeWorld::new(), FakeWorld::new()],
                catalog,
            }
        }

        fn open() -> Self {
            Self::new([Shard::open(s("s0")), Shard::open(s("s1"))])
        }

        /// One node: its own placement cache in front of the shared catalog.
        fn node(&self) -> Provisioner {
            let directory: Arc<dyn TenantDirectory> =
                Arc::new(DirectoryCache::new(self.catalog.clone()));
            let shards = ["s0", "s1"]
                .iter()
                .zip(&self.shards)
                .map(|(id, world)| ShardServices::unbound(s(id), world.services.clone()));
            let router = Arc::new(TenantRouter::new(shards, directory.clone()));
            let catalog = PlacementCatalog {
                directory,
                policy: PlacementPolicy::LeastTenants,
            };
            Provisioner::through_catalog(router, catalog, KmsKeyId("fake-master".into()))
        }

        fn world(&self, shard: &ShardId) -> &FakeWorld {
            &self.shards[usize::from(shard == &s("s1"))]
        }

        async fn placement(&self, org: &str) -> Placement {
            self.catalog
                .by_org(&OrgId::new(org))
                .await
                .unwrap()
                .expect("a placement")
        }

        /// The tenants of `org` on each shard.
        async fn tenants_of(&self, org: &str) -> [usize; 2] {
            let mut counts = [0; 2];
            for (count, world) in counts.iter_mut().zip(&self.shards) {
                let state = world.uow.state().await;
                *count = state
                    .tenants
                    .tenants
                    .values()
                    .filter(|t| t.org.as_str() == org)
                    .count();
            }
            counts
        }

        /// `tenant.created` events on both shards.
        async fn created_events(&self) -> usize {
            let mut total = 0;
            for world in &self.shards {
                total += world.uow.events_of(EventKind::TenantCreated).await.len();
            }
            total
        }

        /// Places `n` organizations on `shard` directly in the catalog.
        async fn seed(&self, shard: &str, n: usize) {
            for i in 0..n {
                let org = OrgId::new(format!("seed-{shard}-{i}"));
                let policy = PlacementPolicy::Shard(s(shard));
                self.catalog.provision(&org, &policy).await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn a_new_tenant_lives_on_its_placed_shard_and_its_placement_turns_active() {
        let cluster = Cluster::open();
        let tenant = cluster
            .node()
            .resolve(&member("acme", "alice"))
            .await
            .unwrap();

        let placement = cluster.placement("acme").await;
        assert_eq!(placement.tenant, tenant);
        assert_eq!(placement.state, PlacementState::Active);
        let world = cluster.world(&placement.shard);
        let state = world.uow.state().await;
        let stored = &state.tenants.tenants[&tenant];
        assert_eq!(stored.short_id, placement.short_id);
        assert_eq!(
            state.tenants.keks[&(tenant, KekVersion::FIRST)].tenant,
            tenant
        );
        assert!(state.drives.drives.values().any(|d| d.tenant == tenant));
        drop(state);
        assert_eq!(cluster.tenants_of("acme").await.iter().sum::<usize>(), 1);
        assert_eq!(cluster.created_events().await, 1);
    }

    /// 10 tenants on `s0` (weight 1) against 10 on `s1` (weight 2): `s1` is the emptier.
    #[tokio::test]
    async fn placement_weighs_each_shards_tenants() {
        let cluster = Cluster::new([
            Shard::open(s("s0")),
            Shard {
                weight: 2,
                ..Shard::open(s("s1"))
            },
        ]);
        cluster.seed("s0", 10).await;
        cluster.seed("s1", 10).await;

        cluster
            .node()
            .resolve(&member("acme", "alice"))
            .await
            .unwrap();

        assert_eq!(cluster.placement("acme").await.shard, s("s1"));
        assert_eq!(cluster.tenants_of("acme").await, [0, 1]);
    }

    #[tokio::test]
    async fn a_closed_or_draining_shard_is_never_chosen() {
        for closed in [
            Shard {
                accepts_tenants: false,
                ..Shard::open(s("s1"))
            },
            Shard {
                state: ShardState::Draining,
                ..Shard::open(s("s1"))
            },
        ] {
            let cluster = Cluster::new([Shard::open(s("s0")), closed]);
            cluster.seed("s0", 10).await;
            let node = cluster.node();
            for org in ["a", "b", "c"] {
                node.resolve(&member(org, "alice")).await.unwrap();
                assert_eq!(cluster.placement(org).await.shard, s("s0"));
            }
        }
    }

    /// An operator pre-placed the organization on a shard closed to the policy: its first
    /// request provisions it there.
    #[tokio::test]
    async fn a_pre_placed_organization_is_provisioned_on_its_shard() {
        let cluster = Cluster::new([
            Shard::open(s("s0")),
            Shard {
                accepts_tenants: false,
                ..Shard::open(s("s1"))
            },
        ]);
        let policy = PlacementPolicy::Shard(s("s1"));
        let placed = cluster
            .catalog
            .provision(&OrgId::new("acme"), &policy)
            .await
            .unwrap();

        let tenant = cluster
            .node()
            .resolve(&member("acme", "alice"))
            .await
            .unwrap();

        assert_eq!(tenant, placed.tenant);
        assert_eq!(cluster.tenants_of("acme").await, [0, 1]);
        let placement = cluster.placement("acme").await;
        assert_eq!(placement.state, PlacementState::Active);
        assert_eq!(placement.shard, s("s1"));
    }

    /// Ten concurrent first requests, half on each of two nodes, for two users.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_first_requests_on_two_nodes_create_one_tenant() {
        let cluster = Cluster::open();
        let nodes = [cluster.node(), cluster.node()];
        let requests = (0..10).map(|i| {
            let node = nodes[i % 2].clone();
            let caller = member("acme", ["alice", "bob"][i / 5]);
            tokio::spawn(async move { node.resolve(&caller).await })
        });
        let tenants: BTreeSet<TenantId> = futures::future::join_all(requests)
            .await
            .into_iter()
            .map(|joined| joined.unwrap().unwrap())
            .collect();

        assert_eq!(tenants.len(), 1);
        let tenant = *tenants.first().unwrap();
        assert_eq!(cluster.tenants_of("acme").await.iter().sum::<usize>(), 1);
        assert_eq!(cluster.created_events().await, 1);
        let placement = cluster.placement("acme").await;
        assert_eq!(placement.state, PlacementState::Active);
        let state = cluster.world(&placement.shard).uow.state().await;
        let owners: Vec<_> = state
            .drives
            .drives
            .values()
            .filter(|d| d.tenant == tenant)
            .map(|d| match &d.kind {
                DriveKind::Personal { owner } => owner.as_str().to_owned(),
                DriveKind::Shared => "shared".to_owned(),
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        assert_eq!(owners, ["alice", "bob"]);
        let drives = state.drives.drives.values().filter(|d| d.tenant == tenant);
        assert_eq!(drives.count(), 2);
    }

    /// The shard commit fails after the catalog stored the placement (a crash between steps 1
    /// and 2): the next request completes the tenant.
    #[tokio::test]
    async fn a_placement_left_provisioning_is_completed_by_the_next_request() {
        let cluster = Cluster::new([
            Shard::open(s("s0")),
            Shard {
                accepts_tenants: false,
                ..Shard::open(s("s1"))
            },
        ]);
        let node = cluster.node();
        cluster.shards[0].uow.fail_next_commit();

        node.resolve(&member("acme", "alice")).await.unwrap_err();
        let placement = cluster.placement("acme").await;
        assert_eq!(placement.state, PlacementState::Provisioning);
        assert_eq!(cluster.tenants_of("acme").await, [0, 0]);

        let tenant = node.resolve(&member("acme", "alice")).await.unwrap();
        assert_eq!(tenant, placement.tenant);
        assert_eq!(cluster.tenants_of("acme").await, [1, 0]);
        assert_eq!(cluster.created_events().await, 1);
        assert_eq!(
            cluster.placement("acme").await.state,
            PlacementState::Active
        );
    }

    /// The shard holds the tenant but the catalog never heard (a crash between steps 2 and
    /// 3): the next request only marks the placement active.
    #[tokio::test]
    async fn a_tenant_the_shard_holds_is_not_created_again() {
        let cluster = Cluster::open();
        let node = cluster.node();
        node.resolve(&member("acme", "alice")).await.unwrap();
        let placement = cluster.placement("acme").await;
        let before = cluster
            .world(&placement.shard)
            .uow
            .state()
            .await
            .tenants
            .tenants[&placement.tenant]
            .clone();
        cluster.catalog.put_placement(Placement {
            state: PlacementState::Provisioning,
            ..placement.clone()
        });

        let other = cluster.node();
        assert_eq!(
            other.resolve(&member("acme", "bob")).await.unwrap(),
            placement.tenant
        );
        let state = cluster.world(&placement.shard).uow.state().await;
        assert_eq!(state.tenants.tenants[&placement.tenant], before);
        drop(state);
        assert_eq!(cluster.created_events().await, 1);
        assert_eq!(cluster.placement("acme").await, placement);
    }

    /// A shard that holds the organization under another tenant ID is an inconsistency an
    /// operator resolves; it is never papered over.
    #[tokio::test]
    async fn a_shard_holding_the_organization_under_another_tenant_is_an_error() {
        let cluster = Cluster::new([
            Shard::open(s("s0")),
            Shard {
                accepts_tenants: false,
                ..Shard::open(s("s1"))
            },
        ]);
        // The organization was provisioned on `s0` without the catalog (a legacy tenant).
        Provisioner::new(&cluster.shards[0].services, KmsKeyId("fake-master".into()))
            .ensure_tenant(&OrgId::new("acme"), &SubjectId::new("a"))
            .await
            .unwrap();

        let err = cluster
            .node()
            .resolve(&member("acme", "alice"))
            .await
            .unwrap_err();
        assert_eq!(err.code(), crate::ErrorCode::Internal);
        assert_eq!(
            cluster.placement("acme").await.state,
            PlacementState::Provisioning
        );
    }

    /// The catalog placed the tenant on a shard this node does not serve.
    #[tokio::test]
    async fn a_placement_on_a_shard_the_node_does_not_serve_is_unavailable() {
        let cluster = Cluster::open();
        cluster.catalog.add_shard(Shard::open(s("s9")));
        let policy = PlacementPolicy::Shard(s("s9"));
        cluster
            .catalog
            .provision(&OrgId::new("acme"), &policy)
            .await
            .unwrap();
        let err = cluster
            .node()
            .resolve(&member("acme", "alice"))
            .await
            .unwrap_err();
        assert_eq!(err.code(), crate::ErrorCode::ShardUnavailable);
    }
}
