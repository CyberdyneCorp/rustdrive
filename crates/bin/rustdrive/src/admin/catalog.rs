//! `rustdrive admin catalog init|rebuild|reconcile` (phase 8, decisions T13, T20 and T21).
//!
//! - `init` creates (or migrates) the catalog, settles the installation ID, writes each
//!   configured shard's identity, registers it, back-fills residency, then rebuilds placements
//!   and routing keys from the shards. Run it once when upgrading a phase-7 installation, and
//!   again with `--from <shard>` to move a co-located catalog to `database.catalog.url`.
//! - `rebuild` re-derives placements and routing keys from every configured shard (after a
//!   catalog restore, say): see [`plan`] for the rules. A tenant several shards claim is
//!   reported and left unavailable, never guessed; the command then exits non-zero.
//! - `reconcile` compares the catalog with the shards and prints every difference, changing
//!   nothing; it exits non-zero when there is one.
//!
//! Every shard must answer: a rebuild that cannot read a shard writes nothing. `init` and
//! `rebuild` refuse while a tenant move is unfinished, and when the catalog registers or places
//! tenants on a shard the configuration does not name (unless `--skip-shard` names it: its
//! tenants and their routing keys are then left as they are). A placement that changes while
//! the rebuild runs is left as it is and reported. The commands also open the helpers the other
//! phase-8 operator commands share ([`open_catalog`], [`open_shards`],
//! [`tenant_database`]).

mod plan;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use clap::Subcommand;
use rustdrive_application::ports::IdGen as _;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::tenant_directory::TenantDirectory as _;
use rustdrive_domain::shard::{Placement, Shard, ShardId};
use rustdrive_domain::{OrgId, TenantId};
use rustdrive_postgres::catalog::admin::{CatalogAdmin, CatalogRebuild, PlacementChange};
use rustdrive_postgres::catalog::{CatalogDb, PgTenantDirectory};
use rustdrive_postgres::shard_admin::ShardAdmin;
use rustdrive_postgres::{Database, DbSettings};
use secrecy::ExposeSecret as _;
use uuid::Uuid;

use self::plan::{Plan, ShardScan};
use crate::config::Config;
use crate::wiring;

/// Connections per pool of a one-shot operator command.
const ADMIN_POOL: u32 = 2;
/// A routing key younger than this may be a reservation whose shard commit is in flight (T7):
/// a rebuild does not remove it; `catalog.routes_reconcile` does once it is older.
const RESERVATION_GRACE: Duration = Duration::from_secs(3600);

#[derive(Debug, Subcommand)]
pub enum CatalogCommand {
    /// Create the catalog, register the shard, write its identity and back-fill placements,
    /// residency and routing keys.
    Init {
        /// The shard whose database holds the catalog until it moves (default `s0`).
        #[arg(long)]
        from: Option<String>,
        /// A registered shard that is not configured; its tenants are left as they are.
        #[arg(long = "skip-shard")]
        skip: Vec<String>,
    },
    /// Re-derive placements and routing keys from every shard's residency and key tables.
    Rebuild {
        /// A registered shard that is not configured; its tenants are left as they are.
        #[arg(long = "skip-shard")]
        skip: Vec<String>,
    },
    /// Compare the catalog with the shards and report what differs.
    Reconcile,
}

pub async fn run(config: &Config, command: CatalogCommand) -> anyhow::Result<()> {
    match command {
        CatalogCommand::Init { from, skip } => {
            init(config, from.as_deref(), &skip_list(&skip)?).await
        }
        CatalogCommand::Rebuild { skip } => rebuild(config, &skip_list(&skip)?).await,
        CatalogCommand::Reconcile => reconcile(config).await,
    }
}

/// A configured shard, opened for an operator command.
pub(super) struct OpenShard {
    pub id: ShardId,
    pub db: Database,
    pub admin: ShardAdmin,
}

/// Every configured shard (`s0` in the single-database form), by ID. Nothing connects yet.
pub(super) fn open_shards(config: &Config) -> anyhow::Result<Vec<OpenShard>> {
    let shards = config.database.shard_connections()?;
    if shards.is_empty() {
        bail!("no database is configured: set database.url or database.shards.<id>.url");
    }
    shards
        .into_values()
        .map(|shard| open_shard(shard.id, shard.url.expose_secret()))
        .collect()
}

