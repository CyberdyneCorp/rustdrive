//! The publish preview and the confirmed publish (W2-SITES-CORE, tasks 5.2, 5.7 and 5.10;
//! decisions C8, C12, C15 and C17 to C19).
//!
//! Publishing is the one way plaintext leaves Rustdrive. It needs `rustdrive:write`,
//! `drive.site.publish` and `Manage` access to the folder (404 when the caller cannot read it,
//! 403 when it can but lacks either). A request without a confirmation token answers a
//! preview (file count, size, skipped files, target, URL, the public notice and, for Arweave,
//! the cost) with a token bound to the caller, the folder, the request and those figures, and
//! changes nothing. The confirming request walks the folder again: a folder that changed
//! since the preview no longer matches the token (409 `confirmation_invalid`). It then, in one
//! transaction, redeems the token, writes the immutable snapshot, inserts or updates the
//! folder's site and writes an audited `site.published` on the folder. The Rustdrive target is
//! published at once; IPFS and Arweave sites stay `building` and get a `site.build` job, and an
//! Arweave publish reserves its estimate from the tenant's credits (402 when they fall short).
//!
//! Republishing a folder's live site takes a new snapshot; it keeps the site's target (409
//! otherwise: unpublish first) and its IPNS key and name, and may change the slug and options.
//!
//! With a catalog (phase 8, T7) the catalog is the slug's uniqueness authority across shards:
//! a slug another tenant holds there is `slug_taken` already in the preview, the confirmed
//! publish reserves it before its transaction, and a republish under a new slug releases the
//! old one.

use std::fmt;
use std::sync::Arc;

use rustdrive_domain::shard::RoutingKeyKind;
use rustdrive_domain::{
    Access, ConfirmationAction, CreditRef, CreditRefKind, EventKind, JobId, NewEvent, Node, NodeId,
    Permission, Scope, Site, SiteId, SiteSlug, SiteSnapshot, SiteState, SiteTarget, SnapshotId,
    TenantId, Timestamp, Winston,
};
use serde_json::{Value, json};

use super::build;
use super::list::{SiteView, site_url, view};
use super::snapshot::{SnapshotLimits, SnapshotPlan, plan_snapshot};
use crate::confirmations::{ConfirmRequest, Confirmations, IssuedToken};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::ArweavePort;
use crate::ports::job_queue::NewJob;
use crate::publishing::Publishing;
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// The operation named in denials and the confirmation action.
const OPERATION: &str = "site.publish";
/// Longest `Content-Security-Policy` a site may set.
const MAX_CSP_BYTES: usize = 4096;
/// Longest ArNS name (ArNS allows 1 to 51 characters).
const MAX_ARNS_CHARS: usize = 51;

/// The `sites` configuration section, as the publish use cases need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteSettings {
    /// `sites.domain`: Rustdrive sites are served at `<slug>.<domain>`. Without it this node
    /// cannot publish to the Rustdrive target (503).
    pub domain: Option<String>,
    /// `sites.max_files`: most files of an IPFS or Arweave snapshot.
    pub max_files: u32,
    /// `sites.max_total_bytes`: most bytes of an IPFS or Arweave snapshot.
    pub max_total_bytes: u64,
    /// `sites.reserved_slugs`, on top of [`SiteSlug::RESERVED`].
    pub reserved_slugs: Vec<String>,
    /// `arweave.price_margin_percent`: added to the gateway's price for the estimate.
    pub price_margin_percent: u32,
}

impl Default for SiteSettings {
    fn default() -> Self {
        Self {
            domain: None,
            max_files: 10_000,
            max_total_bytes: 1024 * 1024 * 1024,
            reserved_slugs: Vec::new(),
            price_margin_percent: 10,
        }
    }
}

impl SiteSettings {
    fn limits(&self, target: SiteTarget) -> SnapshotLimits {
        SnapshotLimits::for_target(target, self.max_files, self.max_total_bytes)
    }
}

/// A publish request: a preview without `confirmation_token`, the publish with it.
#[derive(Clone)]
pub struct PublishSite {
    pub folder: NodeId,
    pub target: SiteTarget,
    pub slug: String,
    /// IPFS target only.
    pub custom_domain: Option<String>,
    pub spa_fallback: bool,
    /// Rustdrive target only.
    pub listings: bool,
    /// Rustdrive target only.
    pub csp: Option<String>,
    /// Arweave target only: recorded, never registered (decision C19).
    pub arns_name: Option<String>,
    pub confirmation_token: Option<String>,
}

