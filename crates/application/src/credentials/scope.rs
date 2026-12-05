//! What a credential's scope allows (design D-4a.1, decision C2 of D-4a.6).
//!
//! A scope only narrows: every request still passes the `ReBAC` check of the credential's
//! user. It is checked first, as a cheap pre-filter, and a request outside it is refused
//! before the graph is asked (`usecases::object_paths::authorize`: outside the folder is 404,
//! a write through a read-only credential 403).

use std::collections::BTreeSet;

use rustdrive_domain::{NodeId, Scope, within_subtree};

use crate::error::AppError;

/// A credential's read-only flag and folder root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CredentialScope {
    /// Every write is refused; the `write` scope is withheld.
    pub read_only: bool,
    /// Only this folder's subtree is reachable.
    pub root: Option<NodeId>,
}

impl CredentialScope {
    /// No restriction beyond the user's own access.
    pub const UNRESTRICTED: CredentialScope = CredentialScope {
        read_only: false,
        root: None,
    };

    /// The token scopes a request with this credential carries: `read`, plus `write` unless
    /// read-only. Never `share` or `admin` (decision C2).
    pub fn token_scopes(&self) -> BTreeSet<Scope> {
        if self.read_only {
            BTreeSet::from([Scope::Read])
        } else {
            BTreeSet::from([Scope::Read, Scope::Write])
        }
    }

    pub fn allows_write(&self) -> bool {
        !self.read_only
    }

    /// Whether the node with `ancestry` (drive root first, the node itself last) is in reach:
    /// always without a root, else when it is the root or below it.
    pub fn reaches(&self, ancestry: &[NodeId]) -> bool {
        self.root.is_none_or(|root| within_subtree(root, ancestry))
    }

    /// Whether a subtree whose top has `ancestry` holds anything in reach: the top is in reach,
    /// or the scope root lies below it (`root_ancestry`, the scope root's own ancestry). Decides
    /// which buckets a folder-scoped credential sees.
    pub fn overlaps(&self, ancestry: &[NodeId], root_ancestry: &[NodeId]) -> bool {
        let Some(top) = ancestry.last() else {
            return false;
        };
        self.reaches(ancestry) || within_subtree(*top, root_ancestry)
    }

    /// 403 `forbidden` for a read-only credential.
    pub fn require_write(&self) -> Result<(), AppError> {
        if self.allows_write() {
            Ok(())
        } else {
            Err(AppError::forbidden("this credential is read-only"))
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::error::ErrorCode;

    fn id(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    /// Drive root 1, folder 2 below it, folder 3 below 2; folder 4 is a sibling of 2.
    fn ancestry(of: u128) -> Vec<NodeId> {
        match of {
            1 => vec![id(1)],
            2 => vec![id(1), id(2)],
            3 => vec![id(1), id(2), id(3)],
            _ => vec![id(1), id(4)],
        }
    }

    fn scoped(read_only: bool, root: Option<u128>) -> CredentialScope {
        CredentialScope {
            read_only,
            root: root.map(id),
        }
    }

    #[test]
    fn read_only_withholds_the_write_scope() {
        assert_eq!(
            scoped(true, None).token_scopes(),
            BTreeSet::from([Scope::Read])
        );
        let full = CredentialScope::UNRESTRICTED.token_scopes();
        assert_eq!(full, BTreeSet::from([Scope::Read, Scope::Write]));
        assert!(!full.contains(&Scope::Admin));
    }

    #[test]
    fn read_only_refuses_writes() {
        let err = scoped(true, None).require_write().unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
        assert!(scoped(false, Some(2)).require_write().is_ok());
    }

    #[test]
    fn a_root_reaches_itself_and_below_only() {
        let scope = scoped(false, Some(2));
        assert!(scope.reaches(&ancestry(2)));
        assert!(scope.reaches(&ancestry(3)));
        assert!(!scope.reaches(&ancestry(1)), "the drive root is above");
        assert!(!scope.reaches(&ancestry(4)), "a sibling folder");
        assert!(CredentialScope::UNRESTRICTED.reaches(&ancestry(4)));
    }

    #[test]
    fn a_subtree_overlaps_when_it_holds_the_root_or_lies_below_it() {
        let scope = scoped(false, Some(2));
        let root = ancestry(2);
        assert!(
            scope.overlaps(&ancestry(1), &root),
            "the drive holds the root"
        );
        assert!(scope.overlaps(&ancestry(3), &root), "below the root");
        assert!(!scope.overlaps(&ancestry(4), &root), "a sibling");
        assert!(!scope.overlaps(&[], &root));
        assert!(CredentialScope::UNRESTRICTED.overlaps(&ancestry(4), &[]));
    }
}
