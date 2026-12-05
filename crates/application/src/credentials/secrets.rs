//! A credential's secret from generation to storage and back (design D-4a.1, decision C4 of
//! D-4a.6).
//!
//! - Key IDs and secrets are drawn from the operating system's CSPRNG.
//! - An S3 secret must stay recoverable, because `SigV4` verification recomputes the HMAC with
//!   it: it is sealed with the tenant's active KEK ([`seal`]) and opened with the KEK version
//!   stored beside it ([`open`]). The associated data binds the ciphertext to its tenant, KEK
//!   version and key ID, so a sealed secret copied to another row never opens. Shredding the
//!   tenant's KEKs makes every S3 secret of the tenant unreadable, and the key unusable.
//! - An app password is only compared: it is stored as an Argon2id PHC string, hashed and
//!   verified through the process-wide [`PasswordChecks`] gate.
//! - The credential cache keys app passwords by the SHA-256 of the presented password
//!   ([`password_digest`]), so a mount does not run Argon2id per request.

use rustdrive_domain::{CredentialKind, CredentialSecret, KekVersion, KeyId, TenantId};
use sha2::{Digest, Sha256};

use crate::content::{ContentKeys, cipher_kind, crypto_err};
use crate::error::{AppError, ErrorCode};
use crate::ports::{StoredSecret, TenantRepo};
use crate::usecases::links::PasswordChecks;

/// Associated-data label of a sealed S3 secret.
const SEAL_CONTEXT_LABEL: &[u8] = b"rustdrive/v1/access-key/";

/// A new key ID.
pub fn new_key_id() -> Result<KeyId, AppError> {
    let mut random = [0u8; KeyId::RANDOM_BYTES];
    fill(&mut random)?;
    Ok(KeyId::generate(&random))
}

/// A new secret for a credential of `kind`: a 40-character S3 secret or a 32-character app
/// password.
pub fn new_secret(kind: CredentialKind) -> Result<CredentialSecret, AppError> {
    match kind {
        CredentialKind::S3 => {
            let mut random = [0u8; CredentialSecret::S3_BYTES];
            fill(&mut random)?;
            Ok(CredentialSecret::s3(&random))
        }
        CredentialKind::Webdav => {
            let mut random = [0u8; CredentialSecret::APP_PASSWORD_BYTES];
            fill(&mut random)?;
            Ok(CredentialSecret::app_password(&random))
        }
    }
}

fn fill(buf: &mut [u8]) -> Result<(), AppError> {
    getrandom::fill(buf).map_err(|e| AppError::internal(e.to_string()))
}

/// What the store keeps of `secret`, a new credential `key_id` of `tenant`: the S3 secret
/// sealed with the tenant's active KEK, or the app password's Argon2id hash.
pub async fn protect(
    keys: &ContentKeys,
    checks: &PasswordChecks,
    tenants: &mut dyn TenantRepo,
    (tenant, key_id, kind): (TenantId, &KeyId, CredentialKind),
    secret: &CredentialSecret,
) -> Result<StoredSecret, AppError> {
    match kind {
        CredentialKind::S3 => seal(keys, tenants, tenant, key_id, secret).await,
        CredentialKind::Webdav => {
            let hash = checks.hash(secret.expose().to_owned()).await?;
            Ok(StoredSecret::PasswordHash(hash))
        }
    }
}

/// `secret` sealed with `tenant`'s active KEK.
pub async fn seal(
    keys: &ContentKeys,
    tenants: &mut dyn TenantRepo,
    tenant: TenantId,
    key_id: &KeyId,
    secret: &CredentialSecret,
) -> Result<StoredSecret, AppError> {
    let row = tenants.get(tenant).await?.ok_or_else(AppError::not_found)?;
    let active = tenants
        .active_kek(tenant)
        .await?
        .ok_or_else(|| AppError::internal("the tenant has no active KEK"))?;
    let kek = keys.kek(&active).await?;
    let context = seal_context(tenant, active.version, key_id);
    let ciphertext = kek
        .seal(
            cipher_kind(row.cipher),
            secret.expose().as_bytes(),
            &context,
        )
        .map_err(crypto_err)?;
    Ok(StoredSecret::Sealed {
        ciphertext,
        kek_version: active.version.0,
    })
}

/// The S3 secret of credential `key_id` of `tenant`, sealed under KEK `kek_version`. A KEK
/// that was shredded, or a ciphertext that does not open, is `unauthenticated`: the key can no
/// longer sign anything.
pub async fn open(
    keys: &ContentKeys,
    tenants: &mut dyn TenantRepo,
    (tenant, key_id): (TenantId, &KeyId),
    ciphertext: &[u8],
    kek_version: u32,
) -> Result<CredentialSecret, AppError> {
    let version = KekVersion(kek_version);
    let row = tenants
        .kek(tenant, version)
        .await?
        .ok_or_else(|| AppError::internal(format!("KEK {version} of a tenant is missing")))?;
    let kek = keys.kek(&row).await.map_err(unusable)?;
    let plain = kek
        .open(ciphertext, &seal_context(tenant, version, key_id))
        .map_err(|e| unusable(crypto_err(e)))?;
    let text = std::str::from_utf8(&plain)
        .map_err(|_| AppError::new(ErrorCode::Integrity, "a sealed secret is not text"))?;
    Ok(CredentialSecret::presented(text))
}

