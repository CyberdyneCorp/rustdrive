//! `rustdrive admin shard list|add|set|drain` (phase 8, decision T20): the shard registry in the
//! catalog. Stub: the command line is the contract; W2-OPS fills the bodies.

use std::path::PathBuf;

use clap::Subcommand;

use crate::config::Config;

#[derive(Debug, Subcommand)]
pub enum ShardCommand {
    /// Every registered shard: state, whether it accepts tenants, weight and tenant count.
    List,
    /// Register a shard: migrate its empty database and write its identity.
    Add {
        /// The shard's ID (`^[a-z][a-z0-9]{0,15}$`).
        id: String,
        /// File holding the shard's connection string.
        #[arg(long)]
        url_file: PathBuf,
    },
    /// Change whether a shard accepts new tenants, or its placement weight.
    Set {
        id: String,
        #[arg(long)]
        accepts_tenants: Option<bool>,
        #[arg(long)]
        weight: Option<u32>,
    },
    /// Stop placing tenants on a shard (its tenants stay until moved).
    Drain { id: String },
}

pub async fn run(_config: &Config, _command: ShardCommand) -> anyhow::Result<()> {
    super::arrives_with("admin shard", "W2-OPS").await
}
