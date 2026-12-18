//! `rustdrive admin thumbnails purge [--tenant <org>]` (change `thumbnails-previews`, TH12;
//! task 3.7): drops the thumbnails of one tenant, or of every tenant the configured shards hold,
//! in batches, each recorded in the audit log as `thumbnails.purged` by `operator:cli`. The
//! content stays, and a later view makes the picture again. An interrupted purge loses nothing;
//! run it again to finish. It needs no running server.

use anyhow::{Context as _, bail};
use clap::{Args, Subcommand};
use rustdrive_application::ErrorCode;
use rustdrive_application::quota::operator as quota;
use rustdrive_application::usecases::keys::operator;
use rustdrive_application::usecases::thumbnails::{PURGE_BATCH, PurgeReport, purge_thumbnails};
use rustdrive_domain::shard::Residency;
use rustdrive_domain::{OrgId, TenantId};
use rustdrive_postgres::Database;

use super::catalog::{open_shards, tenant_database};
use crate::config::Config;
use crate::wiring;

#[derive(Debug, Subcommand)]
pub enum ThumbnailsCommand {
    /// Delete the thumbnails of one tenant, or of every tenant. Audited; the files stay, and
    /// their thumbnails are made again when they are next viewed.
    Purge(PurgeArgs),
}

#[derive(Debug, Args)]
pub struct PurgeArgs {
    /// Organization ID of the tenant; every tenant of every configured shard without it.
    #[arg(long)]
    pub tenant: Option<String>,
}

pub async fn run(config: &Config, command: ThumbnailsCommand) -> anyhow::Result<()> {
    let ThumbnailsCommand::Purge(args) = command;
    match args.tenant {
        Some(org) => purge_one(config, &org).await,
        None => purge_all(config).await,
    }
}

async fn purge_one(config: &Config, org: &str) -> anyhow::Result<()> {
    let db = tenant_database(config, org).await?;
    let uow = wiring::postgres::unit_of_work(&db);
    let tenant = match quota::tenant(&*uow, &OrgId::new(org)).await {
        Err(err) if err.is(ErrorCode::NotFound) => bail!("no tenant for organization `{org}`"),
        other => other?,
    };
    let report = purge(&db, tenant).await?;
    print_stdout(&render(org, &report));
    Ok(())
}

/// Every tenant active on every configured shard; a moving or departed one is left to the
/// shard that holds it.
async fn purge_all(config: &Config) -> anyhow::Result<()> {
    for shard in open_shards(config)? {
        let failed = || format!("shard {} did not answer", shard.id);
        let holdings = shard.admin.holdings().await.with_context(failed)?;
        let active = holdings.iter().filter(|h| h.residency == Residency::Active);
        for holding in active {
            let report = purge(&shard.db, holding.tenant).await?;
            let org = holding.org.as_ref().map_or("?", OrgId::as_str);
            print_stdout(&render(org, &report));
        }
    }
    Ok(())
}

async fn purge(db: &Database, tenant: TenantId) -> anyhow::Result<PurgeReport> {
    let uow = wiring::postgres::unit_of_work(db);
    purge_thumbnails(&*uow, tenant, &operator(), PURGE_BATCH)
        .await
        .with_context(|| {
            format!("purging the thumbnails of tenant {tenant}; run it again to finish")
        })
}

/// One line per tenant, as documented in `docs/thumbnails.md`.
fn render(org: &str, report: &PurgeReport) -> String {
    format!(
        "tenant {org}: {} thumbnails purged ({} pictures), {} batches\n",
        report.records, report.pictures, report.batches
    )
}

#[allow(clippy::print_stdout, reason = "the command's output")]
fn print_stdout(text: &str) {
    print!("{text}");
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        command: ThumbnailsCommand,
    }

    #[test]
    fn purge_takes_an_optional_tenant() {
        let cli = Cli::try_parse_from(["thumbnails", "purge", "--tenant", "org-a"]).unwrap();
        let ThumbnailsCommand::Purge(args) = cli.command;
        assert_eq!(args.tenant.as_deref(), Some("org-a"));
        let cli = Cli::try_parse_from(["thumbnails", "purge"]).unwrap();
        let ThumbnailsCommand::Purge(args) = cli.command;
        assert_eq!(args.tenant, None, "every tenant");
        assert!(Cli::try_parse_from(["thumbnails", "purge", "--all"]).is_err());
    }

    #[test]
    fn the_output_says_what_was_purged() {
        let report = PurgeReport {
            records: 7,
            pictures: 5,
            batches: 1,
        };
        assert_eq!(
            render("org-a", &report),
            "tenant org-a: 7 thumbnails purged (5 pictures), 1 batches\n"
        );
    }
}
