//! Per-site IPNS keys, the `site.unpublish` job and the `sites.ipns_republish` singleton
//! (W2-SITES-BUILD, tasks 5.4, 5.6 and 5.9; decision C18).
//!
//! Each IPFS site has its own Ed25519 IPNS key: 32 random bytes from [`Kms::random`], sealed
//! under the tenant's active KEK with the associated data (tenant, KEK version, site ID), so a
//! sealed key copied to another site never opens. The key lives in Kubo's keystore as
//! `rd-<site id>` ([`key_name`]); the sealed copy in `sites` lets any Kubo serve the name again.
//!
//! - `site.unpublish` (payload `{"site"}`, queued by the unpublish use case) points the name at
//!   the empty directory with a one-hour lifetime, unpins the site root unless another
//!   published IPFS site has the same root, and removes the key from Kubo. The old record may
//!   still resolve until it expires; nothing can delete it from the DHT.
//! - `sites.ipns_republish` (every 12 hours) republishes every published IPFS site's record
//!   with `ipfs.ipns_lifetime_hours`, re-importing the keys Kubo lacks (a replaced node). It
//!   reads the site again after each publish: a site unpublished meanwhile is retired again
//!   (so the empty-directory record and the key removal win), and a site published with a new
//!   root meanwhile gets that root.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{Cid, KekVersion, Site, SiteId, SiteState, SiteTarget, TenantId};
use uuid::Uuid;

use super::build::SiteJobPorts;
use crate::content::{ContentKeys, cipher_kind, crypto_err};
use crate::error::{AppError, ErrorCode};
use crate::jobs::{JobError, JobHandler, SingletonTask};
use crate::ports::job_queue::Job;
use crate::ports::kms::KeyMaterial;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{IpfsPort, Kms, TenantRepo};
use crate::uow::UnitOfWork;

/// The job kind that unpublishes an IPFS site (empty directory, unpin, key removal).
pub const UNPUBLISH_KIND: &str = "site.unpublish";
/// The singleton that republishes every published IPFS site's IPNS record.
pub const REPUBLISH_NAME: &str = "sites.ipns_republish";
/// How often the singleton runs: well inside the 48-hour record lifetime.
pub const REPUBLISH_INTERVAL: Duration = Duration::from_hours(12);
/// Lifetime of the record that points an unpublished site's name at the empty directory.
pub const UNPUBLISHED_LIFETIME: Duration = Duration::from_hours(1);
/// Bytes of an Ed25519 private key (the seed Kubo imports).
pub const KEY_BYTES: usize = 32;
/// Sites read per page by the singleton and the root-in-use check.
const PAGE: u32 = 200;
/// Associated-data label of a sealed IPNS key.
const SEAL_CONTEXT_LABEL: &[u8] = b"rustdrive/v1/ipns-key/";

/// The name of `site`'s key in Kubo's keystore.
pub fn key_name(site: SiteId) -> String {
    format!("rd-{site}")
}

/// A new IPNS key from the KMS's random source.
pub async fn generate_key(kms: &dyn Kms) -> Result<KeyMaterial, AppError> {
    kms.random(KEY_BYTES).await
}

/// `key` of `site` sealed with `tenant`'s active KEK, with that KEK's version.
pub async fn seal_key(
    keys: &ContentKeys,
    tenants: &mut dyn TenantRepo,
    (tenant, site): (TenantId, SiteId),
    key: &KeyMaterial,
) -> Result<(Vec<u8>, KekVersion), AppError> {
    let row = tenants.get(tenant).await?.ok_or_else(AppError::not_found)?;
    let active = tenants
        .active_kek(tenant)
        .await?
        .ok_or_else(|| AppError::internal("the tenant has no active KEK"))?;
    let kek = keys.kek(&active).await?;
    let context = seal_context(tenant, active.version, site);
    let sealed = kek
        .seal(cipher_kind(row.cipher), key.expose(), &context)
        .map_err(crypto_err)?;
    Ok((sealed, active.version))
}

