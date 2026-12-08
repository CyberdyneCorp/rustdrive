//! Publish, unpublish and the sites list over the fakes (tasks 5.2, 5.6, 5.7 and 5.10).

mod list;
mod publish;
mod unpublish;

use rustdrive_domain::{
    DriveRole, Node, Permission, Site, SiteId, SiteSlug, SiteState, SiteTarget, SubjectId,
};
use uuid::Uuid;

use crate::context::RequestContext;
use crate::error::AppError;
use crate::fakes::FakeWorld;
use crate::ports::Clock;
use crate::uow::UnitOfWork;
use crate::usecases::sites::list::SiteView;
use crate::usecases::sites::publish::{PublishOutcome, PublishSite, SitePreview, publish_site};
use crate::usecases::tree::{CreateFolder, create_folder};
use crate::usecases::upload::Uploaded;
use crate::usecases::upload::testing::{provision_keys, upload_bytes};

pub(super) const DOMAIN: &str = "sites.localhost";

pub(super) struct Setup {
    pub world: FakeWorld,
    /// `Site` in alice's drive, with `index.html` and `about.html`.
    pub folder: Node,
}

/// alice holds `drive.site.publish` and owns folder `Site` with two files; the installation
/// serves Rustdrive sites on `sites.localhost`.
pub(super) async fn setup() -> Setup {
    let mut world = FakeWorld::new();
    world.services.settings.sites.domain = Some(DOMAIN.into());
    let (_, root) = world.personal_drive("alice").await;
    let folder = create_folder(
        &world.services,
        &world.ctx("alice"),
        CreateFolder {
            parent: root.id,
            name: "Site".into(),
        },
    )
    .await
    .unwrap();
    seed(&world, &folder, "index.html", b"<h1>hi</h1>").await;
    seed(&world, &folder, "about.html", b"about").await;
    Setup { world, folder }
}

/// Uploads `data` as alice's file `name` in `parent`.
pub(super) async fn seed(world: &FakeWorld, parent: &Node, name: &str, data: &[u8]) -> Uploaded {
    provision_keys(world).await;
    upload_bytes(world, &world.ctx("alice"), parent.id, name, data).await
}

/// `subject` as a member holding `drive.site.publish`.
pub(super) fn publisher(world: &FakeWorld, subject: &str) -> RequestContext {
    let mut ctx = world.ctx(subject);
    ctx.permissions.insert(Permission::PublishSite);
    ctx
}

pub(super) fn request(s: &Setup, target: SiteTarget, slug: &str) -> PublishSite {
    PublishSite {
        folder: s.folder.id,
        target,
        slug: slug.into(),
        custom_domain: None,
        spa_fallback: false,
        listings: false,
        csp: None,
        arns_name: None,
        confirmation_token: None,
    }
}

pub(super) async fn preview_as(
    s: &Setup,
    ctx: &RequestContext,
    cmd: PublishSite,
) -> Result<SitePreview, AppError> {
    let publishing = s.world.publishing();
    match publish_site(&s.world.services, &publishing, ctx, cmd).await? {
        PublishOutcome::Preview(preview) => Ok(preview),
        PublishOutcome::Published(_) => panic!("a request without a token publishes nothing"),
    }
}

pub(super) async fn confirm_as(
    s: &Setup,
    ctx: &RequestContext,
    mut cmd: PublishSite,
    token: &str,
) -> Result<SiteView, AppError> {
    cmd.confirmation_token = Some(token.to_owned());
    let publishing = s.world.publishing();
    match publish_site(&s.world.services, &publishing, ctx, cmd).await? {
        PublishOutcome::Published(view) => Ok(*view),
        PublishOutcome::Preview(_) => panic!("a confirmed request publishes"),
    }
}

/// Previews and confirms `cmd` as alice.
pub(super) async fn publish(s: &Setup, cmd: PublishSite) -> SiteView {
    let alice = publisher(&s.world, "alice");
    let preview = preview_as(s, &alice, cmd.clone()).await.unwrap();
    confirm_as(s, &alice, cmd, &preview.token.token)
        .await
        .unwrap()
}

/// bob gets member (write) access to a shared drive with a folder alice organizes.
pub(super) async fn shared_setup() -> Setup {
    let mut world = FakeWorld::new();
    world.services.settings.sites.domain = Some(DOMAIN.into());
    let (drive, root) = world.shared_drive("Team", "alice").await;
    world.add_member(drive.id, "bob", DriveRole::Member).await;
    seed(&world, &root, "index.html", b"team").await;
    Setup {
        world,
        folder: root,
    }
}

/// Inserts a live Rustdrive site of another tenant holding `slug`.
pub(super) async fn foreign_site(world: &FakeWorld, slug: &str) {
    let site = Site {
        id: SiteId::from_uuid(Uuid::from_u128(0xf0)),
        tenant: world.other_tenant(),
        folder: rustdrive_domain::NodeId::from_uuid(Uuid::from_u128(0xf1)),
        slug: SiteSlug::parse(slug, &[]).unwrap(),
        target: SiteTarget::Rustdrive,
        state: SiteState::Published,
        current_snapshot: None,
        spa_fallback: false,
        listings: false,
        csp: None,
        custom_domain: None,
        sealed_ipns_key: None,
        ipns_kek_version: None,
        ipns_name: None,
        ipfs_root_cid: None,
        arweave_manifest_id: None,
        arns_name: None,
        published_by: SubjectId::new("mallory"),
        published_at: world.clock.now(),
        unpublished_at: None,
    };
    let mut tx = world.uow.begin().await.unwrap();
    tx.sites().insert(&site).await.unwrap();
    tx.commit().await.unwrap();
}
