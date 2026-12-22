//! Thumbnails (change `thumbnails-previews`, decisions TH1, TH3, TH5, TH6 and TH7).
//!
//! A thumbnail belongs to a content (a blob), not to a file: copies, restored versions and
//! identical uploads share it. What is known about one is a [`Thumbnail`] record: the picture
//! ([`ThumbnailState::Ready`]), a refusal that is the file's own fault
//! ([`ThumbnailState::Refused`], kept until a newer decoder), or a failure that is not
//! ([`ThumbnailState::Failed`], tried again after [`RETRY_AFTER_FAILURE`]). A thumbnail being
//! made is a job, not a record.
//!
//! [`qualifies`] says whether a file may have one (`hasThumbnail`): its declared type, or the
//! extension of its name when the type is generic, and its size. It promises an attempt, not a
//! picture: the decoder decides the format from the content.

use std::fmt;
use std::time::Duration;

use crate::Timestamp;
use crate::ids::{BlobId, TenantId};
use crate::ipfs::wire_enum;
use crate::node::{Node, NodeKind};

/// How long a failure that is not the file's fault waits before another attempt (TH5).
pub const RETRY_AFTER_FAILURE: Duration = Duration::from_hours(1);

/// The longer side of a thumbnail in pixels: release 1 makes one size, 512 (TH3). The table's key
/// includes it, so another size can be added later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ThumbnailSize(u16);

impl ThumbnailSize {
    /// The one size of release 1.
    pub const DEFAULT: Self = Self(512);
    pub const MIN: u16 = 16;
    pub const MAX: u16 = 4096;

    /// `None` outside `MIN..=MAX`.
    pub const fn new(pixels: u16) -> Option<Self> {
        if pixels >= Self::MIN && pixels <= Self::MAX {
            Some(Self(pixels))
        } else {
            None
        }
    }

    pub fn get(self) -> u16 {
        self.0
    }
}

impl fmt::Display for ThumbnailSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

wire_enum! {
    /// What a thumbnail record says (`thumbnails.state`).
    ThumbnailState {
        /// The picture is stored.
        Ready => "ready",
        /// The file's own fault: not tried again until a newer decoder.
        Refused => "refused",
        /// Not the file's fault, or a timeout: tried again after an hour.
        Failed => "failed",
    }
}

wire_enum! {
    /// Why a file has no thumbnail (`thumbnails.reason`), also the `outcome` label of
    /// `rustdrive_thumbnails_made_total` besides `ready`.
    ThumbnailReason {
        /// Not a format the decoder reads, whatever the name or declared type said.
        Unsupported => "unsupported",
        /// A supported format, but damaged or truncated.
        Damaged => "damaged",
        /// Over the size or pixel limit, refused before its pixels were decoded.
        TooLarge => "too_large",
        /// The decode went over the sandbox's memory.
        Memory => "memory",
        /// The decoder trapped, or returned something that is not a valid picture.
        Crashed => "crashed",
        /// The decode went over its time limit.
        Timeout => "timeout",
        /// Not the file's fault: storage, the worker or the database failed.
        Error => "error",
    }
}

impl ThumbnailReason {
    /// The file's own fault: the same decoder would fail again, so the record stays until a
    /// newer one (TH5). A timeout is not: a busy machine may finish it.
    pub fn is_the_files_fault(self) -> bool {
        !matches!(self, Self::Timeout | Self::Error)
    }

    /// The state a record with this reason has.
    pub fn state(self) -> ThumbnailState {
        if self.is_the_files_fault() {
            ThumbnailState::Refused
        } else {
            ThumbnailState::Failed
        }
    }
}

/// What the record says, with what each state carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThumbnailOutcome {
    /// The picture: its own blob (random key, no locator) and its pixels.
    Ready {
        blob: BlobId,
        width: u16,
        height: u16,
    },
    /// The file's own fault ([`ThumbnailReason::is_the_files_fault`]).
    Refused { reason: ThumbnailReason },
    /// Not the file's fault; another attempt from `retry_at`.
    Failed {
        reason: ThumbnailReason,
        retry_at: Timestamp,
    },
}

