//! Drives and shared-drive membership.

use std::fmt;

use crate::Timestamp;
use crate::access::Access;
use crate::error::DomainError;
use crate::ids::{DriveId, NodeId, SubjectId, TenantId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveKind {
    /// One per user (never for guests, decision A12), owned by that user.
    Personal { owner: SubjectId },
    /// Organized by its organizers; members get write access.
    Shared,
}

/// A drive. Its tree hangs off `root`, a folder node with no parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drive {
    pub id: DriveId,
    pub tenant: TenantId,
    pub kind: DriveKind,
    pub name: String,
    /// The drive's S3 bucket and WebDAV path segment (decision C6 of D-4a.6): set at creation,
    /// never changed by a rename.
    pub slug: DriveSlug,
    pub root: NodeId,
    pub created_by: SubjectId,
    pub created_at: Timestamp,
}

impl Drive {
    pub fn is_personal_of(&self, subject: &SubjectId) -> bool {
        matches!(&self.kind, DriveKind::Personal { owner } if owner == subject)
    }
}

/// A drive's bucket name: 3 to 63 characters of `a-z`, `0-9` and `-`, starting and ending
/// with a letter or digit (DNS-compatible), unique per tenant (decision C6 of D-4a.6).
///
/// `personal` is reserved: it names the caller's own personal drive. Shared drives derive their
/// slug from the name at creation ([`DriveSlug::from_name`], `-2`, `-3` on a collision); a
/// personal drive's slug is `personal-<drive ID>`, which no name derives to and which is never
/// a bucket. Migration `0700_drives_slug.sql` backfills with the same rules.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DriveSlug(String);

impl DriveSlug {
    /// The bucket name of the caller's own personal drive.
    pub const PERSONAL: &'static str = "personal";
    pub const MIN_CHARS: usize = 3;
    pub const MAX_CHARS: usize = 63;
    /// Longest slug [`Self::from_name`] derives, leaving room for a collision suffix.
    const MAX_BASE_CHARS: usize = 50;

    /// Checks the format; `personal` itself is a valid bucket name.
    pub fn parse(value: impl Into<String>) -> Result<Self, DomainError> {
        let value = value.into();
        let bytes = value.as_bytes();
        let allowed = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-';
        let edges = |b: Option<&u8>| b.is_some_and(|b| *b != b'-');
        let valid = (Self::MIN_CHARS..=Self::MAX_CHARS).contains(&bytes.len())
            && bytes.iter().all(allowed)
            && edges(bytes.first())
            && edges(bytes.last());
        if valid {
            Ok(Self(value))
        } else {
            Err(DomainError::InvalidSlug)
        }
    }

    /// The slug a shared drive named `name` starts from: lower-cased ASCII letters and digits,
    /// every other run of characters one `-`, at most 50 characters; `drive-` is prepended to
    /// one shorter than 3 characters, and `shared-` to one starting with `personal`, so derived
    /// slugs never collide with the reserved ones.
    pub fn from_name(name: &str) -> Self {
        let mut slug = String::with_capacity(name.len());
        for c in name.chars().map(|c| c.to_ascii_lowercase()) {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                slug.push(c);
            } else if !slug.is_empty() && !slug.ends_with('-') {
                slug.push('-');
            }
        }
        slug.truncate(Self::MAX_BASE_CHARS);
        let slug = slug.trim_end_matches('-');
        let slug = if slug.len() < Self::MIN_CHARS {
            format!("drive-{slug}").trim_end_matches('-').to_owned()
        } else if slug.starts_with(Self::PERSONAL) {
            format!("shared-{slug}")
        } else {
            slug.to_owned()
        };
        Self(slug)
    }

    /// The slug of personal drive `id`, which is never a bucket.
    pub fn personal(id: DriveId) -> Self {
        Self(format!("{}-{}", Self::PERSONAL, id.as_uuid().simple()))
    }

    /// `self` when free, else the first of `self-2`, `self-3`, … that `taken` does not hold.
    #[must_use]
    pub fn first_free(&self, taken: &[DriveSlug]) -> DriveSlug {
        if !taken.contains(self) {
            return self.clone();
        }
        // One of the first `taken.len() + 1` candidates is free.
        (2..)
            .take(taken.len() + 1)
            .map(|n| Self(format!("{}-{n}", self.0)))
            .find(|candidate| !taken.contains(candidate))
            .unwrap_or_else(|| self.clone())
    }

    /// Whether this is `personal`, the caller's own personal drive.
    pub fn is_personal_alias(&self) -> bool {
        self.0 == Self::PERSONAL
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DriveSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for DriveSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DriveSlug({})", self.0)
    }
}

