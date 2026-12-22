//! AI insights (change `ai-metadata-pipeline`, decisions AI1, AI3, AI8 and AI15): the summary,
//! text and label suggestions a model made from a file.
//!
//! Insights belong to a content (a blob), not to a file: copies, restored versions and
//! identical uploads share them. What is known about them is an [`Insight`] record: the
//! document ([`InsightState::Ready`]), a refusal that is the file's own fault
//! ([`InsightState::Refused`], kept until a newer pipeline), a failure that is not
//! ([`InsightState::Failed`]), or a gateway that could not answer ([`InsightState::Waiting`],
//! asked again without anybody acting). Insights being made are a job, not a record.
//!
//! [`readable_as`] says whether a file's insights can be asked for (`canDescribe`), by its
//! declared type, name and size. It promises an attempt: the content decides.

use std::time::Duration;

use crate::Timestamp;
use crate::ai_consent::AiProviderId;
use crate::ids::{BlobId, NodeId, SubjectId, TenantId, VersionId};
use crate::ipfs::wire_enum;
use crate::node::{Node, NodeKind};
use crate::thumbnail::{essence, extension_in, is_generic, qualifies};

/// How long a failure waits before the insights may be asked for again (AI15).
pub const RETRY_INSIGHTS_AFTER: Duration = Duration::from_hours(1);

wire_enum! {
    /// What an insight record says (`ai_insights.state`).
    InsightState {
        /// The document is stored.
        Ready => "ready",
        /// The file's own fault: not tried again until a newer pipeline.
        Refused => "refused",
        /// Not the file's fault, or an unusable answer: may be asked for again after an hour.
        Failed => "failed",
        /// The gateway could not answer: `ai.sweep` tries again by itself.
        Waiting => "waiting",
    }
}

wire_enum! {
    /// Why a file has no insights (`ai_insights.reason`).
    InsightReason {
        /// Neither text nor a picture the decoder reads, whatever its name or type said.
        Unsupported => "unsupported",
        /// A supported format, but damaged or truncated.
        Damaged => "damaged",
        /// Over a size or pixel limit.
        TooLarge => "too_large",
        /// Nothing in it to describe.
        NoText => "no_text",
        /// Reading it went over the sandbox's memory.
        Memory => "memory",
        /// The sandboxed reader trapped, or returned something invalid.
        Crashed => "crashed",
        /// Reading it went over its time limit: a busy machine may finish it.
        Timeout => "timeout",
        /// The model answered twice with nothing, a cut-off text or the wrong structure.
        BadAnswer => "bad_answer",
        /// Storage, the worker or the database failed.
        Error => "error",
        /// The gateway was unreachable, too slow or answered with a server error.
        GatewayDown => "gateway_down",
        /// The gateway refused for load (429).
        GatewayBusy => "gateway_busy",
        /// The gateway refused the operator's key (401 or 403).
        GatewayRefused => "gateway_refused",
    }
}

impl InsightReason {
    /// The state a record with this reason has.
    pub fn state(self) -> InsightState {
        match self {
            Self::Unsupported
            | Self::Damaged
            | Self::TooLarge
            | Self::NoText
            | Self::Memory
            | Self::Crashed => InsightState::Refused,
            Self::Timeout | Self::BadAnswer | Self::Error => InsightState::Failed,
            Self::GatewayDown | Self::GatewayBusy | Self::GatewayRefused => InsightState::Waiting,
        }
    }
}

/// The file insights were asked for through, and by whom. A waiting record keeps it: the next
/// attempt checks the file again and names both in the audit log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsightRequest {
    pub node: NodeId,
    pub version: VersionId,
    pub by: SubjectId,
}

/// What the record says, with what each state carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsightOutcome {
    Ready {
        /// The document's own blob (random key, no locator).
        document: BlobId,
        /// Made from the beginning of the file only.
        truncated: bool,
    },
    Refused {
        reason: InsightReason,
    },
    Failed {
        reason: InsightReason,
        retry_at: Timestamp,
    },
    Waiting {
        reason: InsightReason,
        retry_at: Timestamp,
        request: InsightRequest,
    },
}

impl InsightOutcome {
    /// The record of an attempt for `request` that ended with `reason` at `at`: refused, failed
    /// or waiting, as the reason says. `wait` is how long a waiting one waits.
    pub fn without_document(
        reason: InsightReason,
        at: Timestamp,
        wait: Duration,
        request: InsightRequest,
    ) -> Self {
        match reason.state() {
            InsightState::Waiting => Self::Waiting {
                reason,
                retry_at: at + wait,
                request,
            },
            InsightState::Failed => Self::Failed {
                reason,
                retry_at: at + RETRY_INSIGHTS_AFTER,
            },
            _ => Self::Refused { reason },
        }
    }

