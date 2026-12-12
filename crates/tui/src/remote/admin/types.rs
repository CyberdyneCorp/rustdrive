//! View models of the tenant-admin area: what the Admin screens show, mapped from the API's
//! types in `http.rs`, so an API change stays there. Admin data lives only in memory (K9).

use std::time::Duration;

/// Home's Jobs tile (K5): dead jobs (`GET /v1/admin/jobs?state=dead`) and the queued backlog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobsHealth {
    /// Dead jobs on the first page.
    pub dead: u64,
    /// More dead jobs exist than one page holds ("100+").
    pub dead_more: bool,
    /// Queued jobs on the first page.
    pub queued: u64,
    /// More queued jobs exist than one page holds ("100+").
    pub queued_more: bool,
    /// How long the oldest queued job of the first page has been due. The server lists jobs by
    /// ID, so past one page this is a lower bound.
    pub oldest_queued: Option<Duration>,
}

/// Home's Keys tile and the Keys screen: `GET /v1/admin/keys`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeysHealth {
    pub active_version: u32,
    pub cipher: String,
    /// The running or most recent rotation.
    pub rotation: Option<Rotation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rotation {
    pub from_version: u32,
    pub to_version: u32,
    pub state: RotationState,
    /// DEKs re-wrapped so far (the API reports no total).
    pub rewrapped: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotationState {
    Running,
    Completed,
    Failed,
}