impl ThumbnailOutcome {
    /// The record of a decode that ended with `reason` at `at`: refused or failed, as the
    /// reason says.
    pub fn without_picture(reason: ThumbnailReason, at: Timestamp) -> Self {
        match reason.state() {
            ThumbnailState::Failed => Self::Failed {
                reason,
                retry_at: at + RETRY_AFTER_FAILURE,
            },
            _ => Self::Refused { reason },
        }
    }

    pub fn state(&self) -> ThumbnailState {
        match self {
            Self::Ready { .. } => ThumbnailState::Ready,
            Self::Refused { .. } => ThumbnailState::Refused,
            Self::Failed { .. } => ThumbnailState::Failed,
        }
    }

    /// Why there is no picture; `None` when there is one.
    pub fn reason(&self) -> Option<ThumbnailReason> {
        match self {
            Self::Ready { .. } => None,
            Self::Refused { reason } | Self::Failed { reason, .. } => Some(*reason),
        }
    }
}

/// What is known about the thumbnail of one content at one size (`thumbnails`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thumbnail {
    pub tenant: TenantId,
    /// The content it shows.
    pub source: BlobId,
    pub size: ThumbnailSize,
    pub outcome: ThumbnailOutcome,
    /// The renderer's version that recorded it.
    pub decoder_version: u32,
    pub created_at: Timestamp,
}

impl Thumbnail {
    /// The picture's blob, when there is one.
    pub fn blob(&self) -> Option<BlobId> {
        match self.outcome {
            ThumbnailOutcome::Ready { blob, .. } => Some(blob),
            _ => None,
        }
    }

    /// Whether a request should queue another attempt with a renderer of `decoder_version` at
    /// `now` (TH5): never for a picture, for a refusal only with a newer decoder, for a failure
    /// once its wait is over (or with a newer decoder).
    pub fn needs_attempt(&self, decoder_version: u32, now: Timestamp) -> bool {
        let newer = decoder_version > self.decoder_version;
        match self.outcome {
            ThumbnailOutcome::Ready { .. } => false,
            ThumbnailOutcome::Refused { .. } => newer,
            ThumbnailOutcome::Failed { retry_at, .. } => newer || now >= retry_at,
        }
    }
}

/// The declared types of the formats release 1 decodes (TH1), lower case, without parameters.
const IMAGE_TYPES: [&str; 6] = [
    "image/jpeg",
    "image/jpg",
    "image/pjpeg",
    "image/png",
    "image/webp",
    "image/gif",
];

/// The extensions of those formats, for files whose declared type says nothing.
const IMAGE_EXTENSIONS: [&str; 7] = ["jpg", "jpeg", "jpe", "jfif", "png", "webp", "gif"];

/// Declared types that say nothing about the content, so the name's extension decides.
const GENERIC_TYPES: [&str; 3] = [
    "application/octet-stream",
    "binary/octet-stream",
    "application/unknown",
];

/// The declared type's essence: lower case, without parameters or spaces.
pub(crate) fn essence(mime_type: &str) -> String {
    let base = mime_type.split(';').next().unwrap_or_default();
    base.trim().to_ascii_lowercase()
}

/// Whether an essence says nothing about the content.
pub(crate) fn is_generic(essence: &str) -> bool {
    essence.is_empty() || GENERIC_TYPES.contains(&essence)
}

