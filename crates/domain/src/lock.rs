//! WebDAV write locks, stored centrally so every node enforces them (design D-4a.3, decision
//! C14 of D-4a.6).
//!
//! A lock is taken through WebDAV, but every write use case honors it: an unexpired lock on the
//! node, or a depth-infinity lock on an ancestor, held by another subject blocks the write
//! with 423 `locked`. The lock owner passes on REST and MCP, which cannot send an `If` header;
//! WebDAV clients must still present the token, which the interface checks.

use std::fmt;

use uuid::Uuid;

use crate::Timestamp;
use crate::error::DomainError;
use crate::ids::{NodeId, SubjectId, TenantId};

/// RFC 4918 lock scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LockScope {
    Exclusive,
    Shared,
}

impl LockScope {
    pub fn as_str(self) -> &'static str {
        match self {
            LockScope::Exclusive => "exclusive",
            LockScope::Shared => "shared",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [LockScope::Exclusive, LockScope::Shared]
            .into_iter()
            .find(|s| s.as_str() == value)
    }
}

/// RFC 4918 lock depth: the node alone, or the node and its whole subtree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LockDepth {
    Zero,
    Infinity,
}

impl LockDepth {
    pub fn as_str(self) -> &'static str {
        match self {
            LockDepth::Zero => "0",
            LockDepth::Infinity => "infinity",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [LockDepth::Zero, LockDepth::Infinity]
            .into_iter()
            .find(|d| d.as_str() == value)
    }
}

/// A lock token, `urn:uuid:<uuid>` (RFC 4918 section 6.5). Unguessable: drawn from a random
/// UUID by the caller.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LockToken(String);

impl LockToken {
    const PREFIX: &'static str = "urn:uuid:";

    pub fn new(random: Uuid) -> Self {
        Self(format!("{}{}", Self::PREFIX, random.hyphenated()))
    }

    pub fn parse(value: &str) -> Result<Self, DomainError> {
        value
            .strip_prefix(Self::PREFIX)
            .and_then(|id| Uuid::parse_str(id).ok())
            .map(Self::new)
            .ok_or(DomainError::InvalidLockToken)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for LockToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for LockToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LockToken({})", self.0)
    }
}

/// A lock on one node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DavLock {
    pub tenant: TenantId,
    pub token: LockToken,
    pub node: NodeId,
    /// The subject who took the lock.
    pub owner: SubjectId,
    /// The client's `DAV:owner` element, as XML text, returned on discovery.
    pub owner_info: Option<String>,
    pub scope: LockScope,
    pub depth: LockDepth,
    pub expires_at: Timestamp,
}

impl DavLock {
    pub fn is_expired(&self, at: Timestamp) -> bool {
        self.expires_at <= at
    }

    /// Whether this lock stops `writer` from writing a node: the lock is the node's own
    /// (`on_node`) or a depth-infinity lock of an ancestor, it has not expired, and someone
    /// else holds it. Shared locks block too: they exclude writers who hold none.
    pub fn blocks(&self, writer: &SubjectId, on_node: bool, at: Timestamp) -> bool {
        let covers = on_node || self.depth == LockDepth::Infinity;
        covers && !self.is_expired(at) && &self.owner != writer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock(depth: LockDepth, owner: &str, expires_in: i64) -> DavLock {
        DavLock {
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            token: LockToken::new(Uuid::from_u128(2)),
            node: NodeId::from_uuid(Uuid::from_u128(3)),
            owner: SubjectId::new(owner),
            owner_info: None,
            scope: LockScope::Exclusive,
            depth,
            expires_at: Timestamp::UNIX_EPOCH + time::Duration::seconds(expires_in),
        }
    }

    #[test]
    fn tokens_are_uuid_urns() {
        let token = LockToken::new(Uuid::from_u128(5));
        assert_eq!(
            token.as_str(),
            "urn:uuid:00000000-0000-0000-0000-000000000005"
        );
        assert_eq!(LockToken::parse(token.as_str()).unwrap(), token);
        for bad in ["", "urn:uuid:", "opaquelocktoken:x", "urn:uuid:nope"] {
            assert!(LockToken::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn scopes_and_depths_round_trip() {
        for scope in [LockScope::Exclusive, LockScope::Shared] {
            assert_eq!(LockScope::parse(scope.as_str()), Some(scope));
        }
        for depth in [LockDepth::Zero, LockDepth::Infinity] {
            assert_eq!(LockDepth::parse(depth.as_str()), Some(depth));
        }
        assert_eq!(LockDepth::parse("1"), None);
    }

    #[test]
    fn another_subjects_live_lock_blocks() {
        let at = Timestamp::UNIX_EPOCH;
        let bob = SubjectId::new("bob");
        assert!(lock(LockDepth::Zero, "alice", 60).blocks(&bob, true, at));
        assert!(
            !lock(LockDepth::Zero, "bob", 60).blocks(&bob, true, at),
            "owner"
        );
        assert!(
            !lock(LockDepth::Zero, "alice", 0).blocks(&bob, true, at),
            "expired"
        );
    }

    #[test]
    fn only_depth_infinity_reaches_descendants() {
        let at = Timestamp::UNIX_EPOCH;
        let bob = SubjectId::new("bob");
        assert!(!lock(LockDepth::Zero, "alice", 60).blocks(&bob, false, at));
        assert!(lock(LockDepth::Infinity, "alice", 60).blocks(&bob, false, at));
    }
}
