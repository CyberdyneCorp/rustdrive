//! `rustdrive admin ...`: operator commands that act on one tenant.
//!
//! Skeleton: the command line is final; `keys.rs` (W3-KEYS) and `audit.rs` (W2-AUDIT) fill in
//! the bodies.

pub mod audit;
pub mod credits;
pub mod keys;

use clap::Subcommand;

use crate::config::Config;

#[derive(Debug, Subcommand)]
pub enum AdminCommand {
    /// Tenant key rotation and crypto-shredding.
    #[command(subcommand)]
    Keys(keys::KeysCommand),
    /// Audit chain verification.
    #[command(subcommand)]
    Audit(audit::AuditCommand),
    /// Arweave credits of a tenant (phase 6).
    #[command(subcommand)]
    Credits(credits::CreditsCommand),
}

pub async fn run(config: &Config, command: AdminCommand) -> anyhow::Result<()> {
    match command {
        AdminCommand::Keys(cmd) => keys::run(config, cmd).await,
        AdminCommand::Audit(cmd) => audit::run(config, cmd).await,
        AdminCommand::Credits(cmd) => credits::run(config, cmd).await,
    }
}
