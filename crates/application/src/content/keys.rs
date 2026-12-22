//! Tenant keys: secrets and KEKs unwrapped through the KMS and cached, and DEKs wrapped under
//! the KEK.

use std::collections::HashMap;
use std::fmt;
use std::hash::Hash;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rustdrive_crypto::{
    CipherKind, ContentHash, ConvergenceSecret, Dek, Header, KEY_LEN, Kek, ObjectKeySecret,
    ObjectName, WrappedDek,
};
use rustdrive_domain::{
    Blob, BlobId, BlobState, Cipher, KekState, KekVersion, Locator, Tenant, TenantId, TenantKek,
    Timestamp,
};
use zeroize::Zeroizing;

use super::naming::{blob_key, staging_key};
use super::{StagedBlob, crypto_err};
use crate::error::{AppError, ErrorCode};
use crate::ports::Kms;
use crate::ports::TenantRepo;
use crate::ports::kms::{KeyMaterial, KmsKeyId};

/// How long an unwrapped key stays cached.
pub const DEFAULT_KEY_TTL: Duration = Duration::from_mins(10);
/// Cached entries per kind; the cache is cleared when it is full (simple and bounded).
const MAX_ENTRIES: usize = 4096;
const WRAP_CONTEXT_LABEL: &[u8] = b"rustdrive/v1/tenant/";

/// The crypto crate's cipher for a tenant's configured cipher.
pub fn cipher_kind(cipher: Cipher) -> CipherKind {
    match cipher {
        Cipher::XChaCha20Poly1305 => CipherKind::XChaCha20Poly1305,
        Cipher::Aes256Gcm => CipherKind::Aes256Gcm,
    }
}

pub(crate) fn content_destroyed() -> AppError {
    AppError::new(
        ErrorCode::ContentDestroyed,
        "the content's key was destroyed",
    )
}

/// The tenant's three derivation secrets (decision A8).
struct TenantSecrets {
    convergence: ConvergenceSecret,
    /// The crypto crate names the locator HMAC after the convergence secret; here it is keyed
    /// with the tenant's separate locator secret.
    locator: ConvergenceSecret,
    object: ObjectKeySecret,
}

struct Entry<V> {
    /// The wrapped bytes the value was unwrapped from; a cached value is used only for them.
    source: Vec<u8>,
    value: Arc<V>,
    at: Instant,
}

struct Slots<K, V> {
    entries: HashMap<K, Entry<V>>,
}

impl<K: Eq + Hash, V> Default for Slots<K, V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash, V> Slots<K, V> {
    /// The cached value for `source`. An expired entry, or one unwrapped from other bytes (the
    /// key was rotated or shredded), is removed, so its plaintext key is dropped and zeroized.
    fn get(&mut self, key: &K, source: &[u8], ttl: Duration) -> Option<Arc<V>> {
        let entry = self.entries.get(key)?;
        if entry.source == source && entry.at.elapsed() < ttl {
            return Some(entry.value.clone());
        }
        self.entries.remove(key);
        None
    }

    /// Caches `value`, first dropping every expired entry (and everything when still full).
    fn put(&mut self, key: K, source: Vec<u8>, value: Arc<V>, ttl: Duration) {
        self.entries.retain(|_, e| e.at.elapsed() < ttl);
        if self.entries.len() >= MAX_ENTRIES {
            self.entries.clear();
        }
        let at = Instant::now();
        self.entries.insert(key, Entry { source, value, at });
    }
}

#[derive(Default)]
struct Cache {
    secrets: Slots<TenantId, TenantSecrets>,
    keks: Slots<(TenantId, KekVersion), Kek>,
}

/// Unwraps tenant secrets and KEKs through the KMS, caches them, and wraps and unwraps DEKs.
///
/// Cheap to clone; clones share the cache. One instance per process, held in
/// [`Services`](crate::usecases::Services).
#[derive(Clone)]
pub struct ContentKeys {
    kms: Arc<dyn Kms>,
    cache: Arc<Mutex<Cache>>,
    ttl: Duration,
}

