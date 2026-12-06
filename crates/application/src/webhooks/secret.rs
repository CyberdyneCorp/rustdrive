//! A webhook subscription's signing secret (decision C8 of phase 5).
//!
//! The secret is `whsec_` followed by the standard base64 of 32 random bytes from
//! [`Kms::random`], the Standard Webhooks format: it is shown once, when the subscription is
//! created. Deliveries recompute the HMAC with it, so it is stored sealed with the tenant's
//! active KEK, like 4a's S3 secrets: the associated data binds the ciphertext to its tenant,
//! KEK version and subscription ID, so a sealed secret copied to another row never opens.

use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rustdrive_domain::{KekVersion, TenantId, WebhookId};
use zeroize::Zeroizing;

use crate::content::{ContentKeys, cipher_kind, crypto_err};
use crate::error::{AppError, ErrorCode};
use crate::ports::{Kms, TenantRepo};

/// The prefix of every secret.
pub const PREFIX: &str = "whsec_";
/// Random bytes in a secret.
pub const SECRET_BYTES: usize = 32;
/// Associated-data label of a sealed webhook secret.
const SEAL_CONTEXT_LABEL: &[u8] = b"rustdrive/v1/webhook-secret/";

/// A signing secret. Its `Debug` never shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct WebhookSecret(Zeroizing<String>);

impl WebhookSecret {
    /// A new secret from the KMS's random source.
    pub async fn generate(kms: &dyn Kms) -> Result<Self, AppError> {
        let random = kms.random(SECRET_BYTES).await?;
        Ok(Self::from_key(random.expose()))
    }

    fn from_key(key: &[u8]) -> Self {
        Self(Zeroizing::new(format!("{PREFIX}{}", STANDARD.encode(key))))
    }

    /// The `whsec_…` text, returned to the owner once.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The HMAC key: the bytes after the prefix.
    pub fn key(&self) -> Result<Zeroizing<Vec<u8>>, AppError> {
        let encoded = self.0.strip_prefix(PREFIX).unwrap_or(&self.0);
        STANDARD
            .decode(encoded)
            .map(Zeroizing::new)
            .map_err(|_| AppError::new(ErrorCode::Integrity, "a webhook secret is malformed"))
    }
}

impl fmt::Debug for WebhookSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WebhookSecret(..)")
    }
}

/// A secret sealed for storage, with the KEK version that opens it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedSecret {
    pub ciphertext: Vec<u8>,
    pub kek_version: KekVersion,
}

/// `secret` of subscription `id` sealed with `tenant`'s active KEK.
pub async fn seal(
    keys: &ContentKeys,
    tenants: &mut dyn TenantRepo,
    (tenant, id): (TenantId, WebhookId),
    secret: &WebhookSecret,
) -> Result<SealedSecret, AppError> {
    let row = tenants.get(tenant).await?.ok_or_else(AppError::not_found)?;
    let active = tenants
        .active_kek(tenant)
        .await?
        .ok_or_else(|| AppError::internal("the tenant has no active KEK"))?;
    let kek = keys.kek(&active).await?;
    let context = seal_context(tenant, active.version, id);
    let ciphertext = kek
        .seal(
            cipher_kind(row.cipher),
            secret.expose().as_bytes(),
            &context,
        )
        .map_err(crypto_err)?;
    Ok(SealedSecret {
        ciphertext,
        kek_version: active.version,
    })
}

/// The secret of subscription `id`. A shredded KEK is `content_destroyed`; a ciphertext that
/// does not open (another row's) is `integrity`.
pub async fn open(
    keys: &ContentKeys,
    tenants: &mut dyn TenantRepo,
    (tenant, id): (TenantId, WebhookId),
    sealed: &SealedSecret,
) -> Result<WebhookSecret, AppError> {
    let version = sealed.kek_version;
    let row = tenants
        .kek(tenant, version)
        .await?
        .ok_or_else(|| AppError::internal(format!("KEK {version} of a tenant is missing")))?;
    let kek = keys.kek(&row).await?;
    let plain = kek
        .open(&sealed.ciphertext, &seal_context(tenant, version, id))
        .map_err(crypto_err)?;
    let text = std::str::from_utf8(&plain)
        .map_err(|_| AppError::new(ErrorCode::Integrity, "a sealed secret is not text"))?;
    Ok(WebhookSecret(Zeroizing::new(text.to_owned())))
}

/// Associated data binding a sealed secret to its tenant, KEK version and subscription.
fn seal_context(tenant: TenantId, version: KekVersion, id: WebhookId) -> Vec<u8> {
    [
        SEAL_CONTEXT_LABEL,
        tenant.as_uuid().as_bytes(),
        &version.0.to_be_bytes(),
        id.as_uuid().as_bytes(),
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::fakes::FakeWorld;
    use crate::usecases::download::testing::provision_keys;

    fn id(n: u128) -> WebhookId {
        WebhookId::from_uuid(Uuid::from_u128(n))
    }

    #[tokio::test]
    async fn a_secret_is_whsec_and_32_random_bytes() {
        let world = FakeWorld::new();
        let a = WebhookSecret::generate(&*world.services.kms).await.unwrap();
        let b = WebhookSecret::generate(&*world.services.kms).await.unwrap();
        assert!(a.expose().starts_with("whsec_"), "{}", a.expose());
        assert_eq!(a.key().unwrap().len(), SECRET_BYTES);
        assert_ne!(a, b);
        assert_eq!(format!("{a:?}"), "WebhookSecret(..)");
    }

    #[tokio::test]
    async fn a_sealed_secret_opens_for_its_subscription_only() {
        let world = FakeWorld::new();
        provision_keys(&world).await;
        let s = &world.services;
        let t = world.tenant();
        let secret = WebhookSecret::from_key(&[7; SECRET_BYTES]);
        let mut tx = s.uow.begin().await.unwrap();
        let sealed = seal(&s.keys, tx.tenants(), (t, id(1)), &secret)
            .await
            .unwrap();
        let plain = secret.expose().as_bytes();
        assert!(!sealed.ciphertext.windows(plain.len()).any(|w| w == plain));
        let opened = open(&s.keys, tx.tenants(), (t, id(1)), &sealed).await;
        assert_eq!(opened.unwrap(), secret);
        let moved = open(&s.keys, tx.tenants(), (t, id(2)), &sealed).await;
        assert_eq!(moved.unwrap_err().code(), ErrorCode::Integrity);
    }
}
