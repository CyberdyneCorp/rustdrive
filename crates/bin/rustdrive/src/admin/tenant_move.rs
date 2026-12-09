//! `rustdrive admin tenant move|move-status|move-abort` (phase 8, decision T16). Stub: the
//! command line is the contract; W2-MOVE-CORE fills the bodies.

use clap::Subcommand;

use crate::config::Config;

#[derive(Debug, Subcommand)]
pub enum MoveCommand {
    /// Move an organization's tenant to another shard (fenced: its writes pause).
    Move {
        #[arg(long)]
        org: String,
        /// The destination shard.
        #[arg(long)]
        to: String,
        /// Move even when the estimate exceeds `move.max_fenced_seconds`.
        #[arg(long)]
        force: bool,
    },
    /// The organization's current or last move: step, timings and verification.
    MoveStatus {
        #[arg(long)]
        org: String,
    },
    /// Abort the organization's move; accepted until it is cutting over.
    MoveAbort {
        #[arg(long)]
        org: String,
    },
}

pub async fn run(_config: &Config, _command: MoveCommand) -> anyhow::Result<()> {
    super::arrives_with("admin tenant move", "W2-MOVE-CORE").await
}