impl fmt::Debug for PublishSite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PublishSite")
            .field("folder", &self.folder)
            .field("target", &self.target)
            .field("slug", &self.slug)
            .field("confirmed", &self.confirmation_token.is_some())
            .finish_non_exhaustive()
    }
}

/// What a confirmed publish would release, and the token that confirms it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitePreview {
    pub target: SiteTarget,
    pub slug: SiteSlug,
    /// See [`site_url`]; empty while unknown.
    pub url: String,
    pub file_count: u32,
    pub total_bytes: u64,
    pub skipped: u32,
    /// Arweave target: the estimate reserved on confirmation.
    pub cost: Option<Winston>,
    /// The files become public in plaintext (and permanent on Arweave).
    pub notice: String,
    pub token: IssuedToken,
}

impl SitePreview {
    /// The content can never be removed (Arweave).
    pub fn permanent(&self) -> bool {
        self.target.is_permanent()
    }
}

/// The answer of [`publish_site`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishOutcome {
    /// Nothing was published.
    Preview(SitePreview),
    /// The site with its new snapshot: `published` (Rustdrive) or `building`.
    Published(Box<SiteView>),
}

/// Previews or, with the preview's token, publishes `cmd.folder` (see the module docs).
pub async fn publish_site(
    s: &Services,
    publishing: &Publishing,
    ctx: &RequestContext,
    cmd: PublishSite,
) -> Result<PublishOutcome, AppError> {
    ctx.require_scope(Scope::Write)?;
    let operation = Some(OPERATION);
    access::require_permission_for(s, ctx, Permission::PublishSite, operation).await?;
    access::authorize_node_for(s, ctx, cmd.folder, Access::Manage, operation).await?;
    let options = Options::parse(&cmd, &s.settings.sites)?;
    let pricer = target_ready(publishing, options.target, &s.settings.sites)?;
    let request = Request {
        s,
        ctx,
        options: &options,
        pricer: pricer.as_ref(),
    };
    match cmd.confirmation_token {
        None => preview(&request, publishing.confirmations, cmd.folder)
            .await
            .map(PublishOutcome::Preview),
        Some(token) => confirm(&request, cmd.folder, &token)
            .await
            .map(|view| PublishOutcome::Published(Box::new(view))),
    }
}

/// The parts of a publish request every step needs.
struct Request<'a> {
    s: &'a Services,
    ctx: &'a RequestContext,
    options: &'a Options,
    /// The Arweave port, for the Arweave target's estimate.
    pricer: Option<&'a Arc<dyn ArweavePort>>,
}

impl Request<'_> {
    /// The folder's snapshot plan, walked in `tx`.
    async fn plan(&self, tx: &mut dyn Tx, folder: &Node) -> Result<SnapshotPlan, AppError> {
        let limits = self.s.settings.sites.limits(self.options.target);
        plan_snapshot(tx, folder, limits).await
    }

    /// The Arweave target's estimate for `plan`. It asks the gateway, so it never runs inside
    /// a transaction: no pooled connection is held across the network call.
    async fn cost(&self, plan: &SnapshotPlan) -> Result<Option<Winston>, AppError> {
        let Some(arweave) = self.pricer else {
            return Ok(None);
        };
        let price = arweave.price(plan.total_bytes).await?;
        let margin = self.s.settings.sites.price_margin_percent;
        Ok(Some(price.with_margin(margin)))
    }

    /// The estimate a confirmation binds, priced before its transaction begins from a walk in
    /// a read-only transaction of its own. The confirming walk sees any change since: its file
    /// count and total bytes no longer match the token.
    async fn confirm_cost(&self, folder: NodeId) -> Result<Option<Winston>, AppError> {
        if self.pricer.is_none() {
            return Ok(None);
        }
        let mut tx = self.s.uow.begin().await?;
        let folder = live_folder(tx.as_mut(), self.ctx.tenant, folder).await?;
        let plan = self.plan(tx.as_mut(), &folder).await?;
        tx.rollback().await?;
        self.cost(&plan).await
    }
}

