//! The plaintext boundary (task 7.5, decision C27), over the fakes so it runs everywhere: a
//! file is pinned, archived in full and anchored, and its folder is then refused for publishing
//! to a member without `drive.site.publish`, without a token, with a made-up token and with a
//! token issued for another request. Up to then neither IPFS nor Arweave holds a byte of
//! plaintext and no `site.build` job exists. Only the publish confirmed with its own token
//! releases the folder's plaintext, and that token is then spent.

use std::sync::Arc;

use rustdrive_application::error::ErrorCode;
use rustdrive_application::fakes::{FakeIpfs, FakeWorld};
use rustdrive_application::jobs::JobHandler;
use rustdrive_application::ports::job_queue::JobState;
use rustdrive_application::usecases::arweave::archive::{ArchiveInput, ArchiveOutcome, archive};
use rustdrive_application::usecases::arweave::poll::PollJob;
use rustdrive_application::usecases::arweave::upload::{ArchiveJobPorts, UploadJob};
use rustdrive_application::usecases::ipfs::pin::{IpfsJobPorts, PinJob, request_pin};
use rustdrive_application::usecases::sites::build::{self, BuildJob, SiteJobPorts};
use rustdrive_application::usecases::sites::publish::{PublishOutcome, PublishSite, publish_site};
use rustdrive_application::usecases::tree::{CreateFolder, create_folder};
use rustdrive_application::usecases::upload::testing::{provision_keys, upload_bytes};
use rustdrive_domain::{
    ArchiveMode, ConfirmationAction, NodeId, OrgId, Permission, SiteTarget, SubjectId, Winston,
};

use crate::nodes::{self, contains};

const INDEX: &[u8] = b"<h1>published on purpose</h1>";
const SECRET: &[u8] = b"board minutes, confidential: the merger closes on 3 March";

struct Env {
    world: FakeWorld,
    alice: rustdrive_application::RequestContext,
    folder: NodeId,
    secret: NodeId,
}

async fn env() -> Env {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    let mut alice = world.ctx("alice");
    for permission in [
        Permission::PinIpfs,
        Permission::ArweaveUpload,
        Permission::PublishSite,
    ] {
        alice.permissions.insert(permission);
    }
    let cmd = CreateFolder {
        parent: root.id,
        name: "site".into(),
    };
    let folder = create_folder(&world.services, &alice, cmd).await.unwrap();
    upload_bytes(&world, &alice, folder.id, "index.html", INDEX).await;
    let secret = upload_bytes(&world, &alice, folder.id, "minutes.txt", SECRET).await;
    let org = OrgId::new(format!("org-{}", world.tenant()));
    let s = &world.services;
    let operator = SubjectId::new("operator:cli");
    let amount = Winston::new(1_000_000_000);
    let grant = rustdrive_application::usecases::credits::grant(
        &*s.uow, &*s.clock, &org, amount, &operator,
    );
    grant.await.unwrap();
    Env {
        world,
        alice,
        folder: folder.id,
        secret: secret.node.id,
    }
}

impl Env {
    fn handlers(&self) -> Vec<Arc<dyn JobHandler>> {
        let s = &self.world.services;
        let publishing = self.world.publishing();
        let ipfs = IpfsJobPorts {
            uow: s.uow.clone(),
            blobs: s.blobs.clone(),
            keys: s.keys.clone(),
            clock: s.clock.clone(),
            ids: s.ids.clone(),
            publishing: publishing.clone(),
        };
        let mut settings = publishing.arweave_settings;
        settings.confirmations = 1;
        let archive = ArchiveJobPorts::new(s, self.world.arweave.clone(), settings);
        let sites = Arc::new(SiteJobPorts {
            uow: s.uow.clone(),
            blobs: s.blobs.clone(),
            keys: s.keys.clone(),
            kms: s.kms.clone(),
            clock: s.clock.clone(),
            ids: s.ids.clone(),
            publishing,
            settings: build::SiteBuildSettings::default(),
        });
        vec![
            Arc::new(PinJob::new(ipfs)),
            Arc::new(UploadJob::new(archive.clone())),
            Arc::new(PollJob::new(archive)),
            Arc::new(BuildJob::new(sites)),
        ]
    }

    async fn archive(&self, mode: ArchiveMode) {
        let s = &self.world.services;
        let publishing = self.world.publishing();
        let mut input = ArchiveInput {
            mode,
            confirmation_token: None,
        };
        let estimate = archive(s, &publishing, &self.alice, self.secret, input.clone());
        let ArchiveOutcome::Estimate(estimate) = estimate.await.unwrap() else {
            panic!("expected an estimate");
        };
        input.confirmation_token = Some(estimate.token.token);
        archive(s, &publishing, &self.alice, self.secret, input)
            .await
            .unwrap();
    }

