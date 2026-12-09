//! Decentralized copies of a file (phase 6): IPFS pins (`/v1/files/{fileId}/ipfs/pin`),
//! Arweave archives (`/v1/files/{fileId}/arweave`), the per-file storage state
//! (`/v1/files/{fileId}/storage`) and a tenant's remote pinning service
//! (`/v1/admin/ipfs/remote-pinning`). Pins and full archives carry the stored ciphertext,
//! never plaintext. Amounts of credits are winston (10^-12 AR) as decimal strings, so no
//! client loses precision.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

/// Where one file version's pin stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PinState {
    /// Queued or running: the ciphertext is being added, its CID checked, then pinned.
    Pinning,
    Pinned,
    /// See `reason` (`cid_mismatch`, ...); nothing is pinned for it.
    Failed,
    Unpinning,
    /// Rustdrive no longer pins it; other IPFS nodes that fetched the content may keep it.
    Unpinned,
}

/// A remote Pinning Service API's status for a pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemotePinState {
    Queued,
    Pinning,
    Pinned,
    Failed,
}

/// One file version's IPFS pin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IpfsPin {
    pub version_id: Uuid,
    pub state: PinState,
    /// CIDv1 (base32) of the stored ciphertext, once verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(example = "bafkreibm6jg3ux5qumhcn2b3flc3tyu6dmlb4xa7u5bf44yegnrjhc4yeq")]
    pub cid: Option<String>,
    /// Why the pin failed (`cid_mismatch`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The tenant's remote pinning service, when one is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_state: Option<RemotePinState>,
    /// The version's key was destroyed: the pinned ciphertext can no longer be decrypted.
    pub shredded: bool,
    pub requested_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// What an Arweave archive uploads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveMode {
    /// The version's ciphertext, tagged `Encrypted: true`.
    #[default]
    Full,
    /// Proof of existence only: the plaintext's SHA-256, size, MIME type and time; no file
    /// bytes. Anyone holding the same file can confirm it was anchored.
    Anchor,
}

/// Where one archive stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveState {
    /// Confirmed by the caller; the upload is queued or running.
    Pending,
    /// Handed to the bundler or gateway; confirmations are being tracked.
    Submitted,
    Confirmed,
    /// Never confirmed in the window, or refused; the credits were refunded.
    Failed,
}

/// One file version's Arweave archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ArweaveArchive {
    pub id: Uuid,
    pub version_id: Uuid,
    pub mode: ArchiveMode,
    pub state: ArchiveState,
    /// The reserved cost in winston.
    #[schema(example = "1100000")]
    pub cost: String,
    /// The data item's ID, once submitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    /// The layer-1 transaction that carries the item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_tx: Option<String>,
    pub confirmations: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_reason: Option<String>,
    /// The version's key was destroyed: the archived ciphertext can no longer be decrypted.
    pub shredded: bool,
    pub requested_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// The file's copy in the installation's own storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RustfsState {
    /// The current version's ciphertext is stored.
    pub present: bool,
    /// The current version's key was destroyed (downloads answer 410).
    pub shredded: bool,
}

/// `GET /v1/files/{fileId}/storage` (`rustdrive:read`, read access): where the file's
/// versions are stored. Lists are newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FileStorage {
    pub file_id: Uuid,
    /// The current version.
    pub version_id: Uuid,
    pub rustfs: RustfsState,
    pub ipfs: Vec<IpfsPin>,
    pub arweave: Vec<ArweaveArchive>,
}

/// `POST /v1/files/{fileId}/arweave` (`rustdrive:write`, `drive.storage.arweave_upload`,
/// write access). Without `confirmationToken` the answer is an estimate and nothing is
/// uploaded; with the token of that estimate the archive starts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArchiveRequest {
    #[serde(default)]
    pub mode: ArchiveMode,
    /// The token of the estimate for the same file, mode and cost; single-use, valid for 10
    /// minutes. A used, expired or mismatched token is 409 `confirmation_invalid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_token: Option<String>,
}

/// The estimate: what the confirmed archive will cost and the token that confirms it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveEstimate {
    pub mode: ArchiveMode,
    /// Bytes uploaded: the ciphertext's size, or the proof's for `anchor`.
    pub size: u64,
    /// The cost in winston, margin included, reserved from the tenant's credits on
    /// confirmation.
    pub cost: String,
    /// The tenant's balance now, in winston.
    pub balance: String,
    /// Always `true`: an Arweave upload cannot be removed.
    pub permanent: bool,
    /// What the user must accept: permanence, and for `anchor` that the hash proves the
    /// file's existence to anyone who has it.
    pub notice: String,
    pub confirmation_token: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

/// `GET /v1/admin/ipfs/remote-pinning` (`rustdrive:admin`, the admin role). The token is
/// never returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemotePinning {
    /// `null` when no service is configured.
    pub endpoint: Option<String>,
    pub enabled: bool,
    /// A token is stored (sealed under the tenant key).
    pub token_set: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<String>,
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub updated_at: Option<OffsetDateTime>,
}

/// `PUT /v1/admin/ipfs/remote-pinning`: configure the tenant's Pinning Service API. The
/// endpoint must be `https` and pass the egress guard with the tenant allowlist (422
/// `egress_blocked` otherwise).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PutRemotePinning {
    #[schema(example = "https://api.pinata.cloud/psa")]
    pub endpoint: String,
    /// The service's access token; absent keeps the stored one (required the first time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    pub enabled: bool,
}

/// Leaves the token out, so a logged request body never carries it.
impl std::fmt::Debug for PutRemotePinning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PutRemotePinning")
            .field("endpoint", &self.endpoint)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("enabled", &self.enabled)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_archive_request_defaults_to_full_and_refuses_unknown_fields() {
        let request: ArchiveRequest = serde_json::from_str("{}").unwrap();
        assert_eq!(request.mode, ArchiveMode::Full);
        assert!(request.confirmation_token.is_none());
        let anchor: ArchiveRequest = serde_json::from_str(r#"{"mode":"anchor"}"#).unwrap();
        assert_eq!(anchor.mode, ArchiveMode::Anchor);
        assert!(serde_json::from_str::<ArchiveRequest>(r#"{"cost":"0"}"#).is_err());
    }

    #[test]
    fn the_remote_pinning_token_is_never_serialized_back() {
        let view = RemotePinning {
            endpoint: Some("https://pins.example.com".into()),
            enabled: true,
            token_set: true,
            updated_by: None,
            updated_at: None,
        };
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["tokenSet"], true);
        assert!(json.get("token").is_none());
    }

    #[test]
    fn the_remote_pinning_token_stays_out_of_debug() {
        let put = PutRemotePinning {
            endpoint: "https://pins.example.com".into(),
            token: Some("psa-secret-token".into()),
            enabled: true,
        };
        let printed = format!("{put:?}");
        assert!(!printed.contains("psa-secret-token"), "{printed}");
        assert!(printed.contains("<redacted>") && printed.contains("pins.example.com"));
    }
}