/// The IPNS key sealed in `site`. A site without one is `internal`; a shredded KEK is
/// `content_destroyed`; a key sealed for another site is `integrity`.
pub async fn open_key(
    keys: &ContentKeys,
    tenants: &mut dyn TenantRepo,
    site: &Site,
) -> Result<KeyMaterial, AppError> {
    let (Some(sealed), Some(version)) = (&site.sealed_ipns_key, site.ipns_kek_version) else {
        return Err(AppError::internal("the site has no IPNS key"));
    };
    let row = tenants
        .kek(site.tenant, version)
        .await?
        .ok_or_else(|| AppError::internal(format!("KEK {version} of a tenant is missing")))?;
    let kek = keys.kek(&row).await?;
    let plain = kek
        .open(sealed, &seal_context(site.tenant, version, site.id))
        .map_err(crypto_err)?;
    Ok(KeyMaterial::new(plain.to_vec()))
}

fn seal_context(tenant: TenantId, version: KekVersion, site: SiteId) -> Vec<u8> {
    [
        SEAL_CONTEXT_LABEL,
        tenant.as_uuid().as_bytes(),
        &version.0.to_be_bytes(),
        site.as_uuid().as_bytes(),
    ]
    .concat()
}

/// Whether a published IPFS site other than `except` has `root` as its root: the Kubo pin is
/// per CID, so it stays while one does.
pub async fn root_in_use(
    uow: &dyn UnitOfWork,
    root: &Cid,
    except: SiteId,
) -> Result<bool, AppError> {
    let mut tx = uow.begin().await?;
    let mut after = None;
    loop {
        let page = tx.sites().published_ipfs(after, PAGE).await?;
        let found = page
            .iter()
            .any(|s| s.id != except && s.ipfs_root_cid.as_ref() == Some(root));
        if found || page.len() < PAGE as usize {
            tx.rollback().await?;
            return Ok(found);
        }
        after = page.last().map(|s| s.id);
    }
}

/// Points an unpublished IPFS site's name at the empty directory, unpins its root unless
/// another site uses it, and removes its key from Kubo. Every step is idempotent. A site whose
/// KEK was shredded cannot sign a new record: its old one expires instead.
pub async fn retire(
    ports: &SiteJobPorts,
    ipfs: &dyn IpfsPort,
    site: &Site,
) -> Result<(), AppError> {
    let name = key_name(site.id);
    if let Some(key) = retirable_key(ports, site).await? {
        ipfs.import_key(&name, &key).await?;
        let empty = ipfs.add_directory(Vec::new()).await?;
        ipfs.name_publish(&name, &empty, UNPUBLISHED_LIFETIME)
            .await?;
    }
    if let Some(root) = &site.ipfs_root_cid
        && !root_in_use(&*ports.uow, root, site.id).await?
    {
        ipfs.unpin(root).await?;
    }
    ipfs.remove_key(&name).await
}

/// The key that can still sign the empty-directory record, if any.
async fn retirable_key(ports: &SiteJobPorts, site: &Site) -> Result<Option<KeyMaterial>, AppError> {
    if site.sealed_ipns_key.is_none() {
        return Ok(None);
    }
    match ports.open_key(site).await {
        Ok(key) => Ok(Some(key)),
        Err(e) if e.code() == ErrorCode::ContentDestroyed => Ok(None),
        Err(e) => Err(e),
    }
}

/// The `site.unpublish` handler.
#[derive(Debug)]
pub struct UnpublishJob {
    ports: Arc<SiteJobPorts>,
}

impl UnpublishJob {
    pub fn new(ports: Arc<SiteJobPorts>) -> Self {
        Self { ports }
    }

    async fn unpublish(&self, tenant: TenantId, id: SiteId) -> Result<(), AppError> {
        let Some(site) = self.ports.load(tenant, id).await? else {
            return Ok(());
        };
        if site.state != SiteState::Unpublished || site.target != SiteTarget::Ipfs {
            return Ok(());
        }
        let ipfs = self.ports.publishing.ipfs()?.clone();
        retire(&self.ports, &*ipfs, &site).await
    }
}

#[async_trait]
impl JobHandler for UnpublishJob {
    fn kind(&self) -> &str {
        UNPUBLISH_KIND
    }