/// The shard `id` at `url`.
pub(super) fn open_shard(id: ShardId, url: &str) -> anyhow::Result<OpenShard> {
    let db = Database::connect_lazy(&DbSettings {
        url: url.to_owned(),
        max_connections: ADMIN_POOL,
    })?;
    let admin = ShardAdmin::new(&db);
    Ok(OpenShard { id, db, admin })
}

/// The URL of the database holding `org`'s tenant: the only one, or with several shards the one
/// the catalog places it on.
pub(super) async fn tenant_database_url(config: &Config, org: &str) -> anyhow::Result<String> {
    let mut shards = config.database.shard_connections()?;
    if shards.len() <= 1 {
        let url = config.database_url();
        return url
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("database.url is not set"));
    }
    let catalog = wiring::postgres::catalog(config)?;
    let placement = PgTenantDirectory::new(&catalog, Arc::new(UuidV7Ids))
        .by_org(&OrgId::new(org))
        .await?
        .ok_or_else(|| anyhow!("no tenant for organization `{org}`"))?;
    let shard = shards.remove(&placement.shard).ok_or_else(|| {
        anyhow!(
            "organization `{org}` is placed on shard {}, which is not configured",
            placement.shard
        )
    })?;
    Ok(shard.url.expose_secret().to_owned())
}

/// A small pool on the database holding `org`'s tenant ([`tenant_database_url`]).
pub(super) async fn tenant_database(config: &Config, org: &str) -> anyhow::Result<Database> {
    Ok(Database::connect_lazy(&DbSettings {
        url: tenant_database_url(config, org).await?,
        max_connections: ADMIN_POOL,
    })?)
}

/// The catalog: `database.catalog.url`, else shard `s0`'s database.
pub(super) fn open_catalog(config: &Config) -> anyhow::Result<CatalogDb> {
    if let Some(url) = config.database.catalog_connection().url {
        return connect_catalog(url.expose_secret());
    }
    let mut shards = config.database.shard_connections()?;
    let s0 = shards.remove(&ShardId::single()).ok_or_else(|| {
        anyhow!("database.catalog.url is required when no shard s0 is configured")
    })?;
    connect_catalog(s0.url.expose_secret())
}

fn connect_catalog(url: &str) -> anyhow::Result<CatalogDb> {
    Ok(CatalogDb::connect_lazy(&DbSettings {
        url: url.to_owned(),
        max_connections: ADMIN_POOL,
    })?)
}

/// The installation ID of a catalog that `catalog init` set up and that this binary's catalog
/// migrations describe.
pub(super) async fn initialized(catalog: &CatalogDb) -> anyhow::Result<Uuid> {
    let status = catalog.status().await?;
    if !status.is_current() {
        bail!(
            "the catalog is not initialized or its schema is behind: run `rustdrive admin catalog init`"
        );
    }
    CatalogAdmin::new(catalog)
        .installation_id()
        .await?
        .ok_or_else(|| {
            anyhow!("the catalog is not initialized: run `rustdrive admin catalog init`")
        })
}

fn skip_list(ids: &[String]) -> anyhow::Result<BTreeSet<ShardId>> {
    ids.iter()
        .map(|id| ShardId::parse(id).map_err(|e| anyhow!("--skip-shard {id}: {e}")))
        .collect()
}

async fn init(config: &Config, from: Option<&str>, skip: &BTreeSet<ShardId>) -> anyhow::Result<()> {
    let catalog = open_catalog(config)?;
    let applied = catalog.migrate().await?;
    say(&format!("catalog: {} migrations applied", applied.len()));
    let admin = CatalogAdmin::new(&catalog);
    let shards = open_shards(config)?;
    let source = from.map(|id| source_catalog(config, id)).transpose()?;
    let installation = choose_installation(&admin, source.as_ref(), &shards).await?;
    say(&format!("installation {installation}"));
    if let Some(source) = &source {
        let copied = admin.copy_shards_from(source).await?;
        say(&format!(
            "copied {copied} shard registrations from the old catalog"
        ));
    }
    refuse_unfinished_moves(&admin).await?;
    for shard in &shards {
        prepare_shard(&admin, shard, installation).await?;
    }
    let plan = rebuild_from(&catalog, &shards, skip).await?;
    if let Some(source) = &source {
        let copied = admin.copy_moves_from(source).await?;
        say(&format!(
            "copied {copied} tenant moves from the old catalog"
        ));
    }
    finish(&plan)
}

