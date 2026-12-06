//! Upload hooks: components, bindings, runs (phase 5, decisions C15–C19).
//!
//! A component is tenant WebAssembly targeting the `rustdrive:hooks` world
//! (`wit/rustdrive-hooks.wit`); a binding attaches one component version to a trigger with a
//! filter and a priority; a run records one execution. Pure rules only: the sandbox lives in
//! the `hooks` role (`rustdrive-hooks-wasmtime`).

use crate::Timestamp;
use crate::error::DomainError;
use crate::ids::{
    HookBindingId, HookComponentId, HookRunId, NodeId, SubjectId, TenantId, VersionId,
};
use crate::metadata::HookName;
use crate::webhook::mime_matches;

/// The WIT package components must target.
pub const WIT_PACKAGE: &str = "rustdrive:hooks";
/// The WIT package version this build supports.
pub const WIT_VERSION: &str = "0.1.0";
/// The world a component must implement.
pub const WIT_WORLD: &str = "upload-hook";

/// Longest rejection reason passed to the uploader, in bytes (C13).
pub const MAX_REASON_BYTES: usize = 1024;

/// Most MIME types in a binding filter.
pub const MAX_BINDING_MIME_TYPES: usize = 50;

/// The reason an uploader sees when a fail-closed hook errs rather than rejects (C13).
pub const GENERIC_REJECTION: &str = "the upload was rejected by an upload hook";

/// When a hook runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HookTrigger {
    /// After the upload is staged and before the commit transaction; may reject.
    PreCommit,
    /// As the `hook.post_commit` job after the commit; writes metadata, labels, annotations.
    PostCommit,
    /// A dry run through `POST /v1/hooks/{id}/test` (runs only, never bound).
    Test,
}

impl HookTrigger {
    pub const ALL: [HookTrigger; 3] = [
        HookTrigger::PreCommit,
        HookTrigger::PostCommit,
        HookTrigger::Test,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            HookTrigger::PreCommit => "pre_commit",
            HookTrigger::PostCommit => "post_commit",
            HookTrigger::Test => "test",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == value)
    }

    /// Whether a binding may name this trigger (`test` is for dry runs only).
    pub fn is_bindable(self) -> bool {
        self != HookTrigger::Test
    }
}

/// Which uploads a binding's hook runs for. Empty or absent parts match everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookFilter {
    /// Only uploads into this folder's subtree.
    pub folder: Option<NodeId>,
    /// MIME types, exact or `type/*`.
    pub mime_types: Vec<String>,
    /// Inclusive bounds on the upload's size in bytes.
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
}

/// What a filter is matched against: the upload's target folder followed by its ancestors, its
/// MIME type and its size.
#[derive(Debug, Clone, Copy)]
pub struct UploadFacts<'a> {
    pub folder_lineage: &'a [NodeId],
    pub mime_type: &'a str,
    pub size: u64,
}

impl HookFilter {
    pub fn validate(&self) -> Result<(), DomainError> {
        if self.mime_types.len() > MAX_BINDING_MIME_TYPES {
            return Err(DomainError::InvalidHookBinding(
                "a filter holds at most 50 MIME types",
            ));
        }
        if let (Some(min), Some(max)) = (self.min_size, self.max_size)
            && min > max
        {
            return Err(DomainError::InvalidHookBinding(
                "minSize may not exceed maxSize",
            ));
        }
        Ok(())
    }

    pub fn matches(&self, upload: &UploadFacts<'_>) -> bool {
        let folder = self
            .folder
            .is_none_or(|f| upload.folder_lineage.contains(&f));
        let mime = self.mime_types.is_empty()
            || self
                .mime_types
                .iter()
                .any(|p| mime_matches(p, upload.mime_type));
        let size = self.min_size.is_none_or(|min| upload.size >= min)
            && self.max_size.is_none_or(|max| upload.size <= max);
        folder && mime && size
    }
}

/// How a run ended (C15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunOutcome {
    /// Pre-commit: the hook accepted the upload.
    Accepted,
    /// Pre-commit: the hook rejected the upload with a reason.
    Rejected,
    /// Post-commit: the hook finished.
    Completed,
    /// The component returned an error.
    Failed,
    /// The component trapped.
    Trapped,
    /// The epoch deadline passed.
    Timeout,
    /// Fuel or memory ran out.
    LimitExceeded,
    /// The hooks role's connection dropped before the run finished.
    Crashed,
}

impl RunOutcome {
    pub const ALL: [RunOutcome; 8] = [
        RunOutcome::Accepted,
        RunOutcome::Rejected,
        RunOutcome::Completed,
        RunOutcome::Failed,
        RunOutcome::Trapped,
        RunOutcome::Timeout,
        RunOutcome::LimitExceeded,
        RunOutcome::Crashed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            RunOutcome::Accepted => "accepted",
            RunOutcome::Rejected => "rejected",
            RunOutcome::Completed => "completed",
            RunOutcome::Failed => "failed",
            RunOutcome::Trapped => "trapped",
            RunOutcome::Timeout => "timeout",
            RunOutcome::LimitExceeded => "limit_exceeded",
            RunOutcome::Crashed => "crashed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|o| o.as_str() == value)
    }

    /// Whether the run went wrong rather than deciding: a fail-open binding accepts the
    /// upload then, a fail-closed one rejects it with [`GENERIC_REJECTION`].
    pub fn is_error(self) -> bool {
        !matches!(
            self,
            RunOutcome::Accepted | RunOutcome::Rejected | RunOutcome::Completed
        )
    }
}

