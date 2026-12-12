//! `rustdrive admin shard list|add|set|drain` (phase 8, decision T20): the shard registry in the
//! catalog. `check-replication` (phase 9, L13) runs the online move's prerequisites probe
//! between two shards without moving anything.
//!
//! `add` takes an empty database: it refuses one that is another shard's (its identity names
//! that shard) or that already holds tenants, migrates it, writes its identity and registers
//! it. Running it again for the same shard and database changes nothing. Nodes serve the new
//! shard once `database.shards.<id>` is in their configuration.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, anyhow, bail};
use clap::Subcommand;
use rustdrive_application::operator;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::tenant_directory::TenantDirectory as _;
use rustdrive_application::ports::tenant_replicator::ProbeReport;
use rustdrive_domain::shard::{Shard, ShardId, ShardState};
use rustdrive_postgres::catalog::admin::CatalogAdmin;
use rustdrive_postgres::catalog::{CatalogDb, PgTenantDirectory};
use uuid::Uuid;

use super::catalog::{OpenShard, initialized, open_catalog, open_shard, say};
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
    /// Change a shard's state (`active` ends a drain), whether it accepts new tenants, or its
    /// placement weight.
    Set {
        id: String,
        #[arg(long, value_parser = ["active", "draining"])]
        state: Option<String>,
        #[arg(long)]
        accepts_tenants: Option<bool>,
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=1_000_000))]
        weight: Option<u32>,
    },
    /// Stop placing tenants on a shard (its tenants stay until moved).
    Drain { id: String },
    /// Check every prerequisite of an online move from one shard to another (exit 1 when one
    /// is missing).
    CheckReplication {
        /// The source shard.
        from: String,
        /// The destination shard.
        to: String,
    },
}

pub async fn run(config: &Config, command: ShardCommand) -> anyhow::Result<()> {
    // The probe needs the shards' connections only, not the catalog.
    if let ShardCommand::CheckReplication { from, to } = &command {
        return check_replication(config, &parse_id(from)?, &parse_id(to)?).await;
    }
    let catalog = open_catalog(config)?;
    let installation = initialized(&catalog).await?;
    match command {
        ShardCommand::List => list(&catalog).await,
        ShardCommand::Add { id, url_file } => add(&catalog, installation, &id, &url_file).await,
        ShardCommand::Set {
            id,
            state,
            accepts_tenants,
            weight,
        } => {
            if state.is_none() && accepts_tenants.is_none() && weight.is_none() {
                bail!("nothing to change: give --state, --accepts-tenants or --weight");
            }
            let state = state.as_deref().and_then(ShardState::parse);
            update(&catalog, &id, |shard| {
                shard.state = state.unwrap_or(shard.state);
                shard.accepts_tenants = accepts_tenants.unwrap_or(shard.accepts_tenants);
                shard.weight = weight.unwrap_or(shard.weight);
            })
            .await
        }
        ShardCommand::CheckReplication { from, to } => {
            check_replication(config, &parse_id(&from)?, &parse_id(&to)?).await
        }
        ShardCommand::Drain { id } => {
            update(&catalog, &id, |shard| {
                shard.state = ShardState::Draining;
                shard.accepts_tenants = false;
            })
            .await
        }
    }
}

fn directory(catalog: &CatalogDb) -> PgTenantDirectory {
    PgTenantDirectory::new(catalog, Arc::new(UuidV7Ids))
}

pub(super) fn parse_id(id: &str) -> anyhow::Result<ShardId> {
    ShardId::parse(id).map_err(|e| anyhow!("{id:?}: {e}"))
}

/// The registry through the operator use case (tui-console K13), without readiness: the
/// command probes nothing.
async fn list(catalog: &CatalogDb) -> anyhow::Result<()> {
    let services = crate::wiring::operator::cli_services(catalog, Vec::new());
    let list = operator::shards(&services, &crate::wiring::operator::cli_operator()).await?;
    say(&format!(
        "{:<16}  {:<8}  {:<7}  {:>7}  {:>7}",
        "SHARD", "STATE", "ACCEPTS", "WEIGHT", "TENANTS"
    ));
    for shard in list.shards {
        let accepts = if shard.accepts_tenants { "yes" } else { "no" };
        say(&format!(
            "{:<16}  {:<8}  {accepts:<7}  {:>7}  {:>7}",
            shard.id.as_str(),
            shard.state.as_str(),
            shard.weight,
            shard.tenants
        ));
    }
    Ok(())
}

async fn add(
    catalog: &CatalogDb,
    installation: Uuid,
    id: &str,
    url_file: &Path,
) -> anyhow::Result<()> {
    let id = parse_id(id)?;
    let url = std::fs::read_to_string(url_file)
        .with_context(|| format!("reading {}", url_file.display()))?;
    let shard = open_shard(id.clone(), url.trim())?;
    let registered = directory(catalog)
        .shards()
        .await?
        .iter()
        .any(|s| s.id == id);
    ensure_claimable(&shard, installation, registered).await?;
    let applied = shard.db.migrate().await?;
    shard.admin.claim_identity(&id, installation).await?;
    let added = CatalogAdmin::new(catalog)
        .add_shard_if_missing(&Shard::open(id.clone()))
        .await?;
    let registration = if added {
        "registered"
    } else {
        "already registered"
    };
    say(&format!(
        "shard {id}: {} migrations applied, identity written, {registration}; add \
         database.shards.{id} to every node's configuration to serve it",
        applied.len()
    ));
    Ok(())
}