async fn preview(
    r: &Request<'_>,
    confirmations: Confirmations,
    folder: NodeId,
) -> Result<SitePreview, AppError> {
    let slug = r.options.slug.as_str();
    r.s.routes
        .require_free(RoutingKeyKind::SiteSlug, slug, r.ctx.tenant)
        .await?;
    let mut tx = r.s.uow.begin().await?;
    let folder = live_folder(tx.as_mut(), r.ctx.tenant, folder).await?;
    let existing = check_site(tx.as_mut(), &folder, r.options).await?;
    let plan = r.plan(tx.as_mut(), &folder).await?;
    tx.rollback().await?;
    let cost = r.cost(&plan).await?;
    let params = r.options.params(&plan, cost);
    let confirm = confirm_request(folder.id, &params);
    let token = confirmations.issue(r.s, r.ctx, &confirm).await?;
    let id = existing
        .as_ref()
        .map_or(SiteId::from_uuid(uuid::Uuid::nil()), |e| e.id);
    let at = (None, r.s.clock.now());
    let provisional = r.options.site((r.ctx, &folder), existing.as_ref(), id, at);
    let url = site_url(&provisional, &r.s.settings.sites);
    Ok(SitePreview {
        target: r.options.target,
        slug: r.options.slug.clone(),
        notice: publish_notice(r.options.target, plan.file_count(), &url),
        url,
        file_count: plan.file_count(),
        total_bytes: plan.total_bytes,
        skipped: plan.skipped,
        cost,
        token,
    })
}

/// The confirmed publish, with the slug reserved in the catalog around its transaction; a
/// republish under a new slug releases the old one afterwards.
async fn confirm(r: &Request<'_>, folder: NodeId, token: &str) -> Result<SiteView, AppError> {
    let (s, ctx) = (r.s, r.ctx);
    let cost = r.confirm_cost(folder).await?;
    let slug = &r.options.slug;
    let kind = RoutingKeyKind::SiteSlug;
    let publish = commit_publish(r, folder, token, cost);
    let (view, previous) = s
        .routes
        .reserved(kind, slug.as_str(), ctx.tenant, publish)
        .await?;
    if let Some(old) = previous.filter(|old| old != slug) {
        s.routes.release(kind, old.as_str(), ctx.tenant).await;
    }
    Ok(view)
}

/// The publish transaction; answers the site and the slug it had before, if it was live.
async fn commit_publish(
    r: &Request<'_>,
    folder: NodeId,
    token: &str,
    cost: Option<Winston>,
) -> Result<(SiteView, Option<SiteSlug>), AppError> {
    let (s, ctx) = (r.s, r.ctx);
    let now = s.clock.now();
    let mut tx = s.uow.begin().await?;
    let folder = live_folder(tx.as_mut(), ctx.tenant, folder).await?;
    let plan = r.plan(tx.as_mut(), &folder).await?;
    let params = r.options.params(&plan, cost);
    Confirmations::redeem(
        tx.as_mut(),
        ctx,
        now,
        token,
        &confirm_request(folder.id, &params),
    )
    .await?;
    let existing = check_site(tx.as_mut(), &folder, r.options).await?;
    let previous = existing.as_ref().map(|e| e.slug.clone());
    let snapshot = SiteSnapshot {
        id: SnapshotId::from_uuid(s.ids.next()),
        tenant: ctx.tenant,
        site: existing
            .as_ref()
            .map_or_else(|| SiteId::from_uuid(s.ids.next()), |e| e.id),
        file_count: plan.file_count(),
        total_bytes: plan.total_bytes,
        created_by: ctx.subject.clone(),
        created_at: now,
    };
    let at = (Some(snapshot.id), now);
    let site = r
        .options
        .site((ctx, &folder), existing.as_ref(), snapshot.site, at);
    // The site first: the snapshot's foreign key needs it, the site's pointer is deferred.
    match existing {
        Some(_) => site_must_exist(tx.sites().update(&site).await?)?,
        None => tx.sites().insert(&site).await?,
    }
    let rows = plan.rows(ctx.tenant, snapshot.id);
    tx.site_snapshots().insert(&snapshot, &rows).await?;
    follow_up(tx.as_mut(), r, &site, cost, now).await?;
    let view = view(tx.as_mut(), &s.settings.sites, site).await?;
    let event = published_event(ctx, &folder, &view, existing.is_some());
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok((view, previous))
}

