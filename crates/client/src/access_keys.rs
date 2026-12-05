//! Credentials for the S3 and WebDAV endpoints (phase 4a): the caller's access keys and app
//! passwords (`/v1/access-keys`), and the tenant's S3 bucket aliases
//! (`/v1/admin/bucket-aliases`, `rustdrive:admin`).

use reqwest::Method;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::access_keys::{AccessKeyList, CreateAccessKeyRequest, CreatedAccessKey};
use rustdrive_api_types::bucket_aliases::{BucketAlias, BucketAliasList, CreateBucketAliasRequest};

use crate::client::Client;
use crate::error::Result;

const V1: &str = "v1";
const ACCESS_KEYS: &str = "access-keys";
const ADMIN: &str = "admin";
const BUCKET_ALIASES: &str = "bucket-aliases";

impl Client {
    /// `POST /v1/access-keys` (`createAccessKey`): the secret is in this answer only.
    pub async fn create_access_key(
        &self,
        request: &CreateAccessKeyRequest,
    ) -> Result<CreatedAccessKey> {
        let builder = self.request(Method::POST, &[V1, ACCESS_KEYS]).json(request);
        self.json(builder).await
    }

    /// `GET /v1/access-keys` (`listAccessKeys`): the caller's own, newest first, no secrets.
    pub async fn list_access_keys(&self, query: &PageQuery) -> Result<AccessKeyList> {
        let builder = self.request(Method::GET, &[V1, ACCESS_KEYS]).query(query);
        self.json(builder).await
    }

    /// `DELETE /v1/access-keys/{id}` (`revokeAccessKey`): the owner or a tenant admin.
    pub async fn revoke_access_key(&self, key_id: &str) -> Result<()> {
        let builder = self.request(Method::DELETE, &[V1, ACCESS_KEYS, key_id]);
        self.empty(builder).await.map(drop)
    }

    /// `GET /v1/admin/bucket-aliases` (`listBucketAliases`).
    pub async fn list_bucket_aliases(&self, query: &PageQuery) -> Result<BucketAliasList> {
        let builder = self
            .request(Method::GET, &[V1, ADMIN, BUCKET_ALIASES])
            .query(query);
        self.json(builder).await
    }

    /// `POST /v1/admin/bucket-aliases` (`createBucketAlias`): a name taken by a drive slug or
    /// another alias is 409 `name_conflict`.
    pub async fn create_bucket_alias(
        &self,
        request: &CreateBucketAliasRequest,
    ) -> Result<BucketAlias> {
        let builder = self
            .request(Method::POST, &[V1, ADMIN, BUCKET_ALIASES])
            .json(request);
        self.json(builder).await
    }

    /// `DELETE /v1/admin/bucket-aliases/{name}` (`deleteBucketAlias`).
    pub async fn delete_bucket_alias(&self, name: &str) -> Result<()> {
        let builder = self.request(Method::DELETE, &[V1, ADMIN, BUCKET_ALIASES, name]);
        self.empty(builder).await.map(drop)
    }
}
