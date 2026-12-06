//! The phase-5 ports whose adapter has not landed yet (as decision C3 of D-4a.6).
//!
//! Phase 5 adds six transactional repositories (`webhooks`, `webhook_deliveries`,
//! `hook_components`, `hook_bindings`, `hook_runs`, `egress_settings`), each implemented by a
//! wave-2 stream (streams.md section 2). Until a stream overrides its `Tx` accessor on `PgTx`,
//! the accessor's default returns [`NotWired`], whose writes fail with 501 `not_implemented`.
//! The fakes implement them all.
//!
//! The reads that working paths make answer "nothing", which is true while no adapter can
//! have stored anything:
//!
//! - `HookBindingRepo::enabled` and `any_enabled` find no binding, so every upload's
//!   pre-commit step accepts and no post-commit job is enqueued.
//! - `EgressSettingsRepo::allowlist` is "any public host".
//! - `WebhookRepo::active` is empty and the dispatcher has no position.
//! - The retention sweeps (`delete_before`) delete nothing.
//!
//! Wave 3 removes this file and the accessor defaults once every adapter has merged.

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_domain::{
    DeliveryId, EgressAllowlist, EventSeq, HookBinding, HookBindingId, HookComponent,
    HookComponentId, HookName, HookRunRecord, HookTrigger, SubjectId, TenantId, Timestamp,
    VersionId, Webhook, WebhookAttempt, WebhookDelivery, WebhookId,
};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::ports::{
    BoundHook, DeliveryLogEntry, EgressSettingsRepo, HookBindingRepo, HookComponentRepo,
    HookRunRepo, WebhookDeliveryRepo, WebhookRepo,
};

/// A port without an adapter in this build.
#[derive(Debug, Clone, Copy, Default)]
pub struct NotWired;

impl NotWired {
    /// A `&mut` to the zero-sized `NotWired`; leaking a zero-sized box allocates nothing.
    pub(crate) fn get() -> &'static mut NotWired {
        Box::leak(Box::new(NotWired))
    }
}

fn fail<T>() -> Result<T, AppError> {
    Err(AppError::not_implemented("this repository"))
}