    pub fn state(&self) -> InsightState {
        match self {
            Self::Ready { .. } => InsightState::Ready,
            Self::Refused { .. } => InsightState::Refused,
            Self::Failed { .. } => InsightState::Failed,
            Self::Waiting { .. } => InsightState::Waiting,
        }
    }

    /// Why there is no document; `None` when there is one.
    pub fn reason(&self) -> Option<InsightReason> {
        match self {
            Self::Ready { .. } => None,
            Self::Refused { reason }
            | Self::Failed { reason, .. }
            | Self::Waiting { reason, .. } => Some(*reason),
        }
    }
}

/// Tokens a model read and wrote, as the gateway counts them; zero when it does not say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
}

/// What is known about the insights of one content (`ai_insights`). It holds nothing of the
/// content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Insight {
    pub tenant: TenantId,
    /// The content they are about.
    pub source: BlobId,
    pub outcome: InsightOutcome,
    /// The version of the prompts, readers and limits that recorded it.
    pub pipeline_version: u32,
    pub provider: AiProviderId,
    /// The models that answered; none when nothing was sent. Never empty when ready.
    pub models: Vec<String>,
    pub tokens: TokenUsage,
    pub created_at: Timestamp,
}

impl Insight {
    /// The document's blob, when there is one.
    pub fn document(&self) -> Option<BlobId> {
        match self.outcome {
            InsightOutcome::Ready { document, .. } => Some(document),
            _ => None,
        }
    }

    /// Whether a request should queue another attempt with a pipeline of `pipeline_version` at
    /// `now` (AI15): never for a document (deleting it comes first), for a refusal only with a
    /// newer pipeline, for a failure once its wait is over or with a newer pipeline, for a
    /// waiting one once its wait is over.
    pub fn needs_attempt(&self, pipeline_version: u32, now: Timestamp) -> bool {
        let newer = pipeline_version > self.pipeline_version;
        match self.outcome {
            InsightOutcome::Ready { .. } => false,
            InsightOutcome::Refused { .. } => newer,
            InsightOutcome::Failed { retry_at, .. } => newer || now >= retry_at,
            InsightOutcome::Waiting { retry_at, .. } => now >= retry_at,
        }
    }
}

/// How the content of a file is read for the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsightSource {
    /// UTF-8 text, cut at the limit.
    Text,
    /// A picture, decoded and encoded again in the sandbox.
    Picture,
}

/// The declared types read as text in release 1, lower case, without parameters. HTML, SVG and
/// source code are not among them.
const TEXT_TYPES: [&str; 17] = [
    "text/plain",
    "text/markdown",
    "text/x-markdown",
    "text/csv",
    "text/tab-separated-values",
    "text/xml",
    "text/yaml",
    "text/x-yaml",
    "text/x-log",
    "application/json",
    "application/ld+json",
    "application/x-ndjson",
    "application/xml",
    "application/yaml",
    "application/x-yaml",
    "application/toml",
    "application/csv",
];

/// The extensions of those formats, for files whose declared type says nothing.
const TEXT_EXTENSIONS: [&str; 14] = [
    "txt", "text", "md", "markdown", "csv", "tsv", "json", "jsonl", "ndjson", "xml", "yaml", "yml",
    "toml", "log",
];

/// How a file with this declared type, name and size is read, `None` when release 1 does not
/// support it: by its declared type, or by its extension when the type is missing or generic. A
/// picture must be one a thumbnail could be made of, within `max_picture_bytes`; a text may have
/// any size, since only its beginning is read.
pub fn readable_as(
    mime_type: Option<&str>,
    name: &str,
    size: u64,
    max_picture_bytes: u64,
) -> Option<InsightSource> {
    if size == 0 {
        return None;
    }
    if qualifies(mime_type, name, size, max_picture_bytes) {
        return Some(InsightSource::Picture);
    }
    let declared = mime_type.map(essence).unwrap_or_default();
    let text = TEXT_TYPES.contains(&declared.as_str())
        || (is_generic(&declared) && extension_in(name, &TEXT_EXTENSIONS));
    text.then_some(InsightSource::Text)
}