/// The catalog in shard `from`'s database, which `init --from` moves to `database.catalog.url`.
fn source_catalog(config: &Config, from: &str) -> anyhow::Result<CatalogDb> {
    if config.database.catalog_connection().url.is_none() {
        bail!("--from moves the catalog to database.catalog.url, which is not set");
    }
    let id = ShardId::parse(from).map_err(|e| anyhow!("--from {from}: {e}"))?;
    let shards = config.database.shard_connections()?;
    let shard = shards
        .get(&id)
        .ok_or_else(|| anyhow!("--from {id}: no such shard is configured"))?;
    connect_catalog(shard.url.expose_secret())
}

/// The catalog's installation ID; for a new catalog, the one the old catalog or the shards
/// already carry, else a fresh one.
async fn choose_installation(
    admin: &CatalogAdmin,
    source: Option<&CatalogDb>,
    shards: &[OpenShard],
) -> anyhow::Result<Uuid> {
    if let Some(id) = admin.installation_id().await? {
        return Ok(id);
    }
    let mut known = BTreeSet::new();
    if let Some(source) = source {
        let old = CatalogAdmin::new(source).installation_id().await;
        known.extend(old.context("reading the old catalog")?);
    }
    for shard in shards {
        known.extend(shard.admin.identity().await?.map(|i| i.installation));
    }
    let proposed = match known.len() {
        0 => UuidV7Ids.next(),
        1 => known.pop_first().unwrap_or_else(|| UuidV7Ids.next()),
        _ => bail!("the shards belong to different installations: {known:?}"),
    };
    Ok(admin.adopt_installation_id(proposed).await?)
}

/// Checks the shard's schema, writes its identity, registers it and back-fills residency.
async fn prepare_shard(
    admin: &CatalogAdmin,
    shard: &OpenShard,
    installation: Uuid,
) -> anyhow::Result<()> {
    let id = &shard.id;
    let status = shard
        .db
        .status()
        .await
        .with_context(|| format!("shard {id}"))?;
    if !status.is_current() {
        bail!(
            "shard {id}: pending migrations {:?}: run `rustdrive migrate` first",
            status.pending
        );
    }
    if let Err(err) = shard.admin.claim_identity(id, installation).await {
        let found = shard.admin.identity().await?;
        let found = found.map_or_else(String::new, |i| {
            format!(
                ": it is shard {} of installation {}",
                i.shard, i.installation
            )
        });
        return Err(err).with_context(|| format!("shard {id}{found}"));
    }
    let registered = admin.add_shard_if_missing(&Shard::open(id.clone())).await?;
    let residency = shard.admin.backfill_residency().await?;
    let action = if registered {
        "registered"
    } else {
        "already registered"
    };
    say(&format!(
        "shard {id}: identity written, {action}, {residency} residency rows back-filled"
    ));
    Ok(())
}

async fn rebuild(config: &Config, skip: &BTreeSet<ShardId>) -> anyhow::Result<()> {
    let catalog = open_catalog(config)?;
    let installation = initialized(&catalog).await?;
    let admin = CatalogAdmin::new(&catalog);
    let shards = open_shards(config)?;
    verify_identities(&shards, installation).await?;
    refuse_unfinished_moves(&admin).await?;
    for shard in &shards {
        if admin
            .add_shard_if_missing(&Shard::open(shard.id.clone()))
            .await?
        {
            say(&format!(
                "shard {}: registered again as active, accepting tenants, weight 1; check it \
                 with `rustdrive admin shard set`",
                shard.id
            ));
        }
    }
    let plan = rebuild_from(&catalog, &shards, skip).await?;
    finish(&plan)
}

async fn refuse_unfinished_moves(admin: &CatalogAdmin) -> anyhow::Result<()> {
    match admin.unfinished_moves().await? {
        0 => Ok(()),
        n => bail!(
            "{n} tenant moves are unfinished: wait for them (`rustdrive admin tenant \
             move-status`) or abort them, then run the command again"
        ),
    }
}

