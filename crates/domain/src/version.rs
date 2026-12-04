//! File versions. Every content upload to a file creates one.

use crate::Timestamp;
use crate::ids::{BlobId, NodeId, SubjectId, TenantId, VersionId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub id: VersionId,
    pub tenant: TenantId,
    pub node: NodeId,
    /// 1 for the first version of a file, increasing by one per new version.
    pub number: u32,
    pub blob: BlobId,
    pub size: u64,
    pub mime_type: String,
    pub label: Option<String>,
    /// Excluded from any automatic pruning.
    pub keep_forever: bool,
    pub created_by: SubjectId,
    pub created_at: Timestamp,
}