    fn request(&self, slug: &str, token: Option<String>) -> PublishSite {
        PublishSite {
            folder: self.folder,
            target: SiteTarget::Ipfs,
            slug: slug.into(),
            custom_domain: None,
            spa_fallback: false,
            listings: false,
            csp: None,
            arns_name: None,
            confirmation_token: token,
        }
    }

    async fn publish(
        &self,
        ctx: &rustdrive_application::RequestContext,
        cmd: PublishSite,
    ) -> Result<PublishOutcome, rustdrive_application::error::AppError> {
        let publishing = self.world.publishing();
        publish_site(&self.world.services, &publishing, ctx, cmd).await
    }

    async fn preview_token(&self, slug: &str) -> String {
        match self.publish(&self.alice, self.request(slug, None)).await {
            Ok(PublishOutcome::Preview(preview)) => preview.token.token,
            other => panic!("expected a preview, got {other:?}"),
        }
    }

    /// Every byte IPFS and Arweave hold that carries plaintext of `content`.
    fn released(&self, content: &[u8]) -> bool {
        let on_ipfs = self
            .world
            .ipfs
            .content(&FakeIpfs::cid_of(content))
            .is_some();
        let on_arweave = self
            .world
            .arweave
            .items()
            .iter()
            .any(|item| contains(&item.data, content));
        on_ipfs || on_arweave
    }

    async fn site_builds(&self) -> usize {
        let state = self.world.uow.state().await;
        let jobs = state.jobs.jobs.values();
        jobs.filter(|j| j.kind == build::KIND).count()
    }

    async fn spent_publish_tokens(&self) -> Vec<SubjectId> {
        let state = self.world.uow.state().await;
        let tokens = state.confirmation_tokens.tokens.values();
        tokens
            .filter(|t| t.action == ConfirmationAction::SitePublish && t.used_at.is_some())
            .map(|t| t.actor.clone())
            .collect()
    }
}

#[tokio::test]
async fn publishing_boundary_plaintext_leaves_only_through_a_redeemed_publish() {
    let env = env().await;
    let runner = nodes::runner(&env.world, env.handlers());
    let publishing = env.world.publishing();
    let pin = request_pin(&env.world.services, &publishing, &env.alice, env.secret);
    pin.await.unwrap();
    env.archive(ArchiveMode::Full).await;
    env.archive(ArchiveMode::Anchor).await;
    nodes::run_due(&runner).await;
    for submission in env.world.arweave.submissions() {
        env.world.arweave.confirm(&submission, 1);
    }
    env.world.clock.advance(std::time::Duration::from_mins(2));
    nodes::run_due(&runner).await;
    assert_eq!(
        env.world.arweave.items().len(),
        2,
        "the archive and the anchor"
    );
    assert!(
        !env.released(SECRET),
        "pins and archives carry ciphertext only"
    );

    // Every way to publish without a redeemed token of a permitted principal fails. The
    // permission is checked first: without drive.site.publish bob is refused outright.
    let mut bob = env.world.ctx("bob");
    env.world.join("bob").await;
    let cmd = env.request("site", None);
    let err = env.publish(&bob, cmd.clone()).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    // With the permission, the folder bob cannot read stays hidden (an access check).
    bob.permissions.insert(Permission::PublishSite);
    let err = env.publish(&bob, cmd).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let made_up = Some("A".repeat(43));
    let err = env.publish(&env.alice, env.request("site", made_up)).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::ConfirmationInvalid);
    let other = env.preview_token("other-slug").await;
    let err = env.publish(&env.alice, env.request("site", Some(other)));
    assert_eq!(
        err.await.unwrap_err().code(),
        ErrorCode::ConfirmationInvalid
    );
    nodes::run_due(&runner).await;
    assert_eq!(env.site_builds().await, 0, "no token, no build job");
    assert!(!env.released(SECRET) && !env.released(INDEX));
    assert_eq!(env.spent_publish_tokens().await, []);

    // The confirmed publish releases the folder's plaintext, by design.
    let token = env.preview_token("site").await;
    let published = env.publish(&env.alice, env.request("site", Some(token)));
    assert!(matches!(
        published.await.unwrap(),
        PublishOutcome::Published(_)
    ));
    nodes::run_due(&runner).await;
    let state = env.world.uow.state().await;
    let builds: Vec<_> = state
        .jobs
        .jobs
        .values()
        .filter(|j| j.kind == build::KIND)
        .map(|j| j.state)
        .collect();
    drop(state);
    assert_eq!(builds, [JobState::Succeeded]);
    assert!(env.released(INDEX));
    assert_eq!(env.spent_publish_tokens().await, [SubjectId::new("alice")]);
}