/// The shards the catalog registers (and has not retired) or places tenants on that are not
/// configured, except those in `skip`.
async fn unconfigured_shards(
    catalog: &CatalogDb,
    placements: &[Placement],
    shards: &[OpenShard],
    skip: &BTreeSet<ShardId>,
) -> anyhow::Result<BTreeSet<ShardId>> {
    let registered = PgTenantDirectory::new(catalog, Arc::new(UuidV7Ids))
        .shards()
        .await?;
    let configured: BTreeSet<&ShardId> = shards.iter().map(|s| &s.id).collect();
    let mut missing = plan::unconfigured(&registered, placements, &configured);
    missing.retain(|id| !skip.contains(id));
    Ok(missing)
}

fn unconfigured_line(id: &ShardId) -> String {
    format!(
        "shard {id}: registered or placing tenants in the catalog but not configured: add \
         database.shards.{id}, or pass --skip-shard {id} to leave its tenants as they are"
    )
}

async fn reconcile(config: &Config) -> anyhow::Result<()> {
    let catalog = open_catalog(config)?;
    let installation = initialized(&catalog).await?;
    let admin = CatalogAdmin::new(&catalog);
    let shards = open_shards(config)?;
    verify_identities(&shards, installation).await?;
    let scans = scan(&shards).await?;
    let (placements, routes) = (admin.placements().await?, admin.routes().await?);
    let recent = admin.recent_routes(RESERVATION_GRACE).await?;
    let plan = plan::plan(&scans, &placements);
    let missing = unconfigured_shards(&catalog, &placements, &shards, &BTreeSet::new()).await?;
    let mut differences: Vec<String> = missing.iter().map(unconfigured_line).collect();
    differences.extend(plan::differences(&plan, &placements, &routes, &recent));
    for line in plan::pending_reservations(&plan, &recent) {
        say(&line);
    }
    for line in &differences {
        say(line);
    }
    if differences.is_empty() {
        say("the catalog matches the shards");
        return Ok(());
    }
    bail!(
        "{} differences between the catalog and the shards",
        differences.len()
    )
}

/// Refuses shards whose database is not the shard the configuration names.
async fn verify_identities(shards: &[OpenShard], installation: Uuid) -> anyhow::Result<()> {
    for shard in shards {
        let id = &shard.id;
        let identity = shard
            .admin
            .identity()
            .await
            .with_context(|| format!("shard {id}"))?;
        match identity {
            Some(i) if i.shard == id.as_str() && i.installation == installation => {}
            Some(i) => bail!(
                "the database configured as shard {id} is shard {} of installation {}",
                i.shard,
                i.installation
            ),
            None => bail!(
                "shard {id} has no identity: run `rustdrive admin catalog init` (or `shard add`)"
            ),
        }
    }
    Ok(())
}

/// Reads every shard's tenants and routing keys; any failure stops the command.
async fn scan(shards: &[OpenShard]) -> anyhow::Result<Vec<ShardScan>> {
    let mut scans = Vec::with_capacity(shards.len());
    for shard in shards {
        let context = || format!("reading shard {}", shard.id);
        let holdings = shard.admin.holdings().await.with_context(context)?;
        let routes = shard.admin.routing_keys().await.with_context(context)?;
        say(&format!(
            "shard {}: {} tenants recorded, {} routing keys",
            shard.id,
            holdings.len(),
            routes.len()
        ));
        scans.push(ShardScan {
            shard: shard.id.clone(),
            holdings,
            routes,
        });
    }
    Ok(scans)
}

/// Derives placements and routing keys from the shards and writes them in one transaction.
async fn rebuild_from(
    catalog: &CatalogDb,
    shards: &[OpenShard],
    skip: &BTreeSet<ShardId>,
) -> anyhow::Result<Plan> {
    let admin = CatalogAdmin::new(catalog);
    let existing = admin.placements().await?;
    let missing = unconfigured_shards(catalog, &existing, shards, skip).await?;
    if !missing.is_empty() {
        for id in &missing {
            say(&unconfigured_line(id));
        }
        bail!("the configuration does not name every shard of the catalog; nothing was written");
    }
    let scans = scan(shards).await?;
    let mut plan = plan::plan(&scans, &existing);
    let rebuild = CatalogRebuild {
        placements: changes(&plan, &existing),
        routes: plan.routes.clone(),
        placed: plan.placements.iter().map(|p| p.tenant).collect(),
        keep_reservations: RESERVATION_GRACE,
    };
    let applied = admin.apply(&rebuild).await?;
    say(&format!(
        "placements: {} of {} written; routing keys: {} of {} written, {} removed",
        applied.placements,
        plan.placements.len(),
        applied.routes,
        plan.routes.len(),
        applied.routes_removed
    ));
    plan.issues.extend(applied.skipped.iter().map(skipped_line));
    Ok(plan)
}

