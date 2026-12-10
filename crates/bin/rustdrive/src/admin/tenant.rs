//! `rustdrive admin tenant list|show|place` (phase 8, decision T20), and the move commands of
//! [`super::tenant_move`]. Tenant lists come from the catalog; no tenant-facing API names a
//! shard.

use std::sync::Arc;

use anyhow::{anyhow, bail};
use clap::Subcommand;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::tenant_directory::TenantDirectory as _;
use rustdrive_domain::OrgId;
use rustdrive_domain::shard::{Placement, PlacementPolicy, ShardState};
use rustdrive_postgres::catalog::admin::{CatalogAdmin, MoveRecord};
use rustdrive_postgres::catalog::{CatalogDb, PgTenantDirectory};
use time::format_description::well_known::Rfc3339;

use super::catalog::{initialized, open_catalog, say};
use super::shard::parse_id;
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
        TenantCommand::List => list(&catalog(config).await?).await,
        TenantCommand::Show { org } => show(&catalog(config).await?, &OrgId::new(org)).await,
        TenantCommand::Place { org, shard } => {
            place(&catalog(config).await?, &OrgId::new(org), &shard).await
        }
        TenantCommand::Move(command) => super::tenant_move::run(config, command).await,
    }
}

/// The initialized catalog.
async fn catalog(config: &Config) -> anyhow::Result<CatalogDb> {
    let catalog = open_catalog(config)?;
    initialized(&catalog).await?;
    Ok(catalog)
}

fn directory(catalog: &CatalogDb) -> PgTenantDirectory {
    PgTenantDirectory::new(catalog, Arc::new(UuidV7Ids))
}

const HEADER: [&str; 5] = ["ORG", "TENANT", "SHARD", "EPOCH", "STATE"];

fn row(p: &Placement) -> String {
    format!(
        "{:<32}  {:<36}  {:<16}  {:>5}  {}",
        p.org.as_str(),
        p.tenant,
        p.shard.as_str(),
        p.epoch.0,
        p.state.as_str()
    )
}

async fn list(catalog: &CatalogDb) -> anyhow::Result<()> {
    let [org, tenant, shard, epoch, state] = HEADER;
    say(&format!(
        "{org:<32}  {tenant:<36}  {shard:<16}  {epoch:>5}  {state}"
    ));
    for placement in CatalogAdmin::new(catalog).placements().await? {
        say(&row(&placement));
    }
    Ok(())
}

async fn show(catalog: &CatalogDb, org: &OrgId) -> anyhow::Result<()> {
    let placement = directory(catalog)
        .by_org(org)
        .await?
        .ok_or_else(|| anyhow!("no placement for organization {}", org.as_str()))?;
    say(&format!("organization {}", placement.org.as_str()));
    say(&format!("tenant       {}", placement.tenant));
    say(&format!("shard        {}", placement.shard));
    say(&format!("epoch        {}", placement.epoch.0));
    say(&format!("state        {}", placement.state));
    say(&format!("prefix       t/{}/", placement.short_id));
    let moves = CatalogAdmin::new(catalog)
        .moves_of(placement.tenant)
        .await?;
    if moves.is_empty() {
        say("moves        none");
    }
    for record in &moves {
        say(&format!("move         {}", describe_move(record)));
    }
    Ok(())
}

fn describe_move(m: &MoveRecord) -> String {
    let at = |t: time::OffsetDateTime| t.format(&Rfc3339).unwrap_or_else(|_| t.to_string());
    let finished = m.finished_at.map_or_else(|| "unfinished".to_owned(), at);
    let error = m
        .error
        .as_deref()
        .map_or_else(String::new, |e| format!(" ({e})"));
    format!(
        "{} {} -> {} step {} started {} finished {finished}{error}",
        m.id,
        m.from,
        m.to,
        m.step,
        at(m.started_at)
    )
}

/// Pre-places `org` on `shard` (state `provisioning`; its first request completes it, T8).
async fn place(catalog: &CatalogDb, org: &OrgId, shard: &str) -> anyhow::Result<()> {
    let shard = parse_id(shard)?;
    let directory = directory(catalog);
    if let Some(placed) = directory.by_org(org).await? {
        if placed.shard != shard {
            bail!(
                "organization {} is already placed on {}; moving it is `rustdrive admin tenant move`",
                org.as_str(),
                placed.shard
            );
        }
        say(&format!(
            "organization {} is already placed on {shard}",
            org.as_str()
        ));
        return Ok(());
    }
    let target = directory
        .shards()
        .await?
        .into_iter()
        .find(|s| s.id == shard);
    match target {
        None => bail!("no shard {shard} is registered"),
        Some(s) if s.state != ShardState::Active => bail!("shard {shard} is {}", s.state),
        Some(_) => {}
    }
    let placed = directory
        .provision(org, &PlacementPolicy::Shard(shard))
        .await?;
    say(&row(&placed));
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use rustdrive_domain::TenantId;
    use rustdrive_domain::shard::{PlacementEpoch, PlacementState, ShardId};
    use uuid::Uuid;

    use super::*;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        command: TenantCommand,
    }

    #[test]
    fn place_takes_an_organization_and_a_shard() {
        let cli = ["tenant", "place", "--org", "acme", "--shard", "s1"];
        let cli = Cli::try_parse_from(cli).unwrap();
        assert!(matches!(
            cli.command,
            TenantCommand::Place { org, shard } if org == "acme" && shard == "s1"
        ));
        assert!(Cli::try_parse_from(["tenant", "place", "--org", "acme"]).is_err());
    }

    #[test]
    fn a_placement_row_names_shard_epoch_and_state() {
        let placement = Placement {
            tenant: TenantId::from_uuid(Uuid::nil()),
            org: OrgId::new("acme"),
            short_id: "000000000000".into(),
            shard: ShardId::parse("s1").unwrap(),
            epoch: PlacementEpoch(2),
            state: PlacementState::Moving,
        };
        let line = row(&placement);
        for part in ["acme", "s1", " 2", "moving"] {
            assert!(line.contains(part), "{line}");
        }
    }

    #[test]
    fn a_move_is_described_with_its_step_and_error() {
        let record = MoveRecord {
            id: Uuid::nil(),
            from: "s0".into(),
            to: "s1".into(),
            step: "aborted".into(),
            started_at: time::OffsetDateTime::UNIX_EPOCH,
            finished_at: None,
            error: Some("drain timed out".into()),
        };
        let line = describe_move(&record);
        assert!(line.contains("s0 -> s1 step aborted"), "{line}");
        assert!(line.contains("1970-01-01T00:00:00Z"), "{line}");
        assert!(line.contains("unfinished (drain timed out)"), "{line}");
    }
}
