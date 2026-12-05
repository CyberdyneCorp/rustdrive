use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{
    FileRequest, FileRequestId, NodeId, ReceiptId, RequestUpload, SubjectId, TenantId, Timestamp,
    TokenHash,
};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::FileRequestRepo;
use crate::ports::page::{Page, PageRequest};

#[derive(Debug, Clone, Default)]
pub struct FileRequestTable {
    pub requests: BTreeMap<(TenantId, FileRequestId), FileRequest>,
    pub uploads: BTreeMap<(TenantId, ReceiptId), RequestUpload>,
}

impl FileRequestTable {
    fn request_mut(&mut self, tenant: TenantId, id: FileRequestId) -> Option<&mut FileRequest> {
        self.requests.get_mut(&(tenant, id))
    }
}

#[async_trait]
impl FileRequestRepo for FakeTx {
    async fn insert(&mut self, request: &FileRequest) -> Result<(), AppError> {
        let table = &mut self.state().file_requests;
        if table
            .requests
            .values()
            .any(|r| r.token_hash == request.token_hash)
        {
            return Err(AppError::conflict("token hash collision"));
        }
        table
            .requests
            .insert((request.tenant, request.id), request.clone());
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        id: FileRequestId,
    ) -> Result<Option<FileRequest>, AppError> {
        Ok(self
            .state()
            .file_requests
            .requests
            .get(&(tenant, id))
            .cloned())
    }

    async fn find_by_token(&mut self, hash: &TokenHash) -> Result<Option<FileRequest>, AppError> {
        Ok(self
            .state()
            .file_requests
            .requests
            .values()
            .find(|r| r.token_hash == *hash)
            .cloned())
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: FileRequestId,
    ) -> Result<Option<FileRequest>, AppError> {
        // The fake transaction holds the whole state, so every read is already locked.
        FileRequestRepo::get(self, tenant, id).await
    }

    async fn list_for_folder(
        &mut self,
        tenant: TenantId,
        folder: NodeId,
        created_by: Option<&SubjectId>,
        page: &PageRequest,
    ) -> Result<Page<FileRequest>, AppError> {
        let mut found: Vec<FileRequest> = self
            .state()
            .file_requests
            .requests
            .values()
            .filter(|r| r.tenant == tenant && r.folder == folder)
            .filter(|r| created_by.is_none_or(|by| r.created_by == *by))
            .cloned()
            .collect();
        found.sort_by_key(|r| std::cmp::Reverse((r.created_at, r.id)));
        Ok(paginate(found, page))
    }

    async fn update(&mut self, request: &FileRequest) -> Result<(), AppError> {
        let Some(stored) = self
            .state()
            .file_requests
            .request_mut(request.tenant, request.id)
        else {
            return Err(AppError::not_found());
        };
        stored.title.clone_from(&request.title);
        stored.instructions.clone_from(&request.instructions);
        stored.limits = request.limits.clone();
        stored.require_sign_in = request.require_sign_in;
        stored.expires_at = request.expires_at;
        Ok(())
    }

    async fn close(
        &mut self,
        tenant: TenantId,
        id: FileRequestId,
        at: Timestamp,
    ) -> Result<bool, AppError> {
        let request = self.state().file_requests.request_mut(tenant, id);
        Ok(match request {
            Some(r) if r.closed_at.is_none() => {
                r.closed_at = Some(at);
                true
            }
            _ => false,
        })
    }

    async fn delete(&mut self, tenant: TenantId, id: FileRequestId) -> Result<bool, AppError> {
        let table = &mut self.state().file_requests;
        table
            .uploads
            .retain(|(t, _), u| !(*t == tenant && u.request == id));
        Ok(table.requests.remove(&(tenant, id)).is_some())
    }

    async fn record_upload(&mut self, upload: &RequestUpload) -> Result<(), AppError> {
        let table = &mut self.state().file_requests;
        let Some(request) = table.request_mut(upload.tenant, upload.request) else {
            return Err(AppError::not_found());
        };
        request.uploads += 1;
        request.bytes += upload.size;
        table
            .uploads
            .insert((upload.tenant, upload.id), upload.clone());
        Ok(())
    }

    async fn remove_upload(&mut self, upload: &RequestUpload) -> Result<bool, AppError> {
        let table = &mut self.state().file_requests;
        let Some(stored) = table.uploads.remove(&(upload.tenant, upload.id)) else {
            return Ok(false);
        };
        if let Some(request) = table.request_mut(stored.tenant, stored.request) {
            request.uploads = request.uploads.saturating_sub(1);
            request.bytes = request.bytes.saturating_sub(stored.size);
        }
        Ok(true)
    }

    async fn upload_for_node(
        &mut self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Option<RequestUpload>, AppError> {
        Ok(self
            .state()
            .file_requests
            .uploads
            .values()
            .find(|u| u.tenant == tenant && u.node == node)
            .cloned())
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{
        DriveId, FileRequest, FileRequestId, NodeId, ReceiptId, RequestUpload, SubjectId,
        TokenHash, UploadLimits,
    };
    use uuid::Uuid;

    use crate::fakes::FakeWorld;
    use crate::ports::Clock;
    use crate::uow::UnitOfWork;

    #[tokio::test]
    async fn uploads_add_to_the_totals_and_deleting_keeps_nothing() {
        let world = FakeWorld::new();
        let t = world.tenant();
        let id = FileRequestId::from_uuid(Uuid::from_u128(1));
        let request = FileRequest {
            id,
            tenant: t,
            drive: DriveId::from_uuid(Uuid::from_u128(2)),
            folder: NodeId::from_uuid(Uuid::from_u128(3)),
            title: "Invoices".into(),
            instructions: None,
            limits: UploadLimits::default(),
            require_sign_in: false,
            token_hash: TokenHash([1; 32]),
            expires_at: None,
            closed_at: None,
            uploads: 0,
            bytes: 0,
            created_by: SubjectId::new("o"),
            created_at: world.clock.now(),
        };
        let upload = RequestUpload {
            id: ReceiptId::from_uuid(Uuid::from_u128(4)),
            tenant: t,
            request: id,
            node: NodeId::from_uuid(Uuid::from_u128(5)),
            uploader_name: "Ann".into(),
            uploader: None,
            size: 10,
            received_at: world.clock.now(),
        };
        let mut tx = world.uow.begin().await.unwrap();
        let repo = tx.file_requests();
        repo.insert(&request).await.unwrap();
        repo.record_upload(&upload).await.unwrap();
        let found = repo.upload_for_node(t, upload.node).await.unwrap();
        assert_eq!(found.as_ref(), Some(&upload));
        let stored = repo
            .find_by_token(&TokenHash([1; 32]))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((stored.uploads, stored.bytes), (1, 10));
        assert!(repo.remove_upload(&upload).await.unwrap());
        assert!(!repo.remove_upload(&upload).await.unwrap());
        let stored = repo.get(t, id).await.unwrap().unwrap();
        assert_eq!((stored.uploads, stored.bytes), (0, 0));
        repo.record_upload(&upload).await.unwrap();
        assert!(repo.close(t, id, world.clock.now()).await.unwrap());
        assert!(!repo.close(t, id, world.clock.now()).await.unwrap());
        assert!(repo.delete(t, id).await.unwrap());
        assert!(repo.get(t, id).await.unwrap().is_none());
    }
}
