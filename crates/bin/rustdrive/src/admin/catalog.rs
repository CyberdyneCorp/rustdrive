//! `rustdrive admin catalog init|rebuild|reconcile` (phase 8, decisions T20 and T21). Stub: the
//! command line is the contract; W2-OPS fills the bodies.

use clap::Subcommand;

use crate::config::Config;

#[derive(Debug, Subcommand)]
pub enum CatalogCommand {
    /// Create the catalog, register the shard, write its identity and back-fill placements,
    /// residency and routing keys.
    Init {
        /// The shard whose database holds the catalog until it moves (default `s0`).
        #[arg(long)]
        from: Option<String>,
    },
    /// Re-derive placements and routing keys from every shard's residency and key tables.
    Rebuild,
    /// Compare the catalog with the shards and report what differs.
    Reconcile,
}

pub async fn run(_config: &Config, _command: CatalogCommand) -> anyhow::Result<()> {
    super::arrives_with("admin catalog", "W2-OPS").await
}
