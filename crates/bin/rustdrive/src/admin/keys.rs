//! `rustdrive admin keys rotate|shred` (tasks 10.1 and 10.2, W3-KEYS).

use anyhow::bail;
use clap::{Args, Subcommand};

use crate::config::Config;

#[derive(Debug, Subcommand)]
pub enum KeysCommand {
    /// Start (or resume) rotating a tenant's KEK: every DEK is re-wrapped by a resumable job.
    Rotate(TenantArg),
    /// Crypto-shred one blob's DEK or the tenant's KEK. Irreversible.
    Shred(ShredArgs),
}

#[derive(Debug, Args)]
pub struct TenantArg {
    /// Organization ID of the tenant.
    #[arg(long)]
    pub tenant: String,
}

#[derive(Debug, Args)]
pub struct ShredArgs {
    #[command(flatten)]
    pub tenant: TenantArg,
    /// Shred the blob behind this version (and every version sharing it).
    #[arg(long, conflicts_with = "all")]
    pub version_id: Option<String>,
    /// Shred the tenant KEK: all of the tenant's content becomes unreadable.
    #[arg(long, requires = "confirm")]
    pub all: bool,
    /// The tenant's organization ID again, as confirmation for `--all`.
    #[arg(long)]
    pub confirm: Option<String>,
}

#[allow(
    clippy::unused_async,
    reason = "skeleton: the implementation awaits the database"
)]
pub async fn run(_config: &Config, command: KeysCommand) -> anyhow::Result<()> {
    match command {
        KeysCommand::Rotate(_) => bail!("`admin keys rotate` is not implemented in this build"),
        KeysCommand::Shred(_) => bail!("`admin keys shred` is not implemented in this build"),
    }
}
