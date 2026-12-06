//! IPFS pins of file versions (phase 6, decisions C2, C5 and C7).
//!
//! A pin is a per-file-version record: the blob behind a version is shared by every file of the
//! tenant with the same plaintext (convergent dedup), so the record never lives on the blob.
//! The pin on the IPFS node is per CID and is released only when no live record of the tenant
//! references that CID. Pins always carry the stored ciphertext, never plaintext.

use std::fmt;

use crate::Timestamp;
use crate::error::DomainError;
use crate::ids::{BlobId, NodeId, PinId, SubjectId, TenantId, VersionId};
use crate::tenant::KekVersion;

/// Longest CID or IPNS name accepted (a CIDv1 of a SHA-256 multihash is 59 characters).
const MAX_ID_CHARS: usize = 128;
/// Shortest one: a multibase prefix and a few characters of a multihash.
const MIN_ID_CHARS: usize = 8;

/// A content identifier as Rustdrive records it: CIDv1 in lower-case base32 (multibase prefix
/// `b`), as `ipfs add --cid-version=1` prints it. Only the textual form is checked here; the
/// local UnixFS builder (`application::ipfs::unixfs`) computes the value.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Cid(String);

impl Cid {
    pub fn parse(value: impl Into<String>) -> Result<Self, DomainError> {
        let value = value.into();
        let base32 = |b: u8| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b);
        if value.starts_with('b') && bounded(&value) && value.bytes().all(base32) {
            Ok(Self(value))
        } else {
            Err(DomainError::InvalidCid)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An IPNS name as Kubo prints it: a CIDv1 of a libp2p key in base36 (multibase prefix `k`).
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IpnsName(String);

impl IpnsName {
    pub fn parse(value: impl Into<String>) -> Result<Self, DomainError> {
        let value = value.into();
        let base36 = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        if value.starts_with('k') && bounded(&value) && value.bytes().all(base36) {
            Ok(Self(value))
        } else {
            Err(DomainError::InvalidCid)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn bounded(value: &str) -> bool {
    (MIN_ID_CHARS..=MAX_ID_CHARS).contains(&value.len())
}

macro_rules! text_value {
    ($name:ident) => {
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), self.0)
            }
        }
    };
}

text_value!(Cid);
text_value!(IpnsName);

/// Declares a fieldless enum with stable wire names: `ALL`, `as_str`, `parse` and `Display`.
macro_rules! wire_enum {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident => $wire:literal,)* }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum $name {
            $($(#[$vdoc])* $variant,)*
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant,)*];

            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $wire,)*
                }
            }

            pub fn parse(value: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.as_str() == value)
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

pub(crate) use wire_enum;

wire_enum! {
    /// Where one file version's pin stands (`ipfs_pins.state`).
    PinState {
        /// `ipfs.pin` is queued or running.
        Pinning => "pinning",
        /// Added, CID verified and pinned.
        Pinned => "pinned",
        /// The job gave up (`reason`, such as `cid_mismatch`); nothing is pinned for it.
        Failed => "failed",
        /// `ipfs.unpin` is queued or running.
        Unpinning => "unpinning",
        /// Rustdrive no longer pins it; other IPFS nodes may still hold the content.
        Unpinned => "unpinned",
    }
}

impl PinState {
    /// A live record holds (or is about to hold) the CID's pin: at most one per file version,
    /// and the IPFS node's pin stays while any live record of the tenant names the CID.
    pub fn is_live(self) -> bool {
        matches!(
            self,
            PinState::Pinning | PinState::Pinned | PinState::Unpinning
        )
    }
}

wire_enum! {
    /// A remote pinning service's status (Pinning Service API `Status`).
    RemotePinState {
        Queued => "queued",
        Pinning => "pinning",
        Pinned => "pinned",
        Failed => "failed",
    }
}

wire_enum! {
    /// How a worker reaches IPFS (`ipfs.mode`, decision C7).
    IpfsMode {
        /// No IPFS: pin routes answer 503 `unavailable`.
        Off => "off",
        /// One Kubo next to each worker; refused when more than one worker runs.
        Sidecar => "sidecar",
        /// IPFS Cluster, whose pin set is replicated.
        Cluster => "cluster",
    }
}

