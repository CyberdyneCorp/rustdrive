//! Share links and the hashed tokens that share links and file requests are opened with.
//!
//! A link resolves locally, never through the `ReBAC` graph (decision B8): its row names a
//! root node, a role and constraints, and [`LinkGrant`] decides what the link reaches. The
//! subtree rule is a pure function over the target's ancestry, the IDs from the drive root down
//! to the target (the ltree path of `nodes.path`).

use std::fmt;

use crate::Timestamp;
use crate::access::Access;
use crate::ids::{DriveId, LinkId, NodeId, SubjectId, TenantId};

/// SHA-256 of a link or file-request token. Tokens themselves are never stored.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TokenHash(pub [u8; 32]);

impl fmt::Debug for TokenHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokenHash(..)")
    }
}

/// What a link lets its holder do. Ordered weakest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LinkRole {
    View,
    Comment,
    Edit,
}

impl LinkRole {
    pub const ALL: [LinkRole; 3] = [LinkRole::View, LinkRole::Comment, LinkRole::Edit];

    pub fn access(self) -> Access {
        match self {
            LinkRole::View => Access::Read,
            LinkRole::Comment => Access::Comment,
            LinkRole::Edit => Access::Write,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LinkRole::View => "view",
            LinkRole::Comment => "comment",
            LinkRole::Edit => "edit",
        }
    }
}

/// Why a link answers 410.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkGone {
    Expired,
    Revoked,
    DownloadCapReached,
    /// The creator no longer holds `manage` on the linked node.
    CreatorLostAccess,
    /// The linked node is trashed or deleted.
    NodeGone,
}

impl LinkGone {
    pub fn as_str(self) -> &'static str {
        match self {
            LinkGone::Expired => "expired",
            LinkGone::Revoked => "revoked",
            LinkGone::DownloadCapReached => "download_cap_reached",
            LinkGone::CreatorLostAccess => "creator_lost_access",
            LinkGone::NodeGone => "node_gone",
        }
    }
}

/// A share link (a row of `share_links`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareLink {
    pub id: LinkId,
    pub tenant: TenantId,
    pub drive: DriveId,
    /// The linked file or folder: the root of everything the link reaches.
    pub node: NodeId,
    pub role: LinkRole,
    pub token_hash: TokenHash,
    /// Argon2id PHC string; `None` without a password.
    pub password_hash: Option<String>,
    pub expires_at: Option<Timestamp>,
    pub max_downloads: Option<u32>,
    pub downloads: u32,
    pub created_by: SubjectId,
    pub created_at: Timestamp,
    pub revoked_at: Option<Timestamp>,
}

impl ShareLink {
    /// The constraints stored on the link itself, checked in a fixed order. Creator access
    /// and the node's trash state need lookups; the use case checks them after this.
    pub fn usable_at(&self, now: Timestamp) -> Result<(), LinkGone> {
        if self.revoked_at.is_some() {
            return Err(LinkGone::Revoked);
        }
        if self.expires_at.is_some_and(|at| at <= now) {
            return Err(LinkGone::Expired);
        }
        Ok(())
    }

    /// Whether one more download is allowed.
    pub fn may_download(&self) -> Result<(), LinkGone> {
        match self.max_downloads {
            Some(cap) if self.downloads >= cap => Err(LinkGone::DownloadCapReached),
            _ => Ok(()),
        }
    }

    /// Whether the link shows thumbnails: only without a download cap, since a 512-pixel
    /// picture is a usable copy that would not count (thumbnails TH10).
    pub fn gives_thumbnails(&self) -> bool {
        self.max_downloads.is_none()
    }

    pub fn has_password(&self) -> bool {
        self.password_hash.is_some()
    }

    pub fn grant(&self) -> LinkGrant {
        LinkGrant {
            root: self.node,
            role: self.role,
        }
    }
}

/// What a resolved link grants: its role on its root and the root's descendants (design D-2.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkGrant {
    pub root: NodeId,
    pub role: LinkRole,
}

impl LinkGrant {
    /// The access the link gives on the node whose ancestry (drive root first, the node itself
    /// last) is `ancestry`; `None` outside the subtree, which surfaces as 404 (decision B11).
    pub fn access_to(&self, ancestry: &[NodeId]) -> Option<Access> {
        within_subtree(self.root, ancestry).then(|| self.role.access())
    }
}

/// Whether the node with `ancestry` (drive root first, the node itself last) is `root` or a
/// descendant of it.
pub fn within_subtree(root: NodeId, ancestry: &[NodeId]) -> bool {
    ancestry.contains(&root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Duration;
    use uuid::Uuid;

    fn id(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    fn link() -> ShareLink {
        ShareLink {
            id: LinkId::from_uuid(Uuid::from_u128(1)),
            tenant: TenantId::from_uuid(Uuid::from_u128(0xA)),
            drive: DriveId::from_uuid(Uuid::from_u128(2)),
            node: id(10),
            role: LinkRole::View,
            token_hash: TokenHash([0; 32]),
            password_hash: None,
            expires_at: None,
            max_downloads: None,
            downloads: 0,
            created_by: SubjectId::new("owner"),
            created_at: Timestamp::UNIX_EPOCH,
            revoked_at: None,
        }
    }

    #[test]
    fn a_link_reaches_its_root_and_descendants_only() {
        let grant = LinkGrant {
            root: id(10),
            role: LinkRole::View,
        };
        // Drive root 1, folder 10 (the link), subfolder 11, file 12; sibling 20.
        assert_eq!(grant.access_to(&[id(1), id(10)]), Some(Access::Read));
        assert_eq!(
            grant.access_to(&[id(1), id(10), id(11), id(12)]),
            Some(Access::Read)
        );
        assert_eq!(grant.access_to(&[id(1)]), None, "an ancestor");
        assert_eq!(grant.access_to(&[id(1), id(20)]), None, "a sibling");
        assert_eq!(grant.access_to(&[]), None);
    }

    #[test]
    fn link_roles_map_to_access_levels() {
        let levels: Vec<Access> = LinkRole::ALL.iter().map(|r| r.access()).collect();
        assert_eq!(levels, [Access::Read, Access::Comment, Access::Write]);
    }

    #[test]
    fn expiry_and_revocation_make_a_link_gone() {
        let now = Timestamp::UNIX_EPOCH + Duration::days(1);
        let mut l = link();
        assert_eq!(l.usable_at(now), Ok(()));
        l.expires_at = Some(now);
        assert_eq!(l.usable_at(now), Err(LinkGone::Expired));
        l.expires_at = Some(now + Duration::seconds(1));
        assert_eq!(l.usable_at(now), Ok(()));
        l.revoked_at = Some(now);
        assert_eq!(l.usable_at(now), Err(LinkGone::Revoked));
    }

    #[test]
    fn the_download_cap_counts_served_downloads() {
        let mut l = link();
        assert_eq!(l.may_download(), Ok(()));
        l.max_downloads = Some(3);
        l.downloads = 2;
        assert_eq!(l.may_download(), Ok(()));
        l.downloads = 3;
        assert_eq!(l.may_download(), Err(LinkGone::DownloadCapReached));
    }

    #[test]
    fn only_a_link_without_a_cap_gives_thumbnails() {
        let mut l = link();
        assert!(l.gives_thumbnails());
        l.max_downloads = Some(3);
        assert!(!l.gives_thumbnails(), "a cap, downloads left");
        l.downloads = 3;
        assert!(!l.gives_thumbnails(), "a cap, none left");
    }

    #[test]
    fn token_hashes_do_not_print() {
        assert_eq!(format!("{:?}", TokenHash([7; 32])), "TokenHash(..)");
    }
}
