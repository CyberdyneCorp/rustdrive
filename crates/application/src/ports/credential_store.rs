//! Access keys and app passwords (`access_keys`). Reached through
//! [`crate::uow::Tx::credentials`] (design D-4a.1, decisions C2, C4 and C5 of D-4a.6).
//!
//! The store keeps what the adapter made of the secret, never the secret itself: an S3 secret
//! sealed with the tenant KEK (`SigV4` needs it back), an app password as an Argon2id hash. A
//! credential is found by its key ID across tenants, because S3 and WebDAV requests name none.

use async_trait::async_trait;
use rustdrive_domain::{Credential, KeyId, SubjectId, TenantId, Timestamp};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

/// What the store keeps of a credential's secret.
#[derive(Clone, PartialEq, Eq)]
pub enum StoredSecret {
    /// An S3 secret, sealed with KEK `kek_version` of the credential's tenant.
    Sealed {
        ciphertext: Vec<u8>,
        kek_version: u32,
    },
    /// An app password's Argon2id PHC string.
    PasswordHash(String),
}

impl std::fmt::Debug for StoredSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoredSecret::Sealed { kek_version, .. } => {
                write!(
                    f,
                    "StoredSecret::Sealed {{ kek_version: {kek_version}, .. }}"
                )
            }
            StoredSecret::PasswordHash(_) => f.write_str("StoredSecret::PasswordHash(..)"),
        }
    }
}

/// A credential with its stored secret, as authentication reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCredential {
    pub credential: Credential,
    pub secret: StoredSecret,
}

#[async_trait]
pub trait CredentialStore: Send {
    /// Inserts a new credential. Fails with `conflict` when the key ID exists (a key-ID
    /// collision; the caller draws a new one).
    async fn insert(&mut self, stored: &StoredCredential) -> Result<(), AppError>;

    /// The credential with `key_id` in `tenant`, expired or not, without its secret.
    async fn get(
        &mut self,
        tenant: TenantId,
        key_id: &KeyId,
    ) -> Result<Option<Credential>, AppError>;

    /// `subject`'s credentials in `tenant`, newest first, expired ones included (the settings
    /// screen shows their expiry).
    async fn list(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        page: &PageRequest,
    ) -> Result<Page<Credential>, AppError>;

    /// The credential with `key_id` in any tenant, with its stored secret, unless it expired
    /// at or before `at`: an expired credential authenticates nothing.
    async fn find_active(
        &mut self,
        key_id: &KeyId,
        at: Timestamp,
    ) -> Result<Option<StoredCredential>, AppError>;

    /// Revokes (deletes) the credential; returns whether it existed.
    async fn delete(&mut self, tenant: TenantId, key_id: &KeyId) -> Result<bool, AppError>;

    /// Sets `last_used_at` to `at` unless it is already within the last minute (decision C5:
    /// one conditional `UPDATE`); returns whether it was written.
    async fn touch(&mut self, key_id: &KeyId, at: Timestamp) -> Result<bool, AppError>;
}

/// The behavior every `CredentialStore` adapter shares (task 1.2): the fake runs it in this
/// crate's tests, and the Postgres adapter can run it against a real database.
#[cfg(any(test, feature = "fakes"))]
#[allow(
    clippy::unwrap_used,
    reason = "a test contract: a failing step is a failing test"
)]
pub mod contract {
    use rustdrive_domain::{Credential, CredentialKind, KeyId, SubjectId, TenantId, Timestamp};
    use time::Duration;

    use super::{StoredCredential, StoredSecret};
    use crate::ports::page::PageRequest;
    use crate::uow::UnitOfWork;

    /// A credential of `subject` in `tenant`, created at `at`.
    pub fn credential(
        tenant: TenantId,
        subject: &str,
        seed: u8,
        at: Timestamp,
    ) -> StoredCredential {
        StoredCredential {
            credential: Credential {
                key_id: KeyId::generate(&[seed; KeyId::RANDOM_BYTES]),
                tenant,
                subject: SubjectId::new(subject),
                kind: CredentialKind::Webdav,
                label: format!("key {seed}"),
                read_only: false,
                root: None,
                expires_at: None,
                created_at: at,
                last_used_at: None,
            },
            secret: StoredSecret::PasswordHash(format!("$argon2id$fake${seed}")),
        }
    }