/// Whether the name ends in one of `extensions`, in any case.
pub(crate) fn extension_in(name: &str, extensions: &[&str]) -> bool {
    name.rsplit_once('.').is_some_and(|(stem, extension)| {
        !stem.is_empty()
            && extensions
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

/// Whether a file with this declared type, name and size may have a thumbnail: not empty, at
/// most `max_source_bytes`, and an image by its declared type, or by its extension when the
/// type is missing or generic. A specific type that is not one of them (an SVG, a PDF in
/// release 1) decides even if the name says otherwise.
pub fn qualifies(mime_type: Option<&str>, name: &str, size: u64, max_source_bytes: u64) -> bool {
    if size == 0 || size > max_source_bytes {
        return false;
    }
    let declared = mime_type.map(essence).unwrap_or_default();
    if IMAGE_TYPES.contains(&declared.as_str()) {
        return true;
    }
    is_generic(&declared) && extension_in(name, &IMAGE_EXTENSIONS)
}

/// [`qualifies`] for a node: only files, by their current version's type, name and size.
pub fn node_qualifies(node: &Node, max_source_bytes: u64) -> bool {
    node.kind == NodeKind::File
        && node.current_version.is_some()
        && qualifies(
            node.mime_type.as_deref(),
            node.name.as_str(),
            node.size,
            max_source_bytes,
        )
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;
    use uuid::Uuid;

    use super::*;

    const MIB: u64 = 1024 * 1024;
    const LIMIT: u64 = 64 * MIB;
    const AT: Timestamp = datetime!(2026-12-18 12:00 UTC);

    #[test]
    fn which_files_qualify() {
        let cases: [(Option<&str>, &str, u64, bool, &str); 22] = [
            (Some("image/jpeg"), "photo.jpg", MIB, true, "a JPEG"),
            (Some("image/png"), "shot.png", MIB, true, "a PNG"),
            (Some("image/webp"), "a.webp", MIB, true, "a WebP"),
            (Some("image/gif"), "a.gif", MIB, true, "a GIF"),
            (
                Some("IMAGE/JPEG; charset=x"),
                "a",
                MIB,
                true,
                "case and parameters",
            ),
            (
                Some("image/png"),
                "photo.jpg",
                MIB,
                true,
                "the type decides, not the name",
            ),
            (
                Some("image/jpeg"),
                "notes",
                MIB,
                true,
                "no extension needed",
            ),
            (
                Some("application/octet-stream"),
                "a.JPG",
                MIB,
                true,
                "generic type, extension",
            ),
            (
                Some("application/octet-stream"),
                "a.jpeg",
                MIB,
                true,
                "generic, jpeg",
            ),
            (
                Some("binary/octet-stream"),
                "a.webp",
                MIB,
                true,
                "the other generic type",
            ),
            (None, "a.gif", MIB, true, "no type, extension"),
            (Some(""), "a.png", MIB, true, "an empty type is generic"),
            (
                Some("application/octet-stream"),
                "a.bin",
                MIB,
                false,
                "generic, no image",
            ),
            (
                Some("application/octet-stream"),
                ".png",
                MIB,
                false,
                "a dot file",
            ),
            (None, "png", MIB, false, "a name without extension"),
            (
                Some("image/svg+xml"),
                "logo.png",
                MIB,
                false,
                "an SVG named .png",
            ),
            (
                Some("application/pdf"),
                "a.pdf",
                MIB,
                false,
                "PDF waits for release 2",
            ),
            (Some("image/heic"), "a.heic", MIB, false, "HEIC (TH2)"),
            (Some("application/zip"), "a.zip", MIB, false, "an archive"),
            (Some("image/jpeg"), "a.jpg", 0, false, "empty"),
            (
                Some("image/jpeg"),
                "a.jpg",
                LIMIT,
                true,
                "at the size limit",
            ),
            (
                Some("image/jpeg"),
                "a.jpg",
                LIMIT + 1,
                false,
                "over the size limit",
            ),
        ];
        for (mime, name, size, expected, what) in cases {
            assert_eq!(qualifies(mime, name, size, LIMIT), expected, "{what}");
        }
    }

    #[test]
    fn only_files_with_a_version_qualify() {
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let drive = crate::DriveId::from_uuid(Uuid::from_u128(2));
        let new = |kind, name: &str, n: u128| crate::NewNode {
            id: crate::NodeId::from_uuid(Uuid::from_u128(n)),
            kind,
            name: crate::NodeName::parse(name).unwrap(),
            created_by: crate::SubjectId::new("alice"),
            at: AT,
        };
        let root = Node::root(tenant, drive, new(NodeKind::Folder, "root", 10));
        let limit = crate::DepthLimit::DEFAULT;
        let mut file = Node::child_of(&root, new(NodeKind::File, "a.jpg", 11), limit).unwrap();
        file.size = MIB;
        assert!(!node_qualifies(&file, LIMIT), "no version yet");
        file.current_version = Some(crate::VersionId::from_uuid(Uuid::from_u128(3)));
        assert!(node_qualifies(&file, LIMIT));
        file.mime_type = Some("image/svg+xml".into());
        assert!(!node_qualifies(&file, LIMIT), "the declared type decides");
        let mut folder = Node::child_of(&root, new(NodeKind::Folder, "b.jpg", 12), limit).unwrap();
        folder.current_version = file.current_version;
        folder.size = MIB;
        assert!(!node_qualifies(&folder, LIMIT), "a folder");
    }

    #[test]
    fn reasons_say_whose_fault_it_is() {
        let cases = [
            (
                ThumbnailReason::Unsupported,
                "unsupported",
                ThumbnailState::Refused,
            ),
            (ThumbnailReason::Damaged, "damaged", ThumbnailState::Refused),
            (
                ThumbnailReason::TooLarge,
                "too_large",
                ThumbnailState::Refused,
            ),
            (ThumbnailReason::Memory, "memory", ThumbnailState::Refused),
            (ThumbnailReason::Crashed, "crashed", ThumbnailState::Refused),
            (ThumbnailReason::Timeout, "timeout", ThumbnailState::Failed),
            (ThumbnailReason::Error, "error", ThumbnailState::Failed),
        ];
        assert_eq!(cases.len(), ThumbnailReason::ALL.len());
        for (reason, wire, state) in cases {
            assert_eq!(reason.as_str(), wire);
            assert_eq!(ThumbnailReason::parse(wire), Some(reason));
            assert_eq!(reason.state(), state, "{wire}");
            let outcome = ThumbnailOutcome::without_picture(reason, AT);
            assert_eq!(outcome.state(), state, "{wire}");
            assert_eq!(outcome.reason(), Some(reason));
        }
        for (state, wire) in [
            (ThumbnailState::Ready, "ready"),
            (ThumbnailState::Refused, "refused"),
            (ThumbnailState::Failed, "failed"),
        ] {
            assert_eq!(ThumbnailState::parse(wire), Some(state));
        }
        assert_eq!(
            ThumbnailState::parse("pending"),
            None,
            "a job, not a record"
        );
    }

    fn record(outcome: ThumbnailOutcome) -> Thumbnail {
        Thumbnail {
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            source: BlobId::from_uuid(Uuid::from_u128(2)),
            size: ThumbnailSize::DEFAULT,
            outcome,
            decoder_version: 3,
            created_at: AT,
        }
    }

    #[test]
    fn a_record_says_when_to_try_again() {
        let picture = BlobId::from_uuid(Uuid::from_u128(4));
        let ready = record(ThumbnailOutcome::Ready {
            blob: picture,
            width: 512,
            height: 384,
        });
        let refused = record(ThumbnailOutcome::without_picture(
            ThumbnailReason::Damaged,
            AT,
        ));
        let failed = record(ThumbnailOutcome::without_picture(
            ThumbnailReason::Timeout,
            AT,
        ));
        let (hour, later) = (AT + RETRY_AFTER_FAILURE, AT + Duration::from_secs(60));
        let cases = [
            (&ready, 3, hour, false, "a picture, never"),
            (
                &ready,
                4,
                hour,
                false,
                "a picture, not even with a newer decoder",
            ),
            (&refused, 3, hour, false, "a refusal, the same decoder"),
            (&refused, 2, hour, false, "a refusal, an older decoder"),
            (&refused, 4, AT, true, "a refusal, a newer decoder"),
            (&failed, 3, later, false, "a failure, within the hour"),
            (&failed, 3, hour, true, "a failure, after the hour"),
            (&failed, 4, later, true, "a failure, a newer decoder"),
        ];
        for (record, version, now, expected, what) in cases {
            assert_eq!(record.needs_attempt(version, now), expected, "{what}");
        }
        assert_eq!(ready.blob(), Some(picture));
        assert_eq!((refused.blob(), failed.blob()), (None, None));
        assert_eq!(ready.outcome.reason(), None);
    }

    #[test]
    fn sizes_stay_within_bounds() {
        assert_eq!(ThumbnailSize::DEFAULT.get(), 512);
        assert_eq!(ThumbnailSize::new(512), Some(ThumbnailSize::DEFAULT));
        assert_eq!(ThumbnailSize::new(16).map(ThumbnailSize::get), Some(16));
        assert_eq!(ThumbnailSize::new(4096).map(ThumbnailSize::get), Some(4096));
        assert_eq!(ThumbnailSize::new(15), None);
        assert_eq!(ThumbnailSize::new(4097), None);
    }
}
