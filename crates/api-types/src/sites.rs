//! Published sites (phase 6): `/v1/folders/{folderId}/site` and `/v1/sites`. Publishing is the
//! one way plaintext leaves Rustdrive: it needs `rustdrive:write`, `drive.site.publish`,
//! manage access to the folder and the confirmation token of a preview.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

/// Where a site is published.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SiteTarget {
    /// The `sites` role at `https://<slug>.<sites domain>`.
    Rustdrive,
    /// A UnixFS directory pinned on IPFS behind a per-site IPNS name.
    Ipfs,
    /// Plaintext data items and a path manifest on Arweave: permanent, charged to credits.
    Arweave,
}

/// Where a site stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SiteState {
    /// The IPFS or Arweave build is queued or running.
    Building,
    Published,
    /// The last build failed; the previous snapshot, if any, is still served.
    Failed,
    Unpublished,
}

/// `POST /v1/folders/{folderId}/site`. Without `confirmationToken` the answer is a preview and
/// nothing is published; with the preview's token the snapshot is taken. Republishing a
/// published folder takes a new snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublishSiteRequest {
    pub target: SiteTarget,
    /// 3 to 63 characters of `a-z`, `0-9` and `-`, starting and ending with a letter or digit;
    /// unique across the installation (409 `slug_taken`); reserved names are 400.
    #[schema(example = "team-handbook")]
    pub slug: String,
    /// IPFS target only (422 otherwise): the answer names the DNSLink record to create.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_domain: Option<String>,
    /// Serve the root `index.html` for unknown paths.
    #[serde(default)]
    pub spa_fallback: bool,
    /// List directories without an index file (Rustdrive target; off by default).
    #[serde(default)]
    pub listings: bool,
    /// The site's `Content-Security-Policy` (Rustdrive target); the installation default
    /// (`default-src 'self'`) when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csp: Option<String>,
    /// Arweave target only: an ArNS name the tenant manages elsewhere, recorded and shown,
    /// never registered by Rustdrive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arns_name: Option<String>,
    /// The preview's token: single-use, valid for 10 minutes, bound to the caller, the folder
    /// and these parameters, the file count and the total size. A used, expired or
    /// mismatched token (the folder changed since the preview) is 409 `confirmation_invalid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_token: Option<String>,
}

/// The preview of a publish: what will become public, and the token that confirms it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SitePreview {
    pub target: SiteTarget,
    pub slug: String,
    /// The public URL (`https://<slug>.<sites domain>`, the IPNS gateway URL, or the manifest
    /// URL once known).
    pub url: String,
    pub file_count: u32,
    pub total_bytes: u64,
    /// Trashed, quarantined and infected files and shortcuts left out of the snapshot.
    pub skipped: u32,
    /// Arweave target: the cost in winston, reserved on confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<String>,
    /// `true` for the Arweave target: the content can never be removed.
    pub permanent: bool,
    /// What the user must accept: the files become public in plaintext (and permanent on
    /// Arweave).
    pub notice: String,
    pub confirmation_token: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

/// A site.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Site {
    pub id: Uuid,
    pub folder_id: Uuid,
    pub slug: String,
    pub target: SiteTarget,
    pub state: SiteState,
    pub url: String,
    /// The snapshot being served (or built).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<Uuid>,
    pub file_count: u32,
    pub spa_fallback: bool,
    pub listings: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_domain: Option<String>,
    /// IPFS target with a custom domain: the TXT record to create, e.g.
    /// `_dnslink.docs.example.com TXT "dnslink=/ipns/k51…"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dnslink_record: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipns_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipfs_root_cid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arweave_manifest_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arns_name: Option<String>,
    pub published_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub published_at: OffsetDateTime,
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub unpublished_at: Option<OffsetDateTime>,
}

/// `DELETE /v1/folders/{folderId}/site`: the site and what unpublishing means for its target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UnpublishedSite {
    pub site: Site,
    /// Rustdrive: stops within 60 s. IPFS: the old record may resolve until it expires.
    /// Arweave: the content stays permanently available on the network.
    pub notice: String,
}

/// `GET /v1/sites` (`rustdrive:read`): the caller's sites, every site of the tenant for a
/// tenant admin, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SiteList {
    pub sites: Vec<Site>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_requests_default_their_flags_and_refuse_unknown_fields() {
        let request: PublishSiteRequest =
            serde_json::from_str(r#"{"target":"ipfs","slug":"docs"}"#).unwrap();
        assert_eq!(request.target, SiteTarget::Ipfs);
        assert!(!request.spa_fallback && !request.listings);
        assert!(request.confirmation_token.is_none());
        let unknown = r#"{"target":"rustdrive","slug":"docs","fileCount":1}"#;
        assert!(serde_json::from_str::<PublishSiteRequest>(unknown).is_err());
    }
}
