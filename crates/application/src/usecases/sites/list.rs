//! The sites list and the folder's site (W2-SITES-CORE; decision C23).
//!
//! `GET /v1/sites` needs `rustdrive:read`: a tenant admin sees every site of the tenant, anyone
//! else the sites they published, newest first, unpublished ones included. The folder's site
//! needs read access to the folder (404 without) and is its live site only.

use rustdrive_domain::{Access, NodeId, Role, Scope, Site, SiteTarget};

use super::publish::SiteSettings;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// A site with what its answer shows besides the row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteView {
    pub site: Site,
    /// Files of the current snapshot; 0 before one exists.
    pub file_count: u32,
    /// See [`site_url`].
    pub url: String,
    /// See [`dnslink_record`].
    pub dnslink_record: Option<String>,
}

/// The site's public URL: `https://<slug>.<sites.domain>` for the Rustdrive target;
/// `https://<custom domain>` or `ipns://<name>` for IPFS; `ar://<manifest>` for Arweave. Empty
/// while it is not known yet: before the first IPFS or Arweave build, or on a node without
/// `sites.domain`.
pub fn site_url(site: &Site, settings: &SiteSettings) -> String {
    let url = match site.target {
        SiteTarget::Rustdrive => settings
            .domain
            .as_deref()
            .map(|domain| format!("https://{}", site.slug.host(domain))),
        SiteTarget::Ipfs => match (&site.custom_domain, &site.ipns_name) {
            (Some(domain), _) => Some(format!("https://{domain}")),
            (None, Some(name)) => Some(format!("ipns://{}", name.as_str())),
            (None, None) => None,
        },
        SiteTarget::Arweave => site
            .arweave_manifest_id
            .as_ref()
            .map(|id| format!("ar://{}", id.as_str())),
    };
    url.unwrap_or_default()
}

/// The DNSLink TXT record an IPFS site with a custom domain needs (decision C17), once its
/// IPNS name exists.
pub fn dnslink_record(site: &Site) -> Option<String> {
    let domain = site.custom_domain.as_ref()?;
    let name = site.ipns_name.as_ref()?;
    Some(format!(
        "_dnslink.{domain} TXT \"dnslink=/ipns/{}\"",
        name.as_str()
    ))
}

/// One page of sites, newest first.
pub async fn list_sites(
    s: &Services,
    ctx: &RequestContext,
    page: &PageRequest,
) -> Result<Page<SiteView>, AppError> {
    ctx.require_scope(Scope::Read)?;
    let publisher = (!ctx.roles.contains(&Role::Admin)).then_some(&ctx.subject);
    let mut tx = s.uow.begin().await?;
    let sites = tx.sites().list(ctx.tenant, publisher, page).await?;
    let mut views = Vec::with_capacity(sites.items.len());
    for site in sites.items {
        views.push(view(tx.as_mut(), &s.settings.sites, site).await?);
    }
    tx.rollback().await?;
    Ok(Page {
        items: views,
        next: sites.next,
    })
}

/// The folder's live site; 404 when it has none.
pub async fn get_folder_site(
    s: &Services,
    ctx: &RequestContext,
    folder: NodeId,
) -> Result<SiteView, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_node(s, ctx, folder, Access::Read).await?;
    let mut tx = s.uow.begin().await?;
    let site = tx.sites().live_for_folder(ctx.tenant, folder).await?;
    let site = site.ok_or_else(AppError::not_found)?;
    let view = view(tx.as_mut(), &s.settings.sites, site).await?;
    tx.rollback().await?;
    Ok(view)
}

/// The view of `site`, reading its current snapshot's file count in `tx`.
pub(crate) async fn view(
    tx: &mut dyn Tx,
    settings: &SiteSettings,
    site: Site,
) -> Result<SiteView, AppError> {
    let file_count = match site.current_snapshot {
        Some(id) => tx
            .site_snapshots()
            .get(site.tenant, id)
            .await?
            .map_or(0, |s| s.file_count),
        None => 0,
    };
    Ok(SiteView {
        url: site_url(&site, settings),
        dnslink_record: dnslink_record(&site),
        file_count,
        site,
    })
}