/// One stored version of a component. Its bytes live beside it in `hook_components.wasm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookComponent {
    pub id: HookComponentId,
    pub tenant: TenantId,
    pub name: HookName,
    /// 1 for the first upload of a name, then n + 1.
    pub version: u32,
    /// Lower-case hex SHA-256 of the bytes.
    pub sha256: String,
    /// The `rustdrive:hooks` version the component targets.
    pub wit_version: String,
    pub size: u64,
    pub created_by: SubjectId,
    pub created_at: Timestamp,
}

/// A component version bound to a trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookBinding {
    pub id: HookBindingId,
    pub tenant: TenantId,
    pub component: HookComponentId,
    pub trigger: HookTrigger,
    pub filter: HookFilter,
    /// Lower runs first; ties by binding ID.
    pub priority: i32,
    pub enabled: bool,
    /// An erring run accepts the upload instead of rejecting it.
    pub fail_open: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// One recorded run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRunRecord {
    pub id: HookRunId,
    pub tenant: TenantId,
    /// `None` for a test run.
    pub binding: Option<HookBindingId>,
    pub component: HookComponentId,
    pub trigger: HookTrigger,
    /// The file, or for a rejected new file nothing (it never existed).
    pub node: Option<NodeId>,
    pub version: Option<VersionId>,
    pub outcome: RunOutcome,
    /// A rejection's reason, sanitized.
    pub reason: Option<String>,
    pub fuel: u64,
    pub duration_ms: u64,
    /// What went wrong, for admins; never shown to uploaders.
    pub error: Option<String>,
    pub at: Timestamp,
}

/// A rejection reason as the uploader sees it: control characters removed, at most
/// [`MAX_REASON_BYTES`] bytes (cut on a character boundary), and the generic reason when
/// nothing is left.
pub fn sanitize_reason(reason: &str) -> String {
    let mut out = String::new();
    for c in reason.chars().filter(|c| !c.is_control()) {
        if out.len() + c.len_utf8() > MAX_REASON_BYTES {
            break;
        }
        out.push(c);
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        GENERIC_REJECTION.to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn id(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    #[test]
    fn filters_match_subtree_mime_and_size() {
        let lineage = [id(3), id(2), id(1)];
        let upload = UploadFacts {
            folder_lineage: &lineage,
            mime_type: "application/pdf",
            size: 10,
        };
        assert!(HookFilter::default().matches(&upload));
        let filter = HookFilter {
            folder: Some(id(2)),
            mime_types: vec!["application/pdf".into()],
            min_size: Some(10),
            max_size: Some(10),
        };
        assert!(filter.matches(&upload));
        let png = UploadFacts {
            mime_type: "image/png",
            ..upload
        };
        assert!(
            !filter.matches(&png),
            "the spec's PNG excluded by a PDF filter"
        );
        let elsewhere = HookFilter {
            folder: Some(id(9)),
            ..filter.clone()
        };
        assert!(!elsewhere.matches(&upload));
        let small = HookFilter {
            max_size: Some(9),
            ..filter.clone()
        };
        assert!(!small.matches(&upload));
        let large = HookFilter {
            min_size: Some(11),
            ..filter
        };
        assert!(!large.matches(&upload));
        let images = HookFilter {
            mime_types: vec!["image/*".into()],
            ..HookFilter::default()
        };
        assert!(images.matches(&png) && !images.matches(&upload));
    }

    #[test]
    fn filters_refuse_reversed_bounds_and_long_lists() {
        let reversed = HookFilter {
            min_size: Some(2),
            max_size: Some(1),
            ..HookFilter::default()
        };
        assert!(reversed.validate().is_err());
        let long = HookFilter {
            mime_types: vec!["a/b".into(); MAX_BINDING_MIME_TYPES + 1],
            ..HookFilter::default()
        };
        assert!(long.validate().is_err());
        assert!(HookFilter::default().validate().is_ok());
    }

    #[test]
    fn outcomes_round_trip_and_errors_are_the_undecided_ones() {
        for outcome in RunOutcome::ALL {
            assert_eq!(RunOutcome::parse(outcome.as_str()), Some(outcome));
        }
        let errors: Vec<_> = RunOutcome::ALL
            .into_iter()
            .filter(|o| o.is_error())
            .map(RunOutcome::as_str)
            .collect();
        assert_eq!(
            errors,
            ["failed", "trapped", "timeout", "limit_exceeded", "crashed"]
        );
    }

    #[test]
    fn triggers_round_trip_and_tests_are_never_bound() {
        for trigger in HookTrigger::ALL {
            assert_eq!(HookTrigger::parse(trigger.as_str()), Some(trigger));
        }
        assert!(HookTrigger::PreCommit.is_bindable());
        assert!(!HookTrigger::Test.is_bindable());
    }

    #[test]
    fn reasons_lose_control_characters_and_are_capped() {
        assert_eq!(sanitize_reason("no\u{7}\nexe"), "noexe");
        assert_eq!(sanitize_reason(" \u{0} "), GENERIC_REJECTION);
        let long = "é".repeat(MAX_REASON_BYTES);
        let cut = sanitize_reason(&long);
        assert!(cut.len() <= MAX_REASON_BYTES && cut.chars().all(|c| c == 'é'));
    }
}
