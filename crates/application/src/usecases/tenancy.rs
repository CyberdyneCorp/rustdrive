//! Lazy tenant provisioning (KEK and tenant secrets) and personal drives (task 3.2). Implements
//! [`crate::auth::TenantResolver`].
//!
//! The first request of an organization creates its tenant: a KEK and three tenant secrets
//! (convergence, locator, object; decision A8) are drawn from the KMS and stored wrapped by the
//! master key. The first request of a non-guest user creates their personal drive (decision
//! A12). Every caller is recorded as a user of the tenant (the member directory that grants
//! resolve users through), once per process and user. These are safe under concurrent first
//! requests: key material is generated outside any
//! transaction, and the insert is decided by the database's unique indexes
//! ([`TenantRepo::insert_if_absent`], [`DriveRepo::insert_if_absent`]); the losers' candidates
//! are dropped.
//!
//! [`TenantRepo::insert_if_absent`]: crate::ports::TenantRepo::insert_if_absent
//! [`DriveRepo::insert_if_absent`]: crate::ports::DriveRepo::insert_if_absent

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{
    Cipher, Drive, DriveId, DriveKind, DriveSlug, EventKind, KekState, KekVersion, NewEvent,
    NodeId, OrgId, SubjectId, Tenant, TenantId, TenantKek,
};

use crate::auth::{Caller, TenantResolver};
use crate::error::AppError;
use crate::outbox::Relationships;
use crate::outbox::tuples::{enqueue, new_drive, writes};
use crate::outbox::undo::KeepDrive;
use crate::ports::kms::{KeyMaterial, KmsKeyId};
use crate::ports::{Clock, IdGen, Kms};
use crate::uow::UnitOfWork;
use crate::usecases::Services;

/// Length of KEKs and tenant secrets in bytes.
pub const SECRET_LEN: usize = 32;

/// Name of every new personal drive (and of its root folder).
pub const PERSONAL_DRIVE_NAME: &str = "My Drive";

/// Resolves an organization to its tenant, provisioning the tenant and the caller's personal
/// drive on first use.
#[derive(Debug, Clone)]
pub struct Provisioner {
    uow: Arc<dyn UnitOfWork>,
    kms: Arc<dyn Kms>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGen>,
    relationships: Relationships,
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
    pub fn new(services: &Services, master_key: KmsKeyId) -> Self {
        Self {
            uow: services.uow.clone(),
            kms: services.kms.clone(),
            clock: services.clock.clone(),
            ids: services.ids.clone(),
            relationships: services.relationships.clone(),
            master_key,
            known: moka::sync::Cache::builder()
                .max_capacity(KNOWN_USERS)
                .time_to_live(KNOWN_FOR)
                .build(),
        }
    }

    /// The same provisioner, writing through `uow`: a tenant's own unit of work, so its writes
    /// pass the shard's residency gate. The record of known users is shared.
    #[must_use]
    pub fn bound_to(&self, uow: Arc<dyn UnitOfWork>) -> Self {
        Self {
            uow,
            ..self.clone()
        }
    }

    /// Records `user` as a user of `tenant` (the member directory), once per process.
    pub async fn ensure_user(&self, tenant: TenantId, user: &SubjectId) -> Result<(), AppError> {
        let key = (tenant, user.clone());
        if self.known.contains_key(&key) {
            return Ok(());
        }
        let mut tx = self.uow.begin().await?;
        tx.members().record(tenant, user, self.clock.now()).await?;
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
        if let Some(tenant) = self.find_tenant(org).await? {
            return Ok(tenant);
        }
        let (tenant, kek) = self.new_tenant(org).await?;
        let mut tx = self.uow.begin().await?;
        let stored = tx.tenants().insert_if_absent(&tenant).await?;
        if stored.id != tenant.id {
            // A concurrent first request created it; ours is dropped.
            return Ok(stored.id);
        }
        tx.tenants().insert_kek(&kek).await?;
        let event = NewEvent::new(tenant.id, EventKind::TenantCreated, Some(actor.clone()))
            .field("org", org.as_str())
            .field("kek_version", kek.version.0);
        tx.events().append(&event).await?;
        tx.commit().await?;
        Ok(tenant.id)
    }