#[async_trait]
impl WebhookRepo for NotWired {
    async fn insert(&mut self, _: &Webhook) -> Result<(), AppError> {
        fail()
    }
    async fn get(&mut self, _: TenantId, _: WebhookId) -> Result<Option<Webhook>, AppError> {
        fail()
    }
    async fn get_for_update(
        &mut self,
        _: TenantId,
        _: WebhookId,
    ) -> Result<Option<Webhook>, AppError> {
        fail()
    }
    async fn list(
        &mut self,
        _: TenantId,
        _: Option<&SubjectId>,
        _: &PageRequest,
    ) -> Result<Page<Webhook>, AppError> {
        fail()
    }
    async fn update(&mut self, _: &Webhook) -> Result<bool, AppError> {
        fail()
    }
    async fn delete(&mut self, _: TenantId, _: WebhookId) -> Result<bool, AppError> {
        fail()
    }
    async fn active(&mut self, _: TenantId) -> Result<Vec<Webhook>, AppError> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl WebhookDeliveryRepo for NotWired {
    async fn insert_new(&mut self, _: &WebhookDelivery) -> Result<bool, AppError> {
        fail()
    }
    async fn get_for_update(
        &mut self,
        _: TenantId,
        _: DeliveryId,
    ) -> Result<Option<WebhookDelivery>, AppError> {
        fail()
    }
    async fn update(&mut self, _: &WebhookDelivery) -> Result<(), AppError> {
        fail()
    }
    async fn record_attempt(&mut self, _: &WebhookAttempt) -> Result<(), AppError> {
        fail()
    }
    async fn log(
        &mut self,
        _: TenantId,
        _: WebhookId,
        _: &PageRequest,
    ) -> Result<Page<DeliveryLogEntry>, AppError> {
        fail()
    }
    async fn abandon_open(&mut self, _: TenantId, _: WebhookId) -> Result<u64, AppError> {
        fail()
    }
    async fn has_failing(
        &mut self,
        _: TenantId,
        _: WebhookId,
        _: DeliveryId,
    ) -> Result<bool, AppError> {
        fail()
    }
    async fn delete_before(&mut self, _: Timestamp, _: u32) -> Result<u64, AppError> {
        Ok(0)
    }
    async fn dispatch_position(&mut self) -> Result<Option<EventSeq>, AppError> {
        Ok(None)
    }
    async fn set_dispatch_position(&mut self, _: EventSeq) -> Result<(), AppError> {
        fail()
    }
}

#[async_trait]
impl HookComponentRepo for NotWired {
    async fn insert(&mut self, _: &HookComponent, _: &[u8]) -> Result<(), AppError> {
        fail()
    }
    async fn next_version(&mut self, _: TenantId, _: &HookName) -> Result<u32, AppError> {
        fail()
    }
    async fn get(
        &mut self,
        _: TenantId,
        _: HookComponentId,
    ) -> Result<Option<HookComponent>, AppError> {
        fail()
    }
    async fn wasm(&mut self, _: TenantId, _: HookComponentId) -> Result<Option<Bytes>, AppError> {
        fail()
    }
    async fn list(
        &mut self,
        _: TenantId,
        _: &PageRequest,
    ) -> Result<Page<HookComponent>, AppError> {
        fail()
    }
}

#[async_trait]
impl HookBindingRepo for NotWired {
    async fn insert(&mut self, _: &HookBinding) -> Result<(), AppError> {
        fail()
    }
    async fn get(
        &mut self,
        _: TenantId,
        _: HookBindingId,
    ) -> Result<Option<HookBinding>, AppError> {
        fail()
    }
    async fn get_for_update(
        &mut self,
        _: TenantId,
        _: HookBindingId,
    ) -> Result<Option<HookBinding>, AppError> {
        fail()
    }
    async fn list(&mut self, _: TenantId, _: &PageRequest) -> Result<Page<HookBinding>, AppError> {
        fail()
    }
    async fn update(&mut self, _: &HookBinding) -> Result<bool, AppError> {
        fail()
    }
    async fn delete(&mut self, _: TenantId, _: HookBindingId) -> Result<bool, AppError> {
        fail()
    }
    async fn enabled(&mut self, _: TenantId, _: HookTrigger) -> Result<Vec<BoundHook>, AppError> {
        Ok(Vec::new())
    }
    async fn any_enabled(&mut self, _: TenantId, _: HookTrigger) -> Result<bool, AppError> {
        Ok(false)
    }
}

#[async_trait]
impl HookRunRepo for NotWired {
    async fn insert(&mut self, _: &HookRunRecord) -> Result<(), AppError> {
        fail()
    }
    async fn list(
        &mut self,
        _: TenantId,
        _: HookComponentId,
        _: &PageRequest,
    ) -> Result<Page<HookRunRecord>, AppError> {
        fail()
    }
    async fn completed(
        &mut self,
        _: TenantId,
        _: VersionId,
        _: HookBindingId,
    ) -> Result<bool, AppError> {
        fail()
    }
    async fn delete_before(&mut self, _: Timestamp, _: u32) -> Result<u64, AppError> {
        Ok(0)
    }
}

#[async_trait]
impl EgressSettingsRepo for NotWired {
    async fn allowlist(&mut self, _: TenantId) -> Result<EgressAllowlist, AppError> {
        Ok(EgressAllowlist::any())
    }
    async fn set_allowlist(
        &mut self,
        _: TenantId,
        _: &EgressAllowlist,
        _: &SubjectId,
        _: Timestamp,
    ) -> Result<(), AppError> {
        fail()
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::error::ErrorCode;

    #[tokio::test]
    async fn writes_are_not_implemented_and_working_paths_find_nothing() {
        let t = TenantId::from_uuid(Uuid::from_u128(1));
        let at = time::OffsetDateTime::UNIX_EPOCH;
        let repo = NotWired::get();
        let id = WebhookId::from_uuid(Uuid::from_u128(2));
        let err = WebhookRepo::get(repo, t, id).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotImplemented);
        let err = repo.set_dispatch_position(EventSeq(1)).await;
        assert_eq!(err.unwrap_err().code(), ErrorCode::NotImplemented);
        let page = HookComponentRepo::list(repo, t, &PageRequest::first(10)).await;
        assert_eq!(page.unwrap_err().code(), ErrorCode::NotImplemented);

        assert_eq!(repo.active(t).await.unwrap(), []);
        assert_eq!(repo.dispatch_position().await.unwrap(), None);
        assert_eq!(repo.enabled(t, HookTrigger::PreCommit).await.unwrap(), []);
        assert!(!repo.any_enabled(t, HookTrigger::PostCommit).await.unwrap());
        assert_eq!(repo.allowlist(t).await.unwrap(), EgressAllowlist::any());
        assert_eq!(
            WebhookDeliveryRepo::delete_before(repo, at, 10)
                .await
                .unwrap(),
            0
        );
        assert_eq!(HookRunRepo::delete_before(repo, at, 10).await.unwrap(), 0);
    }
}