/// The database may become shard `shard.id`: it is that shard already (a re-run), or it has
/// no identity, holds no tenants, and no other database is registered under the ID.
async fn ensure_claimable(
    shard: &OpenShard,
    installation: Uuid,
    registered: bool,
) -> anyhow::Result<()> {
    let id = &shard.id;
    match shard.admin.identity().await? {
        Some(found) if found.shard == id.as_str() && found.installation == installation => Ok(()),
        Some(found) => bail!(
            "this database is shard {} of installation {}; it cannot be added as {id}",
            found.shard,
            found.installation
        ),
        None if registered => bail!(
            "shard {id} is registered with another database; this database cannot become {id}"
        ),
        None => match shard.admin.tenant_count().await? {
            0 => Ok(()),
            n => bail!(
                "this database holds {n} tenants: `shard add` takes an empty database (one \
                 that already holds tenants joins with `rustdrive admin catalog init`)"
            ),
        },
    }
}

/// Probes the prerequisites of an online move from `from` to `to` and prints each check.
async fn check_replication(config: &Config, from: &ShardId, to: &ShardId) -> anyhow::Result<()> {
    let report = crate::wiring::moves::replicator(config)?
        .probe(from, to)
        .await?;
    say(&render_probe(&report));
    if !report.ready() {
        bail!(
            "an online move from {from} to {to} is not possible: {}",
            report.describe_missing()
        );
    }
    Ok(())
}

fn render_probe(report: &ProbeReport) -> String {
    let mut lines = vec![format!(
        "{:<16}  {:<32}  {:<6}  FOUND",
        "SHARD", "PREREQUISITE", "OK"
    )];
    for check in &report.checks {
        let ok = if check.ok { "yes" } else { "no" };
        lines.push(format!(
            "{:<16}  {:<32}  {ok:<6}  {}",
            check.shard.as_str(),
            check.item.as_str(),
            check.found
        ));
    }
    for (shard, item) in report.unchecked() {
        lines.push(format!(
            "{:<16}  {:<32}  {:<6}  not checked",
            shard.as_str(),
            item.as_str(),
            "no"
        ));
    }
    if let Some(wal) = &report.source_wal {
        lines.push(format!(
            "{} writes {} bytes of WAL per second",
            report.from.as_str(),
            wal.bytes_per_second
        ));
    }
    lines.join("\n")
}

/// Changes a registered shard with `change`.
async fn update(
    catalog: &CatalogDb,
    id: &str,
    change: impl FnOnce(&mut Shard),
) -> anyhow::Result<()> {
    let id = parse_id(id)?;
    let directory = directory(catalog);
    let mut shard = directory
        .shards()
        .await?
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| anyhow!("no shard {id} is registered"))?;
    change(&mut shard);
    directory.register_shard(&shard).await?;
    let accepts = if shard.accepts_tenants {
        "accepts"
    } else {
        "does not accept"
    };
    say(&format!(
        "shard {id}: {}, {accepts} new tenants, weight {}",
        shard.state.as_str(),
        shard.weight
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        command: ShardCommand,
    }

    #[test]
    fn set_takes_a_weight_within_bounds() {
        let set = Cli::try_parse_from(["shard", "set", "s1", "--weight", "3"]).unwrap();
        assert!(matches!(
            set.command,
            ShardCommand::Set {
                weight: Some(3),
                ..
            }
        ));
        assert!(Cli::try_parse_from(["shard", "set", "s1", "--weight", "0"]).is_err());
        let closed = ["shard", "set", "s1", "--accepts-tenants", "false"];
        let closed = Cli::try_parse_from(closed).unwrap();
        assert!(matches!(
            closed.command,
            ShardCommand::Set {
                accepts_tenants: Some(false),
                ..
            }
        ));
        let undrain = Cli::try_parse_from(["shard", "set", "s1", "--state", "active"]).unwrap();
        assert!(matches!(
            undrain.command,
            ShardCommand::Set { state: Some(s), .. } if s == "active"
        ));
        assert!(Cli::try_parse_from(["shard", "set", "s1", "--state", "retired"]).is_err());
    }

    #[test]
    fn check_replication_takes_two_shards_and_reports_every_item() {
        let parsed = Cli::try_parse_from(["shard", "check-replication", "s0", "s1"]).unwrap();
        assert!(matches!(
            parsed.command,
            ShardCommand::CheckReplication { from, to } if from == "s0" && to == "s1"
        ));
        assert!(Cli::try_parse_from(["shard", "check-replication", "s0"]).is_err());
        let (s0, s1) = (parse_id("s0").unwrap(), parse_id("s1").unwrap());
        let report = ProbeReport {
            from: s0.clone(),
            to: s1,
            checks: vec![
                rustdrive_application::ports::tenant_replicator::PrerequisiteCheck {
                    shard: s0,
                    item: rustdrive_application::ports::tenant_replicator::Prerequisite::WalLevel,
                    found: "replica".into(),
                    ok: false,
                },
            ],
            source_wal: Some(rustdrive_application::ports::tenant_replicator::SourceWal {
                bytes_per_second: 4096,
                keep_bytes: None,
            }),
        };
        let text = render_probe(&report);
        assert!(
            text.contains("s0 writes 4096 bytes of WAL per second"),
            "{text}"
        );
        assert!(
            text.contains("wal_level") && text.contains("replica"),
            "{text}"
        );
        assert!(text.contains("create subscription") && text.contains("not checked"));
    }

    #[test]
    fn shard_ids_follow_the_grammar() {
        assert_eq!(parse_id("s1").unwrap().as_str(), "s1");
        assert!(parse_id("S1").is_err());
    }
}