    /// Runs every check against `uow`, whose `tenant` exists. `at` is the store's current
    /// time; credentials are created just before it.
    pub async fn run(uow: &dyn UnitOfWork, tenant: TenantId, at: Timestamp) {
        create_and_list(uow, tenant, at).await;
        revoke(uow, tenant, at).await;
        expiry(uow, tenant, at).await;
        touch_is_throttled(uow, tenant, at).await;
    }

    async fn insert(uow: &dyn UnitOfWork, stored: &StoredCredential) {
        let mut tx = uow.begin().await.unwrap();
        tx.credentials().insert(stored).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn create_and_list(uow: &dyn UnitOfWork, tenant: TenantId, at: Timestamp) {
        let older = credential(tenant, "list-alice", 1, at - Duration::minutes(2));
        let newer = credential(tenant, "list-alice", 2, at - Duration::minutes(1));
        let other = credential(tenant, "list-bob", 3, at - Duration::minutes(1));
        for stored in [&older, &newer, &other] {
            insert(uow, stored).await;
        }
        let mut tx = uow.begin().await.unwrap();
        let alice = SubjectId::new("list-alice");
        let page = tx
            .credentials()
            .list(tenant, &alice, &PageRequest::first(10))
            .await
            .unwrap();
        let ids: Vec<&KeyId> = page.items.iter().map(|c| &c.key_id).collect();
        assert_eq!(ids, [&newer.credential.key_id, &older.credential.key_id]);
        let found = tx
            .credentials()
            .find_active(&older.credential.key_id, at)
            .await
            .unwrap();
        assert_eq!(found.as_ref(), Some(&older), "found with its stored secret");
        let again = tx.credentials().insert(&older).await.unwrap_err();
        assert_eq!(again.code(), crate::ErrorCode::Conflict);
    }

    async fn revoke(uow: &dyn UnitOfWork, tenant: TenantId, at: Timestamp) {
        let stored = credential(tenant, "revoke-alice", 4, at - Duration::minutes(1));
        let key = stored.credential.key_id.clone();
        insert(uow, &stored).await;
        let mut tx = uow.begin().await.unwrap();
        let other_tenant = TenantId::from_uuid(uuid::Uuid::from_u128(0xFFFF));
        assert!(!tx.credentials().delete(other_tenant, &key).await.unwrap());
        assert!(tx.credentials().delete(tenant, &key).await.unwrap());
        assert!(!tx.credentials().delete(tenant, &key).await.unwrap());
        assert_eq!(tx.credentials().get(tenant, &key).await.unwrap(), None);
        assert_eq!(tx.credentials().find_active(&key, at).await.unwrap(), None);
    }

    async fn expiry(uow: &dyn UnitOfWork, tenant: TenantId, at: Timestamp) {
        let mut stored = credential(tenant, "expiry-alice", 5, at - Duration::hours(1));
        stored.credential.expires_at = Some(at);
        let key = stored.credential.key_id.clone();
        insert(uow, &stored).await;
        let mut tx = uow.begin().await.unwrap();
        let before = at - Duration::SECOND;
        assert!(
            tx.credentials()
                .find_active(&key, before)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(tx.credentials().find_active(&key, at).await.unwrap(), None);
        let listed = tx.credentials().get(tenant, &key).await.unwrap();
        assert_eq!(listed.and_then(|c| c.expires_at), Some(at), "still listed");
    }

    async fn touch_is_throttled(uow: &dyn UnitOfWork, tenant: TenantId, at: Timestamp) {
        let stored = credential(tenant, "touch-alice", 6, at - Duration::hours(1));
        let key = stored.credential.key_id.clone();
        insert(uow, &stored).await;
        let mut tx = uow.begin().await.unwrap();
        assert!(tx.credentials().touch(&key, at).await.unwrap());
        let soon = at + Duration::seconds(30);
        assert!(!tx.credentials().touch(&key, soon).await.unwrap());
        let later = at + Duration::seconds(61);
        assert!(tx.credentials().touch(&key, later).await.unwrap());
        let read = tx.credentials().get(tenant, &key).await.unwrap().unwrap();
        assert_eq!(read.last_used_at, Some(later));
        assert_eq!(read.kind, CredentialKind::Webdav);
    }
}
