//! The view models of Admin → Retention: retention policies (`drive.admin.retention`) and legal
//! holds (`drive.admin.legal_hold`). The server names folders, files and users by ID only.

use std::fmt;

use time::OffsetDateTime;
use uuid::Uuid;

use crate::remote::Secret;

/// What a policy is on. A drive's policy is the one on its root folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PolicyScope {
    Organization,
    Folder(Uuid),
}

impl fmt::Display for PolicyScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Organization => f.write_str("the whole organization"),
            Self::Folder(id) => write!(f, "folder {id}"),
        }
    }
}

/// How long an item stays in the trash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrashPeriod {
    Days(u32),
    Forever,
}

/// A policy's rules. `None` is not set: the next policy above applies. A change sends all
/// three, since the server replaces them together.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Rules {
    pub trash: Option<TrashPeriod>,
    /// The newest versions kept, the current one included.
    pub keep_last: Option<u32>,
    /// Days a version is kept after it stopped being current.
    pub keep_days: Option<u32>,
}

/// Where a value that applies comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The server's setting (`drive.trash_retention_days`).
    Installation,
    Policy(PolicyScope),
}

/// A value that applies and its source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Applied<T> {
    pub value: T,
    pub source: Source,
}

/// What applies in a scope now, rule by rule. A version rule that is `None` limits nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Effective {
    pub trash: Applied<TrashPeriod>,
    pub keep_last: Option<Applied<u32>>,
    pub keep_days: Option<Applied<u32>>,
}

/// A confirmed change that waits for its time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub rules: Rules,
    pub effective_at: OffsetDateTime,
    pub by: String,
}

/// One scope's policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub scope: PolicyScope,
    /// The rules set here and in force.
    pub rules: Rules,
    pub waiting: Option<Waiting>,
    pub effective: Effective,
}

/// What would be due for deletion by new rules, kept content included.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Due {
    pub trashed_items: u64,
    pub trashed_bytes: u64,
    pub versions: u64,
    pub version_bytes: u64,
}

/// What a change would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyPreview {
    pub current: Policy,
    /// Something could be deleted sooner: the change needs `token` and waits until
    /// `effective_at`.
    pub shortens: bool,
    pub effective_at: OffsetDateTime,
    pub due: Due,
    pub token: Option<Secret>,
    pub expires_at: Option<OffsetDateTime>,
}

/// A change to send: all the scope's rules and, for a shortening, its preview's token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyChange {
    pub scope: PolicyScope,
    pub rules: Rules,
    pub token: Option<Secret>,
}

/// The answer to a [`PolicyChange`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyOutcome {
    Stored(Box<Policy>),
    /// 409 `confirmation_invalid`: the preview no longer applies, and nothing changed.
    PreviewAgain,
}

/// What a person puts a hold on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HoldOn {
    /// A file or a folder.
    Node(Uuid),
    Drive(Uuid),
    /// A user's subject.
    User(String),
}

/// What a hold is on: `file`, `folder`, `drive` or `user`, and its ID. A drive's is its root
/// folder's.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HoldTarget {
    pub kind: &'static str,
    pub id: String,
}

/// A target as the hold has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldTarget {
    pub target: HoldTarget,
    /// Added because it was moved out of a held folder, not by a person.
    pub moved: bool,
    /// `None`: the system.
    pub added_by: Option<String>,
    pub added_at: OffsetDateTime,
}

/// Who lifted a hold, when and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lifted {
    pub by: String,
    pub at: OffsetDateTime,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hold {
    pub id: Uuid,
    pub name: String,
    pub reason: String,
    pub placed_by: String,
    pub placed_at: OffsetDateTime,
    /// `None` while the hold is active.
    pub lifted: Option<Lifted>,
    /// Targets a person added.
    pub targets: u64,
    /// Targets added by moves.
    pub moved: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NewHold {
    pub name: String,
    pub reason: String,
    pub targets: Vec<HoldOn>,
}

/// A hold after it was placed or given more targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldChange {
    pub hold: Hold,
    /// Targets the hold was not on before.
    pub added: usize,
    /// Those whose deletion for good had already started: part of their content is gone.
    pub partly_deleted: Vec<HoldTarget>,
}
