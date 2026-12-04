//! `rustdrive admin keys rotate|status|abort|shred` (tasks 10.1 and 10.2).
//!
//! The commands act as the operator (`operator:cli` in the audit log) through the database and
//! the KMS; they need no running server. A rotation's DEKs are re-wrapped by the worker role's
//! `keys.rotate` job.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use clap::{Args, Subcommand};
use rustdrive_application::ErrorCode;
use rustdrive_application::content::ContentKeys;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::usecases::keys::{KeyManager, KeyStatus, ShredTarget, operator};
use rustdrive_domain::{KeyRotation, OrgId, RotationState, TenantId, VersionId};
use rustdrive_postgres::Database;

use crate::config::Config;
use crate::wiring;

/// How often `rotate --wait` polls the rotation's progress.
const POLL: Duration = Duration::from_secs(2);

#[derive(Debug, Subcommand)]
pub enum KeysCommand {
    /// Start (or resume) rotating a tenant's KEK: every DEK is re-wrapped by a resumable job.
    Rotate(RotateArgs),
    /// Show the tenant's active KEK version and its latest rotation.
    Status(TenantArg),
    /// Mark the tenant's running rotation failed (its job keeps failing), so a new one can start.
    Abort(TenantArg),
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
pub struct RotateArgs {
    #[command(flatten)]
    pub tenant: TenantArg,
    /// Wait until the worker has re-wrapped every DEK, printing progress.
    #[arg(long)]
    pub wait: bool,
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

/// The key operations over this configuration's database and KMS. The worker's `keys.rotate`
/// handler uses one too.
pub fn manager(config: &Config, db: &Database) -> KeyManager {
    let kms = wiring::kms::kms(config);
    KeyManager::new(
        wiring::postgres::unit_of_work(db),
        kms.clone(),
        ContentKeys::new(kms),
        Arc::new(SystemClock),
        Arc::new(UuidV7Ids),
    )
}

pub async fn run(config: &Config, command: KeysCommand) -> anyhow::Result<()> {
    let keys = manager(config, &wiring::postgres::database(config)?);
    match command {
        KeysCommand::Rotate(args) => rotate(&keys, &args).await,
        KeysCommand::Status(args) => status(&keys, &args.tenant).await,
        KeysCommand::Abort(args) => abort(&keys, &args.tenant).await,
        KeysCommand::Shred(args) => shred(&keys, &args).await,
    }
}

async fn rotate(keys: &KeyManager, args: &RotateArgs) -> anyhow::Result<()> {
    let org = &args.tenant.tenant;
    let tenant = resolve(keys, org).await?;
    let rotation = keys.start_rotation(tenant, &operator()).await?;
    print_stdout(&render_rotation(&rotation));
    if !args.wait {
        print_stdout(&format!(
            "the worker re-wraps the DEKs; follow it with `rustdrive admin keys status --tenant {org}`\n"
        ));
        return Ok(());
    }
    loop {
        tokio::time::sleep(POLL).await;
        let status = keys.status(tenant).await?;
        let Some(latest) = status.rotation.filter(|r| r.id == rotation.id) else {
            bail!("rotation {} is no longer the tenant's latest", rotation.id);
        };
        print_stdout(&render_rotation(&latest));
        match latest.state {
            RotationState::Running => {}
            RotationState::Completed => return Ok(()),
            RotationState::Failed => bail!("rotation {} failed", latest.id),
        }
    }
}

async fn status(keys: &KeyManager, org: &str) -> anyhow::Result<()> {
    let tenant = resolve(keys, org).await?;
    print_stdout(&render_status(org, &keys.status(tenant).await?));
    Ok(())
}

async fn abort(keys: &KeyManager, org: &str) -> anyhow::Result<()> {
    let tenant = resolve(keys, org).await?;
    match keys.abort_rotation(tenant, &operator()).await {
        Ok(rotation) => {
            print_stdout(&render_rotation(&rotation));
            Ok(())
        }
        Err(err) if err.is(ErrorCode::NotFound) => bail!("tenant {org} has no running rotation"),
        Err(err) => Err(err.into()),
    }
}

async fn shred(keys: &KeyManager, args: &ShredArgs) -> anyhow::Result<()> {
    let org = &args.tenant.tenant;
    let tenant = resolve(keys, org).await?;
    let target = shred_target(args, tenant)?;
    keys.shred(tenant, &operator(), target).await?;
    let what = match target {
        ShredTarget::Blob { version } => format!("the blob behind version {version}"),
        ShredTarget::Tenant { .. } => "every KEK".to_owned(),
    };
    print_stdout(&format!("tenant {org}: shredded {what}\n"));
    Ok(())
}

/// `--all` must be confirmed with the same organization; otherwise `--version-id` is needed.
fn shred_target(args: &ShredArgs, tenant: TenantId) -> anyhow::Result<ShredTarget> {
    if args.all {
        if args.confirm.as_deref() != Some(args.tenant.tenant.as_str()) {
            bail!("--confirm must repeat the organization given to --tenant");
        }
        return Ok(ShredTarget::Tenant { confirm: tenant });
    }
    let version = args
        .version_id
        .as_deref()
        .ok_or_else(|| anyhow!("give --version-id, or --all with --confirm"))?;
    let version: VersionId = version
        .parse()
        .with_context(|| format!("--version-id `{version}` is not a UUID"))?;
    Ok(ShredTarget::Blob { version })
}

async fn resolve(keys: &KeyManager, org: &str) -> anyhow::Result<TenantId> {
    match keys.tenant_of(&OrgId::new(org)).await {
        Ok(tenant) => Ok(tenant),
        Err(err) if err.is(ErrorCode::NotFound) => bail!("no tenant for organization `{org}`"),
        Err(err) => Err(err.into()),
    }
}

/// `rustdrive admin keys status` output, as documented in `docs/keys.md`.
fn render_status(org: &str, status: &KeyStatus) -> String {
    let mut out = format!(
        "tenant {org}: active KEK v{}, cipher {}\n",
        status.active_version.0,
        status.cipher.as_str()
    );
    match &status.rotation {
        Some(rotation) => out.push_str(&render_rotation(rotation)),
        None => out.push_str("no rotation yet\n"),
    }
    out
}

fn render_rotation(rotation: &KeyRotation) -> String {
    let mut out = format!(
        "rotation {}: v{} -> v{}, {}, {} DEKs re-wrapped\n",
        rotation.id,
        rotation.from.0,
        rotation.to.0,
        rotation.state.as_str(),
        rotation.rewrapped
    );
    if let Some(error) = &rotation.error {
        let _ = writeln!(out, "error: {error}");
    }
    out
}

#[allow(clippy::print_stdout, reason = "the commands print their report")]
fn print_stdout(text: &str) {
    print!("{text}");
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{Cipher, KekVersion};
    use uuid::Uuid;

    use super::*;

    const RUNNING: &str = "\
tenant org-acme: active KEK v2, cipher xchacha20poly1305
rotation 00000000-0000-0000-0000-000000000007: v1 -> v2, running, 1200 DEKs re-wrapped
";

    const FAILED: &str = "\
rotation 00000000-0000-0000-0000-000000000007: v1 -> v2, failed, 3 DEKs re-wrapped
error: the tenant's KEKs were shredded
";

    fn rotation(state: RotationState, rewrapped: u64) -> KeyRotation {
        KeyRotation {
            id: Uuid::from_u128(7),
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            from: KekVersion(1),
            to: KekVersion(2),
            state,
            resume_after: None,
            rewrapped,
            started_by: operator(),
            started_at: time::OffsetDateTime::UNIX_EPOCH,
            finished_at: None,
            error: None,
        }
    }

    fn shred_args(version_id: Option<&str>, all: bool, confirm: Option<&str>) -> ShredArgs {
        ShredArgs {
            tenant: TenantArg {
                tenant: "org-acme".into(),
            },
            version_id: version_id.map(str::to_owned),
            all,
            confirm: confirm.map(str::to_owned),
        }
    }

    #[test]
    fn status_report() {
        let status = KeyStatus {
            active_version: KekVersion(2),
            cipher: Cipher::XChaCha20Poly1305,
            rotation: Some(rotation(RotationState::Running, 1200)),
        };
        assert_eq!(render_status("org-acme", &status), RUNNING);
        let fresh = KeyStatus {
            rotation: None,
            ..status
        };
        assert!(render_status("org-acme", &fresh).ends_with("no rotation yet\n"));
    }

    #[test]
    fn failed_rotation_names_its_error() {
        let mut failed = rotation(RotationState::Failed, 3);
        failed.error = Some("the tenant's KEKs were shredded".into());
        assert_eq!(render_rotation(&failed), FAILED);
    }

    #[test]
    fn the_documented_output_matches() {
        let doc = include_str!("../../../../../docs/keys.md");
        assert!(
            doc.contains(RUNNING),
            "docs/keys.md lacks the status report"
        );
        assert!(
            doc.contains(FAILED),
            "docs/keys.md lacks the failed rotation"
        );
    }

    #[test]
    fn shredding_everything_needs_the_organization_repeated() {
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let wrong = shred_args(None, true, Some("org-other"));
        assert!(shred_target(&wrong, tenant).is_err());
        let right = shred_args(None, true, Some("org-acme"));
        assert_eq!(
            shred_target(&right, tenant).unwrap(),
            ShredTarget::Tenant { confirm: tenant }
        );
    }

    #[test]
    fn shredding_a_blob_needs_a_version_uuid() {
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let err = shred_target(&shred_args(None, false, None), tenant).unwrap_err();
        assert!(err.to_string().contains("--version-id"), "{err}");
        let err = shred_target(&shred_args(Some("v"), false, None), tenant).unwrap_err();
        assert!(err.to_string().contains("not a UUID"), "{err}");
        let id = Uuid::from_u128(9).to_string();
        let target = shred_target(&shred_args(Some(&id), false, None), tenant).unwrap();
        assert_eq!(
            target,
            ShredTarget::Blob {
                version: VersionId::from_uuid(Uuid::from_u128(9))
            }
        );
    }
}