/// A shredded KEK or a ciphertext that does not open means the key cannot authenticate.
fn unusable(err: AppError) -> AppError {
    if err.is(ErrorCode::ContentDestroyed) || err.is(ErrorCode::Integrity) {
        AppError::new(ErrorCode::Unauthenticated, "the credential is not valid")
    } else {
        err
    }
}

/// Associated data binding a sealed secret to its tenant, KEK version and key ID.
fn seal_context(tenant: TenantId, version: KekVersion, key_id: &KeyId) -> Vec<u8> {
    [
        SEAL_CONTEXT_LABEL,
        tenant.as_uuid().as_bytes(),
        &version.0.to_be_bytes(),
        key_id.as_str().as_bytes(),
    ]
    .concat()
}

/// The cache key of a presented app password: its SHA-256. Never stored, never logged.
pub fn password_digest(password: &CredentialSecret) -> [u8; 32] {
    Sha256::digest(password.expose().as_bytes()).into()
}

/// Constant-time equality of two secrets, for comparisons outside Argon2id.
pub fn same_secret(a: &CredentialSecret, b: &CredentialSecret) -> bool {
    let (a, b) = (a.expose().as_bytes(), b.expose().as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{KekState, TenantKek};

    use super::*;
    use crate::fakes::FakeWorld;
    use crate::usecases::download::testing::provision_keys;

    fn key(seed: u8) -> KeyId {
        KeyId::generate(&[seed; KeyId::RANDOM_BYTES])
    }

    #[test]
    fn generated_ids_and_secrets_have_their_formats_and_differ() {
        let (a, b) = (new_key_id().unwrap(), new_key_id().unwrap());
        assert_ne!(a, b);
        assert!(KeyId::parse(a.as_str()).is_ok());
        let s3 = new_secret(CredentialKind::S3).unwrap();
        assert_eq!(s3.expose().len(), 40);
        let password = new_secret(CredentialKind::Webdav).unwrap();
        assert_eq!(password.expose().len(), 32);
        assert_ne!(new_secret(CredentialKind::S3).unwrap(), s3);
    }

    #[tokio::test]
    async fn a_sealed_secret_holds_no_plaintext_and_opens_for_its_key_only() {
        let world = FakeWorld::new();
        provision_keys(&world).await;
        let s = &world.services;
        let mut tx = s.uow.begin().await.unwrap();
        let secret = new_secret(CredentialKind::S3).unwrap();
        let t = world.tenant();
        let sealed = seal(&s.keys, tx.tenants(), t, &key(1), &secret)
            .await
            .unwrap();
        let StoredSecret::Sealed {
            ciphertext,
            kek_version,
        } = sealed
        else {
            panic!("an S3 secret is sealed");
        };
        let plain = secret.expose().as_bytes();
        assert!(!ciphertext.windows(plain.len()).any(|w| w == plain));
        let opened = open(
            &s.keys,
            tx.tenants(),
            (t, &key(1)),
            &ciphertext,
            kek_version,
        )
        .await
        .unwrap();
        assert!(same_secret(&opened, &secret));
        let moved = open(
            &s.keys,
            tx.tenants(),
            (t, &key(2)),
            &ciphertext,
            kek_version,
        )
        .await
        .unwrap_err();
        assert_eq!(
            moved.code(),
            ErrorCode::Unauthenticated,
            "bound to its key ID"
        );
    }

    #[tokio::test]
    async fn a_shredded_kek_makes_the_secret_unusable() {
        let world = FakeWorld::new();
        provision_keys(&world).await;
        let s = &world.services;
        let t = world.tenant();
        let mut tx = s.uow.begin().await.unwrap();
        let mut row: TenantKek = tx.tenants().active_kek(t).await.unwrap().unwrap();
        row.state = KekState::Destroyed;
        row.wrapped = None;
        let err = unusable(s.keys.kek(&row).await.unwrap_err());
        assert_eq!(err.code(), ErrorCode::Unauthenticated);
        let other = unusable(AppError::unavailable("kms down"));
        assert_eq!(other.code(), ErrorCode::Unavailable, "outages stay outages");
    }

    #[tokio::test]
    async fn app_passwords_are_hashed_with_argon2id() {
        let world = FakeWorld::new();
        let s = &world.services;
        let mut tx = s.uow.begin().await.unwrap();
        let password = new_secret(CredentialKind::Webdav).unwrap();
        let stored = protect(
            &s.keys,
            &s.settings.links.password_checks,
            tx.tenants(),
            (world.tenant(), &key(1), CredentialKind::Webdav),
            &password,
        )
        .await
        .unwrap();
        let StoredSecret::PasswordHash(phc) = stored else {
            panic!("hashed");
        };
        assert!(phc.starts_with("$argon2id$"), "{phc}");
        assert!(!phc.contains(password.expose()));
    }

    #[test]
    fn digests_and_comparisons() {
        let a = CredentialSecret::presented("abc");
        assert_eq!(password_digest(&a), password_digest(&a.clone()));
        assert_ne!(
            password_digest(&a),
            password_digest(&CredentialSecret::presented("abd"))
        );
        assert!(same_secret(&a, &CredentialSecret::presented("abc")));
        assert!(!same_secret(&a, &CredentialSecret::presented("abcd")));
    }
}