/// One file version's pin record (`ipfs_pins`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpfsPin {
    pub id: PinId,
    pub tenant: TenantId,
    pub node: NodeId,
    pub version: VersionId,
    /// The version's blob when the pin was requested; no foreign key, so a purged version
    /// leaves a detectable orphan for `ipfs.orphan_sweep`.
    pub blob: BlobId,
    /// Known once the job has added and verified the content.
    pub cid: Option<Cid>,
    pub state: PinState,
    /// Why the pin failed (`cid_mismatch`, `blob_missing`, ...); never content.
    pub reason: Option<String>,
    pub requested_by: SubjectId,
    pub remote_state: Option<RemotePinState>,
    /// The remote service's request ID, to poll and remove the remote pin.
    pub remote_request_id: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A tenant's remote Pinning Service API settings (`ipfs_remote_pinning`). The access token is
/// sealed under the tenant KEK (associated data: tenant, KEK version) and never returned.
#[derive(Clone, PartialEq, Eq)]
pub struct RemotePinning {
    pub tenant: TenantId,
    /// `https://` URL of the service; checked by the egress guard with the tenant allowlist.
    pub endpoint: String,
    pub sealed_token: Vec<u8>,
    pub kek_version: KekVersion,
    pub enabled: bool,
    pub updated_by: SubjectId,
    pub updated_at: Timestamp,
}

impl fmt::Debug for RemotePinning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemotePinning")
            .field("tenant", &self.tenant)
            .field("endpoint", &self.endpoint)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

/// A worker's IPFS heartbeat (`ipfs_worker_heartbeats`, installation-wide): readiness fails in
/// `sidecar` mode when another worker was seen recently (decision C7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerHeartbeat {
    pub node_id: String,
    pub mode: IpfsMode,
    pub endpoint: Option<String>,
    pub seen_at: Timestamp,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cids_are_lower_case_base32_v1() {
        let raw = "bafkreihdwdcefgh4dqkjv67uzcmw7ojee6xedzdetojuzjevtenxquvyku";
        assert_eq!(Cid::parse(raw).unwrap().as_str(), raw);
        let dag = "bafybeigdyrzt5sfp7udm7hu76uh7y26nf3efuylqabf3oclgtqy55fbzdi";
        assert!(Cid::parse(dag).is_ok());
        for bad in [
            "",
            "QmYwAPJzv5CZsnA625s3Xf2nemtYgPpHdWEz79ojWnPbdG",
            "BAFKREIHDWDCEFGH4DQKJV67UZCMW7OJEE6XEDZDETOJUZJEVTENXQUVYKU",
            "bafkrei/../x",
            "bafk",
            &format!("b{}", "a".repeat(200)),
        ] {
            assert_eq!(Cid::parse(bad), Err(DomainError::InvalidCid), "{bad}");
        }
    }

    #[test]
    fn ipns_names_are_base36_keys() {
        let name = "k51qzi5uqu5dlvj2baxnqndepeb86cbk3ng7n3i46uzyxzyqj2xjonzllnv0v8";
        assert!(IpnsName::parse(name).is_ok());
        assert!(IpnsName::parse("bafkreihdwdcefgh4dqkjv67uzcmw7oj").is_err());
        assert!(IpnsName::parse("k51-Q").is_err());
    }

    #[test]
    fn pin_states_round_trip_and_live_ones_hold_the_pin() {
        for s in PinState::ALL {
            assert_eq!(PinState::parse(s.as_str()), Some(*s));
        }
        let live: Vec<_> = PinState::ALL.iter().filter(|s| s.is_live()).collect();
        assert_eq!(
            live,
            [&PinState::Pinning, &PinState::Pinned, &PinState::Unpinning]
        );
        assert_eq!(PinState::parse("gone"), None);
        assert_eq!(IpfsMode::parse("cluster"), Some(IpfsMode::Cluster));
        assert_eq!(RemotePinState::Queued.to_string(), "queued");
    }

    #[test]
    fn remote_pinning_debug_hides_the_token() {
        let settings = RemotePinning {
            tenant: TenantId::from_uuid(uuid::Uuid::nil()),
            endpoint: "https://pins.example.com".into(),
            sealed_token: b"secret".to_vec(),
            kek_version: KekVersion::FIRST,
            enabled: true,
            updated_by: SubjectId::new("root"),
            updated_at: Timestamp::UNIX_EPOCH,
        };
        let text = format!("{settings:?}");
        assert!(!text.contains("115, 101"), "{text}");
        assert!(text.contains("pins.example.com"));
    }
}