    async fn run(&self, job: &Job) -> Result<(), JobError> {
        let id = job.payload["site"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or_else(|| JobError::permanent("the payload names no site"))?;
        Ok(self.unpublish(job.tenant, SiteId::from_uuid(id)).await?)
    }
}

/// What one republish pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RepublishReport {
    pub republished: u32,
    /// Keys Kubo lacked and got back from their sealed copy.
    pub reimported: u32,
    pub failed: u32,
}

/// The `sites.ipns_republish` singleton.
#[derive(Debug)]
pub struct IpnsRepublish {
    ports: Arc<SiteJobPorts>,
}

impl IpnsRepublish {
    pub fn new(ports: Arc<SiteJobPorts>) -> Self {
        Self { ports }
    }

    /// Republishes every published IPFS site. Without IPFS (`ipfs.mode = off`) there is
    /// nothing to do; an unreachable node stops the pass (the next tick tries again); any other
    /// failure is counted and the pass goes on with the next site.
    pub async fn republish_all(&self) -> Result<RepublishReport, AppError> {
        let mut report = RepublishReport::default();
        let Some(ipfs) = self.ports.publishing.ipfs.clone() else {
            return Ok(report);
        };
        let present: BTreeSet<String> = ipfs
            .list_keys()
            .await?
            .into_iter()
            .map(|k| k.name)
            .collect();
        let mut after = None;
        loop {
            let page = self.page(after).await?;
            for site in &page {
                match self.republish(&*ipfs, &present, site).await {
                    Ok(reimported) => {
                        report.republished += 1;
                        report.reimported += u32::from(reimported);
                    }
                    Err(e) if e.code() == ErrorCode::Unavailable => return Err(e),
                    Err(_) => report.failed += 1,
                }
            }
            if page.len() < PAGE as usize {
                return Ok(report);
            }
            after = page.last().map(|s| s.id);
        }
    }

    async fn page(&self, after: Option<SiteId>) -> Result<Vec<Site>, AppError> {
        let mut tx = self.ports.uow.begin().await?;
        let page = tx.sites().published_ipfs(after, PAGE).await?;
        tx.rollback().await?;
        Ok(page)
    }

    /// Republishes `site`; answers whether its key had to be imported first.
    async fn republish(
        &self,
        ipfs: &dyn IpfsPort,
        present: &BTreeSet<String>,
        site: &Site,
    ) -> Result<bool, AppError> {
        let root = site
            .ipfs_root_cid
            .as_ref()
            .ok_or_else(|| AppError::internal("a published IPFS site has no root"))?;
        let name = key_name(site.id);
        let missing = !present.contains(&name);
        if missing {
            let key = self.ports.open_key(site).await?;
            ipfs.import_key(&name, &key).await?;
        }
        let lifetime = self.ports.settings.ipns_lifetime;
        ipfs.name_publish(&name, root, lifetime).await?;
        self.recheck(ipfs, site).await?;
        Ok(missing)
    }

    /// Reads `site` again after its record was republished from a page read earlier: an
    /// unpublish or a republish may have finished in between, and this record must not
    /// outlive it.
    async fn recheck(&self, ipfs: &dyn IpfsPort, site: &Site) -> Result<(), AppError> {
        let Some(now) = self.ports.load(site.tenant, site.id).await? else {
            return Ok(());
        };
        match (now.state, &now.ipfs_root_cid) {
            (SiteState::Unpublished, _) => retire(&self.ports, ipfs, &now).await,
            (SiteState::Published, Some(root)) if now.ipfs_root_cid != site.ipfs_root_cid => {
                let lifetime = self.ports.settings.ipns_lifetime;
                ipfs.name_publish(&key_name(site.id), root, lifetime)
                    .await
                    .map(drop)
            }
            _ => Ok(()),
        }
    }
}

#[async_trait]
impl SingletonTask for IpnsRepublish {
    fn name(&self) -> &str {
        REPUBLISH_NAME
    }

    fn interval(&self) -> Duration {
        REPUBLISH_INTERVAL
    }

    async fn tick(&self, _guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        let report = self.republish_all().await?;
        if report.failed > 0 {
            let detail = format!(
                "{} published IPFS sites could not be republished",
                report.failed
            );
            return Err(AppError::new(ErrorCode::Internal, detail));
        }
        Ok(())
    }
}