/// The Arweave reservation and the `site.build` job of the IPFS and Arweave targets.
async fn follow_up(
    tx: &mut dyn Tx,
    r: &Request<'_>,
    site: &Site,
    cost: Option<Winston>,
    now: Timestamp,
) -> Result<(), AppError> {
    let Some(snapshot) = site.current_snapshot else {
        return Err(AppError::internal("a published site has a snapshot"));
    };
    if let Some(cost) = cost {
        let reference = CreditRef {
            kind: CreditRefKind::Site,
            id: snapshot.as_uuid(),
        };
        let actor = Some(&r.ctx.subject);
        tx.credits()
            .reserve(site.tenant, cost, reference, actor, now)
            .await?;
    }
    if site.target != SiteTarget::Rustdrive {
        let job = build_job(JobId::from_uuid(r.s.ids.next()), site, snapshot, now);
        tx.jobs().enqueue(&job).await?;
    }
    Ok(())
}

/// The `site.build` job of `snapshot`: payload `{"site", "snapshot"}`. A job whose snapshot is
/// no longer the site's current one (a republish superseded it), or whose site was
/// unpublished, has nothing to build; for an Arweave site it must still refund the
/// reservation `CreditRef { kind: Site, id: snapshot }` this publish made (decision C12:
/// failure refunds), since neither unpublish nor republish touches it: only the job knows
/// whether it already submitted the upload, which it settles instead.
pub fn build_job(id: JobId, site: &Site, snapshot: SnapshotId, now: Timestamp) -> NewJob {
    NewJob {
        id,
        tenant: site.tenant,
        kind: build::KIND.to_owned(),
        payload: json!({ "site": site.id.to_string(), "snapshot": snapshot.to_string() }),
        run_at: now,
        max_attempts: u32::MAX,
        dedup_key: Some(snapshot.to_string()),
    }
}

fn site_must_exist(updated: bool) -> Result<(), AppError> {
    if updated {
        Ok(())
    } else {
        Err(AppError::conflict(
            "the site changed during the publish; try again",
        ))
    }
}

fn published_event(ctx: &RequestContext, folder: &Node, view: &SiteView, again: bool) -> NewEvent {
    let site = &view.site;
    let snapshot = site.current_snapshot.map(|s| s.to_string());
    NewEvent::new(
        ctx.tenant,
        EventKind::SitePublished,
        Some(ctx.subject.clone()),
    )
    .node(folder)
    .field("siteId", site.id.to_string())
    .field("snapshotId", snapshot)
    .field("slug", site.slug.as_str())
    .field("target", site.target.as_str())
    .field("state", site.state.as_str())
    .field("fileCount", view.file_count)
    .field("url", view.url.as_str())
    .field("republish", again)
    .audited()
}

fn confirm_request(folder: NodeId, params: &Value) -> ConfirmRequest<'_> {
    ConfirmRequest {
        action: ConfirmationAction::SitePublish,
        target: folder.as_uuid(),
        params,
    }
}

/// The target's port or setting, or 503 `unavailable`: the Rustdrive target needs
/// `sites.domain`, IPFS `ipfs.mode` and Arweave `arweave.mode` other than `off`. Answers the
/// Arweave port, which prices the Arweave target.
fn target_ready(
    publishing: &Publishing,
    target: SiteTarget,
    settings: &SiteSettings,
) -> Result<Option<Arc<dyn ArweavePort>>, AppError> {
    match target {
        SiteTarget::Rustdrive if settings.domain.is_none() => Err(AppError::unavailable(
            "the sites domain (sites.domain) is not configured on this installation",
        )),
        SiteTarget::Rustdrive => Ok(None),
        SiteTarget::Ipfs => publishing.ipfs().map(|_| None),
        SiteTarget::Arweave => publishing.arweave().map(|a| Some(a.clone())),
    }
}

/// The folder, live: 404 when gone, 400 for a file, 409 when trashed.
async fn live_folder(tx: &mut dyn Tx, tenant: TenantId, id: NodeId) -> Result<Node, AppError> {
    let node = tx.tree().get(tenant, id).await?;
    let node = node.ok_or_else(AppError::not_found)?;
    node.ensure_live_folder()?;
    Ok(node)
}

