//! File versions (`/v1/files/{fileId}/versions`).

use reqwest::Method;
use rustdrive_api_types::versions::{
    ListVersionsQuery, UpdateVersionRequest, Version, VersionList,
};
use uuid::Uuid;

use crate::client::Client;
use crate::error::Result;
use crate::files::file_path;

fn version_path(file_id: Uuid, version_id: Uuid, rest: &[&str]) -> Vec<String> {
    let version = version_id.to_string();
    let mut segments = vec!["versions", version.as_str()];
    segments.extend_from_slice(rest);
    file_path(file_id, &segments)
}

impl Client {
    /// `GET /v1/files/{fileId}/versions` (`listVersions`): newest first.
    pub async fn list_versions(
        &self,
        file_id: Uuid,
        query: &ListVersionsQuery,
    ) -> Result<VersionList> {
        let builder = self
            .request(Method::GET, &file_path(file_id, &["versions"]))
            .query(query);
        self.json(builder).await
    }

    /// `GET /v1/files/{fileId}/versions/{versionId}` (`getVersion`).
    pub async fn get_version(&self, file_id: Uuid, version_id: Uuid) -> Result<Version> {
        self.json(self.request(Method::GET, &version_path(file_id, version_id, &[])))
            .await
    }

    /// `PATCH /v1/files/{fileId}/versions/{versionId}` (`updateVersion`): label or keep forever.
    pub async fn update_version(
        &self,
        file_id: Uuid,
        version_id: Uuid,
        request: &UpdateVersionRequest,
    ) -> Result<Version> {
        let builder = self
            .request(Method::PATCH, &version_path(file_id, version_id, &[]))
            .json(request);
        self.json(builder).await
    }

    /// `DELETE /v1/files/{fileId}/versions/{versionId}` (`deleteVersion`); the current version
    /// cannot be deleted (409).
    pub async fn delete_version(&self, file_id: Uuid, version_id: Uuid) -> Result<()> {
        let builder = self.request(Method::DELETE, &version_path(file_id, version_id, &[]));
        self.empty(builder).await.map(drop)
    }

    /// `POST /v1/files/{fileId}/versions/{versionId}/restore` (`restoreVersion`): make a copy
    /// of an old version the new current version.
    pub async fn restore_version(&self, file_id: Uuid, version_id: Uuid) -> Result<Version> {
        let path = version_path(file_id, version_id, &["restore"]);
        self.json(self.request(Method::POST, &path)).await
    }
}