/// [`readable_as`] for a node: only files, by their current version's type, name and size.
pub fn node_readable_as(node: &Node, max_picture_bytes: u64) -> Option<InsightSource> {
    if node.kind != NodeKind::File || node.current_version.is_none() {
        return None;
    }
    readable_as(
        node.mime_type.as_deref(),
        node.name.as_str(),
        node.size,
        max_picture_bytes,
    )
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;
    use uuid::Uuid;

    use super::*;

    const MIB: u64 = 1024 * 1024;
    const LIMIT: u64 = 64 * MIB;
    const AT: Timestamp = datetime!(2026-12-22 12:00 UTC);
    const WAIT: Duration = Duration::from_mins(5);

    fn request() -> InsightRequest {
        InsightRequest {
            node: NodeId::from_uuid(Uuid::from_u128(10)),
            version: VersionId::from_uuid(Uuid::from_u128(11)),
            by: SubjectId::new("alice"),
        }
    }

    #[test]
    fn which_files_can_be_described() {
        use InsightSource::{Picture, Text};
        let generic = Some("application/octet-stream");
        let cases = [
            (Some("text/plain"), "a", MIB, Some(Text), "plain text"),
            (
                Some("Text/Plain; charset=utf-8"),
                "a",
                1,
                Some(Text),
                "case and parameters",
            ),
            (Some("text/markdown"), "a.md", 1, Some(Text), "Markdown"),
            (Some("text/csv"), "a.csv", 1, Some(Text), "CSV"),
            (Some("application/json"), "a.json", 1, Some(Text), "JSON"),
            (
                Some("text/plain"),
                "a.txt",
                LIMIT * 1000,
                Some(Text),
                "a text of any size",
            ),
            (
                Some("text/plain"),
                "a.zip",
                1,
                Some(Text),
                "the type decides",
            ),
            (generic, "NOTES.TXT", 1, Some(Text), "generic, extension"),
            (None, "a.yml", 1, Some(Text), "no type, extension"),
            (Some("image/png"), "a.png", MIB, Some(Picture), "a PNG"),
            (generic, "a.webp", MIB, Some(Picture), "generic, picture"),
            (
                Some("image/jpeg"),
                "a.txt",
                LIMIT,
                Some(Picture),
                "a picture at the limit",
            ),
            (
                Some("image/jpeg"),
                "a.jpg",
                LIMIT + 1,
                None,
                "a picture over the limit",
            ),
            (
                Some("image/jpeg"),
                "a.txt",
                LIMIT + 1,
                None,
                "nor by its name",
            ),
            (Some("text/plain"), "a.txt", 0, None, "empty"),
            (Some("text/html"), "a.html", 1, None, "HTML"),
            (Some("image/svg+xml"), "a.svg", 1, None, "SVG"),
            (Some("image/heic"), "a.heic", 1, None, "HEIC"),
            (Some("text/x-rust"), "a.rs", 1, None, "source code"),
            (Some("application/zip"), "a.zip", 1, None, "an archive"),
            (Some("application/zip"), "a.txt", 1, None, "named as text"),
            (
                Some("application/pdf"),
                "a.pdf",
                1,
                None,
                "PDF waits for release 2",
            ),
            (generic, "a.bin", 1, None, "generic, unknown"),
            (generic, ".txt", 1, None, "a dot file"),
            (None, "txt", 1, None, "a name without extension"),
        ];
        for (mime, name, size, expected, what) in cases {
            assert_eq!(readable_as(mime, name, size, LIMIT), expected, "{what}");
        }
    }

    #[test]
    fn only_files_with_a_version_can_be_described() {
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let drive = crate::DriveId::from_uuid(Uuid::from_u128(2));
        let new = |kind, name: &str, n: u128| crate::NewNode {
            id: NodeId::from_uuid(Uuid::from_u128(n)),
            kind,
            name: crate::NodeName::parse(name).unwrap(),
            created_by: SubjectId::new("alice"),
            at: AT,
        };
        let root = Node::root(tenant, drive, new(NodeKind::Folder, "root", 10));
        let limit = crate::DepthLimit::DEFAULT;
        let mut file = Node::child_of(&root, new(NodeKind::File, "a.txt", 11), limit).unwrap();
        file.size = 3;
        assert_eq!(node_readable_as(&file, LIMIT), None, "no version yet");
        file.current_version = Some(VersionId::from_uuid(Uuid::from_u128(3)));
        assert_eq!(node_readable_as(&file, LIMIT), Some(InsightSource::Text));
        file.mime_type = Some("image/png".into());
        assert_eq!(node_readable_as(&file, LIMIT), Some(InsightSource::Picture));
        let mut folder = Node::child_of(&root, new(NodeKind::Folder, "b.txt", 12), limit).unwrap();
        folder.current_version = file.current_version;
        folder.size = 3;
        assert_eq!(node_readable_as(&folder, LIMIT), None, "a folder");
    }

    #[test]
    fn reasons_say_what_happens_next() {
        use InsightState::{Failed, Refused, Waiting};
        let cases = [
            (InsightReason::Unsupported, "unsupported", Refused),
            (InsightReason::Damaged, "damaged", Refused),
            (InsightReason::TooLarge, "too_large", Refused),
            (InsightReason::NoText, "no_text", Refused),
            (InsightReason::Memory, "memory", Refused),
            (InsightReason::Crashed, "crashed", Refused),
            (InsightReason::Timeout, "timeout", Failed),
            (InsightReason::BadAnswer, "bad_answer", Failed),
            (InsightReason::Error, "error", Failed),
            (InsightReason::GatewayDown, "gateway_down", Waiting),
            (InsightReason::GatewayBusy, "gateway_busy", Waiting),
            (InsightReason::GatewayRefused, "gateway_refused", Waiting),
        ];
        assert_eq!(cases.len(), InsightReason::ALL.len());
        for (reason, wire, state) in cases {
            assert_eq!(reason.as_str(), wire);
            assert_eq!(InsightReason::parse(wire), Some(reason));
            assert_eq!(reason.state(), state, "{wire}");
            let outcome = InsightOutcome::without_document(reason, AT, WAIT, request());
            assert_eq!(outcome.state(), state, "{wire}");
            assert_eq!(outcome.reason(), Some(reason));
        }
    }

    #[test]
    fn states_have_stable_names() {
        let cases = [
            (InsightState::Ready, "ready"),
            (InsightState::Refused, "refused"),
            (InsightState::Failed, "failed"),
            (InsightState::Waiting, "waiting"),
        ];
        assert_eq!(cases.len(), InsightState::ALL.len());
        for (state, wire) in cases {
            assert_eq!(state.as_str(), wire);
            assert_eq!(InsightState::parse(wire), Some(state));
        }
        assert_eq!(InsightState::parse("pending"), None, "a job, not a record");
    }

    fn record(outcome: InsightOutcome) -> Insight {
        Insight {
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            source: BlobId::from_uuid(Uuid::from_u128(2)),
            outcome,
            pipeline_version: 3,
            provider: AiProviderId::parse("gateway").unwrap(),
            models: vec!["chat".into()],
            tokens: TokenUsage::default(),
            created_at: AT,
        }
    }

    #[test]
    fn a_record_says_when_to_try_again() {
        let document = BlobId::from_uuid(Uuid::from_u128(4));
        let ended = |reason| {
            record(InsightOutcome::without_document(
                reason,
                AT,
                WAIT,
                request(),
            ))
        };
        let ready = record(InsightOutcome::Ready {
            document,
            truncated: false,
        });
        let refused = ended(InsightReason::Damaged);
        let failed = ended(InsightReason::BadAnswer);
        let waiting = ended(InsightReason::GatewayDown);
        let (soon, later) = (AT + WAIT, AT + RETRY_INSIGHTS_AFTER);
        let cases = [
            (&ready, 4, later, false, "a document, never"),
            (&refused, 3, later, false, "a refusal, the same pipeline"),
            (&refused, 2, later, false, "a refusal, an older pipeline"),
            (&refused, 4, AT, true, "a refusal, a newer pipeline"),
            (&failed, 3, soon, false, "a failure, within the hour"),
            (&failed, 3, later, true, "a failure, after the hour"),
            (&failed, 4, soon, true, "a failure, a newer pipeline"),
            (&waiting, 3, AT, false, "waiting, before its time"),
            (&waiting, 4, AT, false, "waiting, even with a newer one"),
            (&waiting, 3, soon, true, "waiting, at its time"),
        ];
        for (record, version, now, expected, what) in cases {
            assert_eq!(record.needs_attempt(version, now), expected, "{what}");
        }
        assert_eq!(ready.document(), Some(document));
        assert_eq!(ready.outcome.reason(), None);
        assert_eq!(ready.outcome.state(), InsightState::Ready);
        assert_eq!((refused.document(), waiting.document()), (None, None));
    }
}