/// The folder's live site (locked until `tx` ends), after checking that it keeps its target
/// and that no other live site holds the slug.
async fn check_site(
    tx: &mut dyn Tx,
    folder: &Node,
    options: &Options,
) -> Result<Option<Site>, AppError> {
    let existing = tx.sites().live_for_folder(folder.tenant, folder.id).await?;
    if let Some(site) = &existing
        && site.target != options.target
    {
        return Err(AppError::conflict(format!(
            "the folder is published to {}; unpublish it before publishing to another target",
            site.target.as_str()
        )));
    }
    let holder = tx.sites().by_slug(&options.slug).await?;
    let ours = |h: &Site| {
        existing
            .as_ref()
            .is_some_and(|e| (e.tenant, e.id) == (h.tenant, h.id))
    };
    match holder {
        Some(h) if !ours(&h) => Err(AppError::slug_taken()),
        _ => Ok(existing),
    }
}

/// What the caller must accept before publishing.
fn publish_notice(target: SiteTarget, files: u32, url: &str) -> String {
    let at = if url.is_empty() {
        String::new()
    } else {
        format!(" at {url}")
    };
    let consequence = match target {
        SiteTarget::Rustdrive => "Unpublishing stops serving them within 60 seconds.",
        SiteTarget::Ipfs => {
            "Anyone may fetch and keep copies from IPFS; unpublishing cannot recall them."
        }
        SiteTarget::Arweave => {
            "Arweave stores them permanently: they can never be removed, even after unpublishing."
        }
    };
    format!("The {files} files become public in plaintext, readable by anyone{at}. {consequence}")
}

/// A publish request, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Options {
    target: SiteTarget,
    slug: SiteSlug,
    custom_domain: Option<String>,
    spa_fallback: bool,
    listings: bool,
    csp: Option<String>,
    arns_name: Option<String>,
}

impl Options {
    /// 400 for a malformed or reserved slug, a malformed option, or an option the target does
    /// not take: custom domains are IPFS-only (decision C17), listings and a CSP are for the
    /// Rustdrive target, ArNS names for Arweave (decision C19). A custom domain on the
    /// Rustdrive target is 400 like every other misplaced option rather than C17's 422; the
    /// refinement is recorded in design.md ("Contract refinements").
    fn parse(cmd: &PublishSite, settings: &SiteSettings) -> Result<Self, AppError> {
        let slug = SiteSlug::parse(cmd.slug.clone(), &settings.reserved_slugs)?;
        let target = cmd.target;
        only_for(
            target,
            SiteTarget::Ipfs,
            cmd.custom_domain.is_some(),
            "customDomain",
        )?;
        let rustdrive_only = cmd.listings || cmd.csp.is_some();
        only_for(
            target,
            SiteTarget::Rustdrive,
            rustdrive_only,
            "listings and csp",
        )?;
        only_for(
            target,
            SiteTarget::Arweave,
            cmd.arns_name.is_some(),
            "arnsName",
        )?;
        if let Some(domain) = &cmd.custom_domain {
            check_domain(domain)?;
        }
        if let Some(csp) = &cmd.csp {
            check_csp(csp)?;
        }
        if let Some(name) = &cmd.arns_name {
            check_arns_name(name)?;
        }
        Ok(Self {
            target,
            slug,
            custom_domain: cmd.custom_domain.clone(),
            spa_fallback: cmd.spa_fallback,
            listings: cmd.listings,
            csp: cmd.csp.clone(),
            arns_name: cmd.arns_name.clone(),
        })
    }

    /// The parameters a token binds: the request and the previewed figures.
    fn params(&self, plan: &SnapshotPlan, cost: Option<Winston>) -> Value {
        json!({
            "target": self.target.as_str(),
            "slug": self.slug.as_str(),
            "customDomain": self.custom_domain,
            "spaFallback": self.spa_fallback,
            "listings": self.listings,
            "csp": self.csp,
            "arnsName": self.arns_name,
            "fileCount": plan.file_count(),
            "totalBytes": plan.total_bytes,
            "cost": cost.map(|c| c.to_string()),
        })
    }

