//! `rustdrive admin tenant list|show|place` (phase 8, decision T20), and the move commands of
//! [`super::tenant_move`]. Stub: the command line is the contract; W2-OPS fills the bodies.

use clap::Subcommand;

use super::tenant_move::MoveCommand;
use crate::config::Config;

#[derive(Debug, Subcommand)]
pub enum TenantCommand {
    /// Every tenant with its shard, epoch and placement state, from the catalog.
    List,
    /// One organization's placement.
    Show {
        #[arg(long)]
        org: String,
    },
    /// Pre-place an organization on a shard before its first request.
    Place {
        #[arg(long)]
        org: String,
        #[arg(long)]
        shard: String,
    },
    #[command(flatten)]
    Move(MoveCommand),
}

pub async fn run(config: &Config, command: TenantCommand) -> anyhow::Result<()> {
    match command {
        TenantCommand::Move(command) => super::tenant_move::run(config, command).await,
        TenantCommand::List | TenantCommand::Show { .. } | TenantCommand::Place { .. } => {
            super::arrives_with("admin tenant", "W2-OPS").await
        }
    }
}
