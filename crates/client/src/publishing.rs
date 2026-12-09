//! Phase-6 calls: IPFS pins, Arweave archives and the storage state of a file, published
//! sites, and the tenant's remote pinning, credits and anchoring settings. The `rustdrive`
//! command line has no commands for them (decision C24); the methods exist so every documented
//! operation has a typed client.

use reqwest::{Method, StatusCode};
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::anchoring::{Anchoring, PutAnchoring};
use rustdrive_api_types::credits::Credits;
use rustdrive_api_types::sites::{
    PublishSiteRequest, Site, SiteList, SitePreview, UnpublishedSite,
};
use rustdrive_api_types::storage::{
    ArchiveEstimate, ArchiveRequest, ArweaveArchive, FileStorage, IpfsPin, PutRemotePinning,
    RemotePinning,
};
use uuid::Uuid;

use crate::client::{Client, decode};
use crate::error::Result;

const V1: &str = "v1";

/// What `POST /v1/files/{fileId}/arweave` answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveOutcome {
    /// 200: no token was sent; nothing was uploaded.
    Estimate(ArchiveEstimate),
    /// 202: the confirmed archive started.
    Accepted(ArweaveArchive),
}

/// What `POST /v1/folders/{folderId}/site` answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishOutcome {
    /// 200: no token was sent; nothing was published.
    Preview(SitePreview),
    /// 201: the snapshot was taken.
    Published(Site),
}

impl Client {
    /// `POST /v1/files/{fileId}/ipfs/pin` (`pinFile`).
    pub async fn pin_file(&self, file_id: Uuid) -> Result<IpfsPin> {
        let id = file_id.to_string();
        let builder = self.request(Method::POST, &[V1, "files", &id, "ipfs", "pin"]);
        self.json(builder).await
    }

    /// `DELETE /v1/files/{fileId}/ipfs/pin` (`unpinFile`).
    pub async fn unpin_file(&self, file_id: Uuid) -> Result<IpfsPin> {
        let id = file_id.to_string();
        let builder = self.request(Method::DELETE, &[V1, "files", &id, "ipfs", "pin"]);
        self.json(builder).await
    }

    /// `GET /v1/files/{fileId}/storage` (`getFileStorage`).
    pub async fn get_file_storage(&self, file_id: Uuid) -> Result<FileStorage> {
        let id = file_id.to_string();
        let builder = self.request(Method::GET, &[V1, "files", &id, "storage"]);
        self.json(builder).await
    }

    /// `POST /v1/files/{fileId}/arweave` (`archiveFile`): an estimate without a token, the
    /// archive with the estimate's token.
    pub async fn archive_file(
        &self,
        file_id: Uuid,
        request: &ArchiveRequest,
    ) -> Result<ArchiveOutcome> {
        let id = file_id.to_string();
        let builder = self
            .request(Method::POST, &[V1, "files", &id, "arweave"])
            .json(request);
        let response = self.send(builder).await?;
        if response.status() == StatusCode::ACCEPTED {
            return decode(response).await.map(ArchiveOutcome::Accepted);
        }
        decode(response).await.map(ArchiveOutcome::Estimate)
    }

    /// `POST /v1/folders/{folderId}/site` (`publishSite`): a preview without a token, the
    /// publish with the preview's token.
    pub async fn publish_site(
        &self,
        folder_id: Uuid,
        request: &PublishSiteRequest,
    ) -> Result<PublishOutcome> {
        let id = folder_id.to_string();
        let builder = self
            .request(Method::POST, &[V1, "folders", &id, "site"])
            .json(request);
        let response = self.send(builder).await?;
        if response.status() == StatusCode::CREATED {
            return decode(response).await.map(PublishOutcome::Published);
        }
        decode(response).await.map(PublishOutcome::Preview)
    }

    /// `GET /v1/folders/{folderId}/site` (`getFolderSite`).
    pub async fn get_folder_site(&self, folder_id: Uuid) -> Result<Site> {
        let id = folder_id.to_string();
        let builder = self.request(Method::GET, &[V1, "folders", &id, "site"]);
        self.json(builder).await
    }

    /// `DELETE /v1/folders/{folderId}/site` (`unpublishSite`).
    pub async fn unpublish_site(&self, folder_id: Uuid) -> Result<UnpublishedSite> {
        let id = folder_id.to_string();
        let builder = self.request(Method::DELETE, &[V1, "folders", &id, "site"]);
        self.json(builder).await
    }

    /// `GET /v1/sites` (`listSites`).
    pub async fn list_sites(&self, query: &PageQuery) -> Result<SiteList> {
        let builder = self.request(Method::GET, &[V1, "sites"]).query(query);
        self.json(builder).await
    }

    /// `GET /v1/admin/ipfs/remote-pinning` (`getRemotePinning`).
    pub async fn get_remote_pinning(&self) -> Result<RemotePinning> {
        let builder = self.request(Method::GET, &[V1, "admin", "ipfs", "remote-pinning"]);
        self.json(builder).await
    }

    /// `PUT /v1/admin/ipfs/remote-pinning` (`putRemotePinning`).
    pub async fn put_remote_pinning(&self, settings: &PutRemotePinning) -> Result<RemotePinning> {
        let builder = self
            .request(Method::PUT, &[V1, "admin", "ipfs", "remote-pinning"])
            .json(settings);
        self.json(builder).await
    }

    /// `GET /v1/admin/credits` (`getCredits`).
    pub async fn get_credits(&self, query: &PageQuery) -> Result<Credits> {
        let builder = self
            .request(Method::GET, &[V1, "admin", "credits"])
            .query(query);
        self.json(builder).await
    }

    /// `GET /v1/admin/audit/anchoring` (`getAuditAnchoring`).
    pub async fn get_audit_anchoring(&self, query: &PageQuery) -> Result<Anchoring> {
        let builder = self
            .request(Method::GET, &[V1, "admin", "audit", "anchoring"])
            .query(query);
        self.json(builder).await
    }

    /// `PUT /v1/admin/audit/anchoring` (`putAuditAnchoring`).
    pub async fn put_audit_anchoring(&self, settings: &PutAnchoring) -> Result<Anchoring> {
        let builder = self
            .request(Method::PUT, &[V1, "admin", "audit", "anchoring"])
            .json(settings);
        self.json(builder).await
    }
}
