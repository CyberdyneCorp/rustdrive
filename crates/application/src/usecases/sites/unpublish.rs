//! Unpublish for every target (W2-SITES-CORE, tasks 5.6 and 5.7; decisions C16, C18 and C19).
//!
//! Unpublishing needs what publishing needs: `rustdrive:write`, `drive.site.publish` and
//! `Manage` access to the folder. The folder's live site becomes `unpublished` at once, which
//! frees its slug and writes an audited `site.unpublished` on the folder. What that means
//! depends on the target, and the answer says so:
//!
//! - Rustdrive: the `sites` role stops serving it within its lookup cache (60 s at most).
//! - IPFS: a `site.unpublish` job points the IPNS name at an empty directory, unpins the site
//!   and removes its key; the old record may still resolve until it expires.
//! - Arweave: only Rustdrive's record goes; the content stays on the network for good. A site
//!   still `building` keeps its credit reservation: its `site.build` job finds the site
//!   unpublished and refunds it, or settles it when the upload was already submitted (see
//!   [`super::publish::build_job`]).

use rustdrive_domain::shard::RoutingKeyKind;
use rustdrive_domain::{
    Access, EventKind, JobId, NewEvent, Node, NodeId, Permission, Scope, Site, SiteState,
    SiteTarget, Timestamp,
};
use serde_json::json;

use super::ipns;
use super::list::{SiteView, view};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::job_queue::NewJob;
use crate::usecases::{Services, access};

const OPERATION: &str = "site.unpublish";

/// An unpublished site and what unpublishing means for its target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unpublished {
    pub site: SiteView,
    pub notice: &'static str,
}

/// What unpublishing a site of `target` does.
pub fn unpublish_notice(target: SiteTarget) -> &'static str {
    match target {
        SiteTarget::Rustdrive => "The site stops being served within 60 seconds.",
        SiteTarget::Ipfs => {
            "The IPNS name now points at an empty directory and the site is unpinned; the old \
             record may still resolve until it expires, and copies others fetched remain."
        }
        SiteTarget::Arweave => {
            "Only Rustdrive's record of the site was removed: the content remains permanently \
             available on Arweave."
        }
    }
}

/// Unpublishes `folder`'s live site; 404 when it has none.
pub async fn unpublish_site(
    s: &Services,
    ctx: &RequestContext,
    folder: NodeId,
) -> Result<Unpublished, AppError> {
    ctx.require_scope(Scope::Write)?;
    let operation = Some(OPERATION);
    access::require_permission_for(s, ctx, Permission::PublishSite, operation).await?;
    access::authorize_node_for(s, ctx, folder, Access::Manage, operation).await?;
    let now = s.clock.now();
    let mut tx = s.uow.begin().await?;
    let node = tx.tree().get(ctx.tenant, folder).await?;
    let node = node.ok_or_else(AppError::not_found)?;
    let site = tx.sites().live_for_folder(ctx.tenant, folder).await?;
    let mut site = site.ok_or_else(AppError::not_found)?;
    site.state = SiteState::Unpublished;
    site.unpublished_at = Some(now);
    if !tx.sites().update(&site).await? {
        return Err(AppError::not_found());
    }
    if site.target == SiteTarget::Ipfs {
        let job = unpublish_job(JobId::from_uuid(s.ids.next()), &site, now);
        tx.jobs().enqueue(&job).await?;
    }
    let view = view(tx.as_mut(), &s.settings.sites, site).await?;
    tx.events()
        .append(&unpublished_event(ctx, &node, &view))
        .await?;
    tx.commit().await?;
    // The slug is free again across shards (phase 8, T7).
    let slug = view.site.slug.as_str();
    s.routes
        .release(RoutingKeyKind::SiteSlug, slug, ctx.tenant)
        .await;
    Ok(Unpublished {
        notice: unpublish_notice(view.site.target),
        site: view,
    })
}

/// The `site.unpublish` job of an IPFS site: payload `{"site"}`.
pub fn unpublish_job(id: JobId, site: &Site, now: Timestamp) -> NewJob {
    NewJob {
        id,
        tenant: site.tenant,
        kind: ipns::UNPUBLISH_KIND.to_owned(),
        payload: json!({ "site": site.id.to_string() }),
        run_at: now,
        max_attempts: u32::MAX,
        dedup_key: Some(site.id.to_string()),
    }
}

fn unpublished_event(ctx: &RequestContext, folder: &Node, view: &SiteView) -> NewEvent {
    let site = &view.site;
    NewEvent::new(
        ctx.tenant,
        EventKind::SiteUnpublished,
        Some(ctx.subject.clone()),
    )
    .node(folder)
    .field("siteId", site.id.to_string())
    .field("snapshotId", site.current_snapshot.map(|s| s.to_string()))
    .field("slug", site.slug.as_str())
    .field("target", site.target.as_str())
    .field("fileCount", view.file_count)
    .field("url", view.url.as_str())
    .audited()
}