/// An admin-defined S3 bucket name for a folder (design D-4a.2). Shares the bucket namespace
/// with drive slugs, so it follows the same rules ([`DriveSlug`]); S3 only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BucketAlias {
    pub tenant: TenantId,
    pub name: DriveSlug,
    /// The folder the bucket opens.
    pub node: NodeId,
    pub created_by: SubjectId,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DriveRole {
    Member,
    Organizer,
}

impl DriveRole {
    /// The phase-1 access rule for shared drives.
    pub fn access(self) -> Access {
        match self {
            DriveRole::Member => Access::Write,
            DriveRole::Organizer => Access::Manage,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DriveRole::Member => "member",
            DriveRole::Organizer => "organizer",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveMember {
    pub tenant: TenantId,
    pub drive: DriveId,
    pub subject: SubjectId,
    pub role: DriveRole,
    pub added_by: SubjectId,
    pub added_at: Timestamp,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slug(name: &str) -> String {
        DriveSlug::from_name(name).as_str().to_owned()
    }

    #[test]
    fn slugs_derive_from_names() {
        assert_eq!(slug("Team Docs"), "team-docs");
        assert_eq!(slug("  Finance / 2026  "), "finance-2026");
        assert_eq!(slug("Équipe Café"), "quipe-caf");
        assert_eq!(slug("A"), "drive-a");
        assert_eq!(slug("!!"), "drive");
        assert_eq!(slug("Personal stuff"), "shared-personal-stuff");
        assert_eq!(slug(&"x".repeat(80)).len(), 50);
        assert_eq!(slug(&format!("{}-tail", "y".repeat(49))), "y".repeat(49));
    }

    #[test]
    fn every_derived_slug_is_valid() {
        for name in [
            "Team Docs",
            "A",
            "!!",
            "Personal",
            "日本語",
            "a--b",
            "x".repeat(80).as_str(),
        ] {
            let derived = DriveSlug::from_name(name);
            assert_eq!(
                DriveSlug::parse(derived.as_str()).unwrap(),
                derived,
                "{name:?}"
            );
        }
    }

    #[test]
    fn slug_format() {
        for good in ["abc", "team-docs", "a1b", "personal", &"a".repeat(63)] {
            assert!(DriveSlug::parse(good).is_ok(), "{good:?}");
        }
        for bad in ["ab", "-abc", "abc-", "Abc", "a_b", "a.b", &"a".repeat(64)] {
            assert!(DriveSlug::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn collisions_take_the_next_suffix() {
        let base = DriveSlug::from_name("Docs");
        assert_eq!(base.first_free(&[]).as_str(), "docs");
        let taken = ["docs", "docs-2", "docs-4"].map(|s| DriveSlug::parse(s).unwrap());
        assert_eq!(base.first_free(&taken).as_str(), "docs-3");
    }

    #[test]
    fn personal_slugs_are_reserved_shapes() {
        let id = DriveId::from_uuid(uuid::Uuid::from_u128(0xAB));
        let slug = DriveSlug::personal(id);
        assert_eq!(slug.as_str(), "personal-000000000000000000000000000000ab");
        assert!(DriveSlug::parse(slug.as_str()).is_ok());
        assert!(!slug.is_personal_alias());
        assert!(DriveSlug::parse("personal").unwrap().is_personal_alias());
    }

    #[test]
    fn organizers_manage_and_members_write() {
        assert_eq!(DriveRole::Organizer.access(), Access::Manage);
        assert_eq!(DriveRole::Member.access(), Access::Write);
    }
}