impl fmt::Debug for ContentKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContentKeys")
            .field("kms", &self.kms)
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl ContentKeys {
    pub fn new(kms: Arc<dyn Kms>) -> Self {
        Self {
            kms,
            cache: Arc::default(),
            ttl: DEFAULT_KEY_TTL,
        }
    }

    /// The same keys with another cache lifetime (`Duration::ZERO` disables caching).
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Drops every cached key of `tenant`. Call it after rotating or destroying a tenant KEK.
    pub fn invalidate(&self, tenant: TenantId) {
        let mut cache = self.cache();
        cache.secrets.entries.remove(&tenant);
        cache.keks.entries.retain(|(t, _), _| *t != tenant);
    }

    /// The keys to write new content of `tenant`: its secrets and its active KEK, both read
    /// from `tenants` (so a rotation elsewhere is seen at once).
    pub async fn for_writing(
        &self,
        tenants: &mut dyn TenantRepo,
        tenant: TenantId,
    ) -> Result<WriteKeys, AppError> {
        let row = tenants.get(tenant).await?.ok_or_else(AppError::not_found)?;
        let active = tenants
            .active_kek(tenant)
            .await?
            .ok_or_else(|| AppError::internal("the tenant has no active KEK"))?;
        Ok(WriteKeys {
            tenant,
            short_id: row.short_id.clone(),
            cipher: row.cipher,
            kek_version: active.version,
            kek: self.kek(&active).await?,
            secrets: self.secrets(&row).await?,
        })
    }

    /// The unwrapped KEK of `row`; `content_destroyed` once it was shredded.
    pub async fn kek(&self, row: &TenantKek) -> Result<Arc<Kek>, AppError> {
        let Some(wrapped) = row
            .wrapped
            .as_deref()
            .filter(|_| row.state != KekState::Destroyed)
        else {
            return Err(content_destroyed());
        };
        let slot = (row.tenant, row.version);
        if let Some(kek) = self.cache().keks.get(&slot, wrapped, self.ttl) {
            return Ok(kek);
        }
        let key = KmsKeyId(row.kms_key_id.clone());
        let material = self.kms.unwrap(&key, wrapped).await?;
        let kek = Arc::new(Kek::from_bytes(*key_bytes(&material)?));
        self.cache()
            .keks
            .put(slot, wrapped.to_vec(), kek.clone(), self.ttl);
        Ok(kek)
    }

    /// The DEK of `blob`, unwrapped under the KEK version stored with it.
    /// `content_destroyed` if the blob or that KEK was shredded.
    pub async fn dek_for_blob(
        &self,
        tenants: &mut dyn TenantRepo,
        blob: &Blob,
    ) -> Result<Dek, AppError> {
        let (Some(wrapped), BlobState::Active) = (&blob.wrapped_dek, blob.state) else {
            return Err(content_destroyed());
        };
        self.unwrap_dek(tenants, blob.tenant, blob.kek_version, wrapped)
            .await
    }

    /// Unwraps a DEK of `tenant` wrapped by KEK `version` (a blob's or an upload's).
    pub async fn unwrap_dek(
        &self,
        tenants: &mut dyn TenantRepo,
        tenant: TenantId,
        version: KekVersion,
        wrapped: &[u8],
    ) -> Result<Dek, AppError> {
        let kek = self.kek_version(tenants, tenant, version).await?;
        unwrap_with(&kek, tenant, version, wrapped)
    }

    /// Re-wraps a DEK from KEK `from` to KEK `to` without touching the content (rotation).
    /// The DEK keeps the AEAD it was wrapped with.
    pub async fn rewrap_dek(
        &self,
        tenants: &mut dyn TenantRepo,
        tenant: TenantId,
        wrapped: &[u8],
        from: KekVersion,
        to: KekVersion,
    ) -> Result<Vec<u8>, AppError> {
        let dek = self.unwrap_dek(tenants, tenant, from, wrapped).await?;
        let cipher = WrappedDek::from_bytes(wrapped.to_vec())
            .map_err(crypto_err)?
            .cipher();
        let kek = self.kek_version(tenants, tenant, to).await?;
        wrap_with(&kek, tenant, to, cipher, &dek)
    }

    async fn kek_version(
        &self,
        tenants: &mut dyn TenantRepo,
        tenant: TenantId,
        version: KekVersion,
    ) -> Result<Arc<Kek>, AppError> {
        let row = tenants
            .kek(tenant, version)
            .await?
            .ok_or_else(|| AppError::internal(format!("KEK {version} of a tenant is missing")))?;
        self.kek(&row).await
    }

    async fn secrets(&self, tenant: &Tenant) -> Result<Arc<TenantSecrets>, AppError> {
        let source = fingerprint(&[
            tenant.kms_key_id.as_bytes(),
            &tenant.convergence_secret_wrapped,
            &tenant.locator_secret_wrapped,
            &tenant.object_secret_wrapped,
        ]);
        if let Some(found) = self.cache().secrets.get(&tenant.id, &source, self.ttl) {
            return Ok(found);
        }
        let key = KmsKeyId(tenant.kms_key_id.clone());
        let secrets = Arc::new(TenantSecrets {
            convergence: ConvergenceSecret::from_bytes(
                *self
                    .unwrap(&key, &tenant.convergence_secret_wrapped)
                    .await?,
            ),
            locator: ConvergenceSecret::from_bytes(
                *self.unwrap(&key, &tenant.locator_secret_wrapped).await?,
            ),
            object: ObjectKeySecret::from_bytes(
                *self.unwrap(&key, &tenant.object_secret_wrapped).await?,
            ),
        });
        self.cache()
            .secrets
            .put(tenant.id, source, secrets.clone(), self.ttl);
        Ok(secrets)
    }

    async fn unwrap(
        &self,
        key: &KmsKeyId,
        wrapped: &[u8],
    ) -> Result<Zeroizing<[u8; KEY_LEN]>, AppError> {
        key_bytes(&self.kms.unwrap(key, wrapped).await?)
    }
}

