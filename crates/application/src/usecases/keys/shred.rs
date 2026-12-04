//! Crypto-shredding: one blob's DEK, or every KEK of a tenant.

use rustdrive_domain::{
    BlobState, EventKind, KekState, KekVersion, NewEvent, RotationState, SubjectId, TenantId,
    VersionId,
};
use serde_json::Value;

use super::{KeyManager, ShredTarget, active_kek, running_rotation, tenant_row};
use crate::error::AppError;
use crate::uow::Tx;

impl KeyManager {
    /// Crypto-shreds `target` in `tenant`, recording an audited `key.*` event. Irreversible.
    pub async fn shred(
        &self,
        tenant: TenantId,
        actor: &SubjectId,
        target: ShredTarget,
    ) -> Result<(), AppError> {
        match target {
            ShredTarget::Blob { version } => self.shred_blob(tenant, actor, version).await,
            ShredTarget::Tenant { confirm } if confirm == tenant => {
                self.shred_tenant(tenant, actor).await
            }
            ShredTarget::Tenant { .. } => Err(AppError::invalid(
                "the confirmation does not name the caller's tenant",
            )),
        }
    }

    /// Destroys the DEK of the blob behind `version`. Shredding a destroyed blob again changes
    /// nothing and records nothing.
    async fn shred_blob(
        &self,
        tenant: TenantId,
        actor: &SubjectId,
        version: VersionId,
    ) -> Result<(), AppError> {
        let mut tx = self.uow.begin().await?;
        let found = tx.version_history().get(tenant, version).await?;
        let version = found.ok_or_else(AppError::not_found)?;
        let blob = tx
            .blobs()
            .get(tenant, version.blob)
            .await?
            .ok_or_else(|| AppError::internal("a version's blob is missing"))?;
        if blob.state == BlobState::Destroyed {
            return Ok(());
        }
        tx.blobs().destroy(tenant, blob.id).await?;
        let event = NewEvent::new(tenant, EventKind::KeyDekShredded, Some(actor.clone()))
            .node_id(version.node)
            .field("version", version.id.to_string())
            .field("blob", blob.id.to_string());
        tx.events().append(&event).await?;
        tx.commit().await
    }

    /// Destroys every KEK version of `tenant` and activates a fresh one, so all existing
    /// content is unreadable and new uploads still work. A running rotation fails.
    async fn shred_tenant(&self, tenant: TenantId, actor: &SubjectId) -> Result<(), AppError> {
        let mut tx = self.uow.begin().await?;
        let row = tenant_row(tx.tenants(), tenant).await?;
        let current = active_kek(tx.tenants(), tenant).await?.version;
        drop(tx);
        let fresh = self.new_kek(&row, current.next()).await?;

        let mut tx = self.uow.begin().await?;
        let destroyed = destroy_keks(&mut *tx, tenant, current).await?;
        // A concurrent rotation inserted this version first: `conflict`.
        tx.tenants().insert_kek(&fresh).await?;
        self.fail_running_rotation(&mut *tx, tenant).await?;
        let event = NewEvent::new(tenant, EventKind::KeyKekShredded, Some(actor.clone()))
            .field("destroyed_versions", Value::Array(destroyed))
            .field("new_kek_version", fresh.version.0);
        tx.events().append(&event).await?;
        tx.commit().await?;
        self.keys.invalidate(tenant);
        Ok(())
    }

    async fn fail_running_rotation(
        &self,
        tx: &mut dyn Tx,
        tenant: TenantId,
    ) -> Result<(), AppError> {
        let Some(mut rotation) = running_rotation(tx.tenants(), tenant).await? else {
            return Ok(());
        };
        rotation.state = RotationState::Failed;
        rotation.finished_at = Some(self.clock.now());
        rotation.error = Some("the tenant's KEKs were shredded".into());
        tx.tenants().update_rotation(&rotation).await
    }
}

/// Destroys every KEK version up to `current` that is not destroyed yet; returns their
/// numbers. Versions only grow and the active one is the newest, so this covers every KEK.
async fn destroy_keks(
    tx: &mut dyn Tx,
    tenant: TenantId,
    current: KekVersion,
) -> Result<Vec<Value>, AppError> {
    let mut destroyed = Vec::new();
    for version in (KekVersion::FIRST.0..=current.0).map(KekVersion) {
        let kek = tx.tenants().kek(tenant, version).await?;
        if kek.is_some_and(|k| k.state != KekState::Destroyed) {
            tx.tenants()
                .set_kek_state(tenant, version, KekState::Destroyed)
                .await?;
            destroyed.push(Value::from(version.0));
        }
    }
    Ok(destroyed)
}