/// The placements of `plan` that differ from the catalog's, with what the catalog held.
fn changes(plan: &Plan, existing: &[Placement]) -> Vec<PlacementChange> {
    let seen: BTreeMap<TenantId, &Placement> = existing.iter().map(|p| (p.tenant, p)).collect();
    plan.placements
        .iter()
        .filter(|want| {
            seen.get(&want.tenant).is_none_or(|have| {
                (&have.shard, have.epoch, have.state) != (&want.shard, want.epoch, want.state)
            })
        })
        .map(|want| PlacementChange {
            want: want.clone(),
            seen: seen.get(&want.tenant).map(|p| (*p).clone()),
        })
        .collect()
}

fn skipped_line(tenant: &TenantId) -> String {
    format!(
        "tenant {tenant}: its placement changed while the rebuild ran; left as it is with its \
         routing keys (run the rebuild again)"
    )
}

/// Reports what the rebuild could not decide; non-zero when there is anything.
fn finish(plan: &Plan) -> anyhow::Result<()> {
    for conflict in &plan.conflicts {
        say(&plan::conflict_line(conflict));
    }
    for issue in &plan.issues {
        say(issue);
    }
    if plan.conflicts.is_empty() && plan.issues.is_empty() {
        return Ok(());
    }
    bail!(
        "{} tenants left unavailable and {} other problems left as they are (see above)",
        plan.conflicts.len(),
        plan.issues.len()
    )
}

/// One line of a command's report.
#[allow(
    clippy::print_stdout,
    reason = "the operator commands print their report"
)]
pub(super) fn say(line: &str) {
    println!("{line}");
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        command: CatalogCommand,
    }

    #[test]
    fn the_command_line_takes_init_from_rebuild_and_reconcile() {
        let init = Cli::try_parse_from(["catalog", "init", "--from", "s0"]).unwrap();
        assert!(matches!(init.command, CatalogCommand::Init { from: Some(s), .. } if s == "s0"));
        let rebuild = Cli::try_parse_from(["catalog", "rebuild"]).unwrap();
        assert!(matches!(rebuild.command, CatalogCommand::Rebuild { skip } if skip.is_empty()));
        let skipping = [
            "catalog",
            "rebuild",
            "--skip-shard",
            "s2",
            "--skip-shard",
            "s3",
        ];
        let skipping = Cli::try_parse_from(skipping).unwrap();
        let CatalogCommand::Rebuild { skip } = skipping.command else {
            panic!("rebuild");
        };
        let skip = skip_list(&skip).unwrap();
        assert_eq!(skip.len(), 2);
        assert!(skip_list(&["S2".to_owned()]).is_err());
        assert!(Cli::try_parse_from(["catalog", "reconcile"]).is_ok());
    }

    #[test]
    fn without_a_database_the_commands_say_what_to_set() {
        let config = Config::default();
        let err = open_shards(&config).err().unwrap().to_string();
        assert!(err.contains("database.url"), "{err}");
        let err = open_catalog(&config).err().unwrap().to_string();
        assert!(err.contains("database.catalog.url"), "{err}");
    }

    #[tokio::test]
    async fn init_from_needs_a_catalog_url_and_a_configured_shard() {
        let mut config = Config::default();
        config.database.url = Some("postgres://u@h/db".to_owned().into());
        let err = source_catalog(&config, "s0").err().unwrap().to_string();
        assert!(err.contains("database.catalog.url"), "{err}");
        config.database.catalog.url = Some("postgres://u@h/cat".to_owned().into());
        let err = source_catalog(&config, "s9").err().unwrap().to_string();
        assert!(err.contains("s9"), "{err}");
        assert!(source_catalog(&config, "s0").is_ok());
    }

    #[test]
    fn a_rebuild_with_a_conflict_fails_naming_it() {
        let mut plan = Plan::default();
        assert!(finish(&plan).is_ok());
        plan.issues.push("something".into());
        let err = finish(&plan).unwrap_err().to_string();
        assert!(err.contains("1 other problems"), "{err}");
    }
}