/// Length-prefixed concatenation: distinct inputs never collide.
fn fingerprint(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        out.extend_from_slice(&(part.len() as u64).to_be_bytes());
        out.extend_from_slice(part);
    }
    out
}

fn key_bytes(material: &KeyMaterial) -> Result<Zeroizing<[u8; KEY_LEN]>, AppError> {
    let mut bytes = Zeroizing::new([0u8; KEY_LEN]);
    if material.expose().len() != KEY_LEN {
        return Err(AppError::new(
            ErrorCode::Integrity,
            "a key from the KMS has the wrong length",
        ));
    }
    bytes.copy_from_slice(material.expose());
    Ok(bytes)
}

/// Associated data binding a wrapped DEK to its tenant and KEK version.
fn wrap_context(tenant: TenantId, version: KekVersion) -> Vec<u8> {
    [
        WRAP_CONTEXT_LABEL,
        tenant.as_uuid().as_bytes(),
        &version.0.to_be_bytes(),
    ]
    .concat()
}

fn wrap_with(
    kek: &Kek,
    tenant: TenantId,
    version: KekVersion,
    cipher: CipherKind,
    dek: &Dek,
) -> Result<Vec<u8>, AppError> {
    let wrapped = kek
        .wrap(dek, cipher, &wrap_context(tenant, version))
        .map_err(crypto_err)?;
    Ok(wrapped.as_bytes().to_vec())
}

fn unwrap_with(
    kek: &Kek,
    tenant: TenantId,
    version: KekVersion,
    wrapped: &[u8],
) -> Result<Dek, AppError> {
    let wrapped = WrappedDek::from_bytes(wrapped.to_vec()).map_err(crypto_err)?;
    kek.unwrap(&wrapped, &wrap_context(tenant, version))
        .map_err(crypto_err)
}

/// One tenant's keys for writing new content, from [`ContentKeys::for_writing`].
pub struct WriteKeys {
    tenant: TenantId,
    short_id: String,
    cipher: Cipher,
    kek_version: KekVersion,
    kek: Arc<Kek>,
    secrets: Arc<TenantSecrets>,
}

impl fmt::Debug for WriteKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WriteKeys")
            .field("tenant", &self.tenant)
            .field("cipher", &self.cipher)
            .field("kek_version", &self.kek_version)
            .finish_non_exhaustive()
    }
}

impl WriteKeys {
    pub fn tenant(&self) -> TenantId {
        self.tenant
    }

    /// The AEAD new blobs of this tenant use.
    pub fn cipher(&self) -> Cipher {
        self.cipher
    }

    /// The active KEK version, which wraps new DEKs.
    pub fn kek_version(&self) -> KekVersion {
        self.kek_version
    }