    /// The personal drive of `owner`, created with its root folder if it does not exist yet.
    pub async fn ensure_personal_drive(
        &self,
        tenant: TenantId,
        owner: &SubjectId,
    ) -> Result<Drive, AppError> {
        let mut tx = self.uow.begin().await?;
        if let Some(drive) = tx.drives().personal(tenant, owner).await? {
            return Ok(drive);
        }
        let id = DriveId::from_uuid(self.ids.next());
        let drive = Drive {
            id,
            tenant,
            kind: DriveKind::Personal {
                owner: owner.clone(),
            },
            name: PERSONAL_DRIVE_NAME.to_owned(),
            // Never a bucket: the owner reaches it as `personal` (decision C6 of D-4a.6).
            slug: DriveSlug::personal(id),
            root: NodeId::from_uuid(self.ids.next()),
            created_by: owner.clone(),
            created_at: self.clock.now(),
        };
        if !tx.drives().insert_if_absent(&drive).await? {
            drop(tx);
            return self.existing_personal_drive(tenant, owner).await;
        }
        tx.events().append(&drive_created(&drive)).await?;
        let pending = enqueue(tx.as_mut(), writes(new_drive(&drive)?)).await?;
        tx.commit().await?;
        self.relationships
            .deliver(tenant, &pending, &KeepDrive)
            .await?;
        Ok(drive)
    }

    /// Records `caller` as a user of `tenant`, which exists, and gives them their personal
    /// drive if their roles get one.
    pub async fn admit(&self, caller: &Caller, tenant: TenantId) -> Result<(), AppError> {
        self.ensure_user(tenant, &caller.subject).await?;
        let gets_personal_drive = caller.roles.iter().any(|r| r.has_personal_drive());
        if gets_personal_drive {
            self.ensure_personal_drive(tenant, &caller.subject).await?;
        }
        Ok(())
    }

    async fn find_tenant(&self, org: &OrgId) -> Result<Option<TenantId>, AppError> {
        let mut tx = self.uow.begin().await?;
        Ok(tx.tenants().find_by_org(org).await?.map(|t| t.id))
    }

    async fn existing_personal_drive(
        &self,
        tenant: TenantId,
        owner: &SubjectId,
    ) -> Result<Drive, AppError> {
        let mut tx = self.uow.begin().await?;
        tx.drives()
            .personal(tenant, owner)
            .await?
            .ok_or_else(|| AppError::internal("the concurrently created personal drive vanished"))
    }

    /// A new tenant and its first KEK, with fresh key material wrapped by the master key.
    async fn new_tenant(&self, org: &OrgId) -> Result<(Tenant, TenantKek), AppError> {
        let id = TenantId::from_uuid(self.ids.next());
        let at = self.clock.now();
        let tenant = Tenant {
            id,
            org: org.clone(),
            name: org.as_str().to_owned(),
            short_id: short_id(id),
            cipher: Cipher::default(),
            kms_key_id: self.master_key.0.clone(),
            convergence_secret_wrapped: self.wrapped_secret().await?,
            locator_secret_wrapped: self.wrapped_secret().await?,
            object_secret_wrapped: self.wrapped_secret().await?,
            quota_bytes: None,
            created_at: at,
        };
        let kek = TenantKek {
            tenant: id,
            version: KekVersion::FIRST,
            wrapped: Some(self.wrapped_secret().await?),
            kms_key_id: self.master_key.0.clone(),
            state: KekState::Active,
            created_at: at,
        };
        Ok((tenant, kek))
    }

    /// Fresh random key material from the KMS, wrapped by the master key. The plaintext is
    /// dropped (and overwritten) before this returns.
    async fn wrapped_secret(&self) -> Result<Vec<u8>, AppError> {
        let secret: KeyMaterial = self.kms.random(SECRET_LEN).await?;
        self.kms.wrap(&self.master_key, &secret).await
    }
}

#[async_trait]
impl TenantResolver for Provisioner {
    async fn resolve(&self, caller: &Caller) -> Result<TenantId, AppError> {
        let tenant = self.ensure_tenant(&caller.org, &caller.subject).await?;
        self.admit(caller, tenant).await?;
        Ok(tenant)
    }
}

/// The object-key prefix: the last 12 hex digits of the tenant ID. For `UUIDv7` IDs these are
/// random bits, so the prefix reveals neither the organization nor the creation time.
fn short_id(id: TenantId) -> String {
    let hex = id.as_uuid().simple().to_string();
    hex[hex.len() - 12..].to_owned()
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

    use crate::fakes::FakeWorld;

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
        assert_eq!(short_id(id), "223344556677");
    }
}
