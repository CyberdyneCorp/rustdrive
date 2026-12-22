//! `rustdrive admin ...`: operator commands that act on one tenant.
//!
//! Skeleton: the command line is final; `keys.rs` (W3-KEYS) and `audit.rs` (W2-AUDIT) fill in
//! the bodies. Phase 8 adds the shard, tenant, catalog and report commands as stubs, filled by
//! W2-OPS (and the tenant moves by W2-MOVE-CORE).

pub mod audit;
pub mod credits;
pub mod keys;
// Phase 8 (T20).
pub mod catalog;
pub mod reports;
pub mod shard;
pub mod tenant;
pub mod tenant_move;
// Quotas (change quotas-usage-metering).
pub mod quota;
pub mod usage;
// Retention and legal hold (change retention-legal-hold-worm).
pub mod retention;
// Thumbnails (change thumbnails-previews).
pub mod thumbnails;
// AI insights (change ai-metadata-pipeline).
pub mod ai;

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
    /// The shards of the installation (phase 8).
    #[command(subcommand)]
    Shard(shard::ShardCommand),
    /// Tenant placements and moves between shards (phase 8).
    #[command(subcommand)]
    Tenant(tenant::TenantCommand),
    /// The catalog of placements and routing keys (phase 8).
    #[command(subcommand)]
    Catalog(catalog::CatalogCommand),
    /// Reports across every shard (phase 8).
    #[command(subcommand)]
    Report(reports::ReportCommand),
    /// A tenant's plan, limit override and plan sync (quotas).
    #[command(subcommand)]
    Quota(quota::QuotaCommand),
    /// Usage reconcile and daily snapshots (quotas).
    #[command(subcommand)]
    Usage(usage::UsageCommand),
    /// Automatic deletion, and the recheck of legal holds after a restore.
    #[command(subcommand)]
    Retention(retention::RetentionCommand),
    /// An organization's legal holds (read only).
    #[command(subcommand)]
    Hold(retention::HoldCommand),
    /// Thumbnails: delete them, for one tenant or all.
    #[command(subcommand)]
    Thumbnails(thumbnails::ThumbnailsCommand),
    /// AI insights: consents and use, a check of the model gateway, and deleting them.
    #[command(subcommand)]
    Ai(ai::AiCommand),
}

pub async fn run(config: &Config, command: AdminCommand) -> anyhow::Result<()> {
    match command {
        AdminCommand::Keys(cmd) => keys::run(config, cmd).await,
        AdminCommand::Audit(cmd) => audit::run(config, cmd).await,
        AdminCommand::Credits(cmd) => credits::run(config, cmd).await,
        AdminCommand::Shard(cmd) => shard::run(config, cmd).await,
        AdminCommand::Tenant(cmd) => tenant::run(config, cmd).await,
        AdminCommand::Catalog(cmd) => catalog::run(config, cmd).await,
        AdminCommand::Report(cmd) => reports::run(config, cmd).await,
        AdminCommand::Quota(cmd) => quota::run(config, cmd).await,
        AdminCommand::Usage(cmd) => usage::run(config, cmd).await,
        AdminCommand::Retention(cmd) => retention::run(config, cmd).await,
        AdminCommand::Hold(cmd) => retention::run_hold(config, cmd).await,
        AdminCommand::Thumbnails(cmd) => thumbnails::run(config, cmd).await,
        AdminCommand::Ai(cmd) => ai::run(config, cmd).await,
    }
}
