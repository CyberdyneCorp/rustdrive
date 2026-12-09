//! `rustdrive admin report usage|jobs|audit` (phase 8, decision T20): reports across shards
//! with a per-shard timeout and partial results. Stub: the command line is the contract; W2-OPS
//! fills the bodies.

use clap::Subcommand;

use crate::config::Config;

#[derive(Debug, Subcommand)]
pub enum ReportCommand {
    /// Storage use per tenant.
    Usage,
    /// Job backlog per shard and kind.
    Jobs,
    /// Audit verification state per tenant.
    Audit,
}

pub async fn run(_config: &Config, _command: ReportCommand) -> anyhow::Result<()> {
    super::arrives_with("admin report", "W2-OPS").await
}
