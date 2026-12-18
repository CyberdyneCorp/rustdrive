//! Thumbnails (change `thumbnails-previews`): the settings, the metrics and the contract suite
//! of the repository.
//!
//! [`ThumbnailSettings`] is `thumbnails.*` with the version of the decoder this build embeds.
//! `contract` (feature `fakes`) is the suite every adapter of
//! [`ThumbnailRepo`](crate::ports::ThumbnailRepo) passes. The rules are in
//! [`rustdrive_domain::thumbnail`]; the request, the `thumbnail` job and the purge are in
//! [`crate::usecases::thumbnails`], and the one function that ends a thumbnail is
//! [`crate::content::drop_thumbnails`].

#[cfg(any(test, feature = "fakes"))]
pub mod contract;
pub mod metrics;

use std::time::Duration;

use rustdrive_domain::Node;
use rustdrive_domain::thumbnail::node_qualifies;

const MIB: u64 = 1024 * 1024;

/// `thumbnails.*` (TH5, TH12), and the decoder of this build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThumbnailSettings {
    /// Off: no file offers a thumbnail, none is made or served (stored ones stay until purged).
    pub enabled: bool,
    /// The version of the decoder this build embeds, which a request compares with a stored
    /// refusal's (a newer one tries again). `None`: the build embeds no decoder, and thumbnails
    /// are off whatever `enabled` says. The binary sets it at startup; the default has none.
    pub decoder: Option<u32>,
    /// The largest file decoded.
    pub max_source_bytes: u64,
    /// The most pixels a picture may declare in its header; more is refused before decoding.
    pub max_pixels: u64,
    /// The sandbox's memory, the file included.
    pub memory_bytes: u64,
    /// How long one decode may run.
    pub timeout: Duration,
}

impl Default for ThumbnailSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            decoder: None,
            max_source_bytes: 64 * MIB,
            max_pixels: 50_000_000,
            memory_bytes: 256 * MIB,
            timeout: Duration::from_secs(10),
        }
    }
}

impl ThumbnailSettings {
    /// The decoder's version while thumbnails are on: switched on and a decoder embedded.
    pub fn active_decoder(&self) -> Option<u32> {
        self.decoder.filter(|_| self.enabled)
    }

    /// `hasThumbnail` of `node`: the feature is on and the file qualifies (TH6). A promise of an
    /// attempt, not of a picture.
    pub fn offers(&self, node: &Node) -> bool {
        self.active_decoder().is_some() && node_qualifies(node, self.max_source_bytes)
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{
        DepthLimit, DriveId, NewNode, NodeId, NodeKind, NodeName, SubjectId, TenantId, VersionId,
    };
    use time::macros::datetime;
    use uuid::Uuid;

    use super::*;

    fn photo(size: u64) -> Node {
        let new = |n: u128, kind, name: &str| NewNode {
            id: NodeId::from_uuid(Uuid::from_u128(n)),
            kind,
            name: NodeName::parse(name).unwrap(),
            created_by: SubjectId::new("alice"),
            at: datetime!(2026-12-18 12:00 UTC),
        };
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let drive = DriveId::from_uuid(Uuid::from_u128(2));
        let root = Node::root(tenant, drive, new(3, NodeKind::Folder, "root"));
        let file = new(4, NodeKind::File, "photo.jpg");
        let mut photo = Node::child_of(&root, file, DepthLimit::DEFAULT).unwrap();
        photo.mime_type = Some("image/jpeg".into());
        photo.size = size;
        photo.current_version = Some(VersionId::from_uuid(Uuid::from_u128(5)));
        photo
    }

    #[test]
    fn a_photo_offers_a_thumbnail_while_the_feature_is_on_and_it_is_small_enough() {
        let on = ThumbnailSettings {
            decoder: Some(1),
            ..ThumbnailSettings::default()
        };
        assert!(on.offers(&photo(MIB)));
        assert!(on.offers(&photo(64 * MIB)));
        assert!(!on.offers(&photo(64 * MIB + 1)), "over the size limit");
        let off = ThumbnailSettings {
            enabled: false,
            ..on
        };
        assert!(!off.offers(&photo(MIB)), "off");
        let without_decoder = ThumbnailSettings {
            decoder: None,
            ..on
        };
        assert!(!without_decoder.offers(&photo(MIB)), "no decoder embedded");
        assert_eq!(off.active_decoder(), None);
        assert_eq!(on.active_decoder(), Some(1));
    }
}