    /// The site these options publish at `now`: `existing` with them applied (keeping its ID
    /// and what its builds recorded), or a new site `id`. `snapshot` is the new current
    /// snapshot; `None` for a preview.
    fn site(
        &self,
        (ctx, folder): (&RequestContext, &Node),
        existing: Option<&Site>,
        id: SiteId,
        (snapshot, now): (Option<SnapshotId>, Timestamp),
    ) -> Site {
        let state = match self.target {
            SiteTarget::Rustdrive => SiteState::Published,
            SiteTarget::Ipfs | SiteTarget::Arweave => SiteState::Building,
        };
        let fresh = Site {
            id,
            tenant: ctx.tenant,
            folder: folder.id,
            slug: self.slug.clone(),
            target: self.target,
            state,
            current_snapshot: snapshot,
            spa_fallback: self.spa_fallback,
            listings: self.listings,
            csp: self.csp.clone(),
            custom_domain: self.custom_domain.clone(),
            sealed_ipns_key: None,
            ipns_kek_version: None,
            ipns_name: None,
            ipfs_root_cid: None,
            arweave_manifest_id: None,
            arns_name: self.arns_name.clone(),
            published_by: ctx.subject.clone(),
            published_at: now,
            unpublished_at: None,
        };
        match existing {
            Some(old) => Site {
                sealed_ipns_key: old.sealed_ipns_key.clone(),
                ipns_kek_version: old.ipns_kek_version,
                ipns_name: old.ipns_name.clone(),
                ipfs_root_cid: old.ipfs_root_cid.clone(),
                arweave_manifest_id: old.arweave_manifest_id.clone(),
                ..fresh
            },
            None => fresh,
        }
    }
}

fn only_for(
    target: SiteTarget,
    allowed: SiteTarget,
    present: bool,
    what: &str,
) -> Result<(), AppError> {
    if present && target != allowed {
        return Err(AppError::invalid(format!(
            "{what}: only for the {} target",
            allowed.as_str()
        )));
    }
    Ok(())
}

/// A lower-case DNS name of two or more labels, as `sites.domain`.
fn check_domain(domain: &str) -> Result<(), AppError> {
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    let ok = domain.len() <= 253 && domain.split('.').count() >= 2 && domain.split('.').all(label);
    if ok {
        Ok(())
    } else {
        Err(AppError::invalid(
            "customDomain must be a lower-case DNS name such as docs.example.com",
        ))
    }
}

/// Visible ASCII and spaces only: the value becomes a response header.
fn check_csp(csp: &str) -> Result<(), AppError> {
    let visible = csp.bytes().all(|b| matches!(b, b' '..=b'~'));
    if csp.trim().is_empty() || csp.len() > MAX_CSP_BYTES || !visible {
        return Err(AppError::invalid(
            "csp must be 1 to 4096 printable ASCII characters",
        ));
    }
    Ok(())
}

/// ArNS names: 1 to 51 characters of `a-z`, `0-9`, `-` and `_`.
fn check_arns_name(name: &str) -> Result<(), AppError> {
    let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_';
    if (1..=MAX_ARNS_CHARS).contains(&name.len()) && name.bytes().all(allowed) {
        return Ok(());
    }
    Err(AppError::invalid(
        "arnsName must be 1 to 51 characters of a-z, 0-9, - and _",
    ))
}

#[cfg(test)]
#[path = "tests/mod.rs"]
mod flow_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_name_the_consequence_of_each_target() {
        let permanent = publish_notice(SiteTarget::Arweave, 3, "");
        assert!(permanent.contains("never be removed"), "{permanent}");
        assert!(permanent.starts_with("The 3 files become public in plaintext"));
        let rustdrive = publish_notice(SiteTarget::Rustdrive, 1, "https://a.sites.localhost");
        assert!(
            rustdrive.contains("at https://a.sites.localhost."),
            "{rustdrive}"
        );
    }

    #[test]
    fn options_are_checked_per_target() {
        assert!(check_domain("docs.example.com").is_ok());
        for bad in [
            "localhost",
            "Docs.example.com",
            "a..b",
            "-a.example",
            "a.example:80",
        ] {
            assert!(check_domain(bad).is_err(), "{bad}");
        }
        assert!(check_csp("default-src 'self'; img-src *").is_ok());
        for bad in ["", "  ", "a\r\nSet-Cookie: x=1", "caf\u{e9}"] {
            assert!(check_csp(bad).is_err(), "{bad:?}");
        }
        assert!(check_csp(&"a".repeat(MAX_CSP_BYTES + 1)).is_err());
        assert!(check_arns_name("my_site-1").is_ok());
        assert!(check_arns_name("My").is_err());
        assert!(check_arns_name(&"a".repeat(52)).is_err());
        assert!(only_for(SiteTarget::Ipfs, SiteTarget::Ipfs, true, "x").is_ok());
        assert!(only_for(SiteTarget::Arweave, SiteTarget::Ipfs, false, "x").is_ok());
        assert!(only_for(SiteTarget::Arweave, SiteTarget::Ipfs, true, "x").is_err());
    }
}
