//! `rustdrive admin audit verify [--from <seq>]` (task 11.3, W2-AUDIT).

use anyhow::bail;
use clap::{Args, Subcommand};

use crate::config::Config;

#[derive(Debug, Subcommand)]
pub enum AuditCommand {
    /// Re-compute a tenant's hash chain and check its signed checkpoints. Exits non-zero at
    /// the first entry that fails, naming its sequence number.
    Verify(VerifyArgs),
}

#[derive(Debug, Args)]
pub struct VerifyArgs {
    /// Organization ID of the tenant.
    #[arg(long)]
    pub tenant: String,
    /// Start at this sequence number instead of the beginning.
    #[arg(long)]
    pub from: Option<i64>,
}

#[allow(
    clippy::unused_async,
    reason = "skeleton: the implementation awaits the database"
)]
pub async fn run(_config: &Config, command: AuditCommand) -> anyhow::Result<()> {
    match command {
        AuditCommand::Verify(_) => bail!("`admin audit verify` is not implemented in this build"),
    }
}