    /// The per-tenant dedup locator of content with SHA-256 `hash`.
    pub fn locator(&self, hash: &ContentHash) -> Locator {
        Locator(self.secrets.locator.locator(hash).as_bytes().to_vec())
    }

    /// The keyed blob key of content with SHA-256 `hash`.
    pub fn object_key(&self, hash: &ContentHash) -> String {
        blob_key(&self.short_id, &self.secrets.object.object_name(hash))
    }

    /// A random blob key (confidential content).
    pub fn random_object_key(&self) -> Result<String, AppError> {
        let name = ObjectName::random().map_err(crypto_err)?;
        Ok(blob_key(&self.short_id, &name))
    }

    /// The staging key for `token` (an upload ID).
    pub fn staging_key(&self, token: &str) -> String {
        staging_key(&self.short_id, token)
    }

    /// A staging key with a random token (simple uploads).
    pub fn random_staging_key(&self) -> Result<String, AppError> {
        let token = ObjectName::random().map_err(crypto_err)?;
        Ok(staging_key(&self.short_id, token.as_str()))
    }

    /// The convergent DEK of content with SHA-256 `hash` (simple uploads, not confidential).
    pub fn convergent_dek(&self, hash: &ContentHash) -> Dek {
        Dek::convergent(&self.secrets.convergence, hash)
    }

    /// A random DEK (tus uploads and confidential content).
    pub fn random_dek() -> Result<Dek, AppError> {
        Dek::generate().map_err(crypto_err)
    }

    /// `dek` wrapped under the active KEK, to store in `blobs.wrapped_dek` with
    /// [`Self::kek_version`].
    pub fn wrap_dek(&self, dek: &Dek) -> Result<Vec<u8>, AppError> {
        wrap_with(
            &self.kek,
            self.tenant,
            self.kek_version,
            cipher_kind(self.cipher),
            dek,
        )
    }

    /// A fresh blob header (random nonce prefix) for this tenant's cipher and KEK version.
    pub fn header(&self) -> Result<Header, AppError> {
        Header::generate(cipher_kind(self.cipher), self.kek_version.0).map_err(crypto_err)
    }

    /// The blob row for staged content stored at `object_key`, with no references yet: insert
    /// it with `BlobRepo::insert_or_get`, then add the references to whichever blob that
    /// returns. `locator: None` makes it confidential (no dedup).
    pub fn blob(
        &self,
        id: BlobId,
        staged: &StagedBlob,
        object_key: String,
        wrapped_dek: Vec<u8>,
        locator: Option<Locator>,
        at: Timestamp,
    ) -> Blob {
        Blob {
            id,
            tenant: self.tenant,
            confidential: locator.is_none(),
            locator,
            object_key,
            size: staged.plaintext_len,
            refcount: 0,
            wrapped_dek: Some(wrapped_dek),
            kek_version: self.kek_version,
            cipher: self.cipher,
            segment_size: staged.segment_size,
            state: BlobState::Active,
            created_at: at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTL: Duration = Duration::from_millis(20);

    #[test]
    fn expired_or_stale_entries_are_removed_not_just_skipped() {
        let mut slots: Slots<u8, u8> = Slots::default();
        slots.put(1, b"v1".to_vec(), Arc::new(1), TTL);
        assert_eq!(slots.get(&1, b"v1", TTL).as_deref(), Some(&1));

        // Wrapped bytes changed (rotation or shred): the old plaintext key is dropped.
        assert_eq!(slots.get(&1, b"v2", TTL), None);
        assert!(slots.entries.is_empty());

        slots.put(1, b"v1".to_vec(), Arc::new(1), TTL);
        std::thread::sleep(TTL * 2);
        assert_eq!(slots.get(&1, b"v1", TTL), None);
        assert!(slots.entries.is_empty(), "an expired entry is removed");
    }

    #[test]
    fn caching_a_key_drops_every_expired_entry() {
        let mut slots: Slots<u8, u8> = Slots::default();
        slots.put(1, Vec::new(), Arc::new(1), TTL);
        slots.put(2, Vec::new(), Arc::new(2), TTL);
        std::thread::sleep(TTL * 2);
        slots.put(3, Vec::new(), Arc::new(3), TTL);
        assert_eq!(slots.entries.keys().copied().collect::<Vec<_>>(), [3]);
    }
}
