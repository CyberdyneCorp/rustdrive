//! File requests over the fakes. Every suite here also runs over `RebacAuthz`
//! (`RUSTDRIVE_TEST_AUTHZ=rebac`).

mod hooks;
mod manage;
mod public;
mod upload;

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use rustdrive_domain::{Access, Drive, DriveRole, JobId, Node, RequestUpload, UploadLimits};

use super::*;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::fakes::{FakeVirusScan, FakeWorld, TestAuthz};
use crate::jobs::JobHandler;
use crate::ports::blob_store::ByteStream;
use crate::ports::job_queue::JobState;
use crate::ports::page::PageRequest;
use crate::ports::tree_repo::ChildQuery;
use crate::usecases::tree::{self, CreateFolder, ListChildren};
use crate::usecases::virus_scan::{VIRUS_SCAN_KIND, VirusScanJob};

pub(super) const PDF: &[u8] = b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n";

/// A shared drive: alice organizes it (manage), bob is a member (write), carol may only read
/// it, and `inbox` is the folder requests point at.
pub(super) struct Env {
    pub world: FakeWorld,
    pub drive: Drive,
    pub inbox: Node,
}

pub(super) async fn env() -> Env {
    env_with(TestAuthz::from_env()).await
}

pub(super) async fn env_with(authz: TestAuthz) -> Env {
    let world = FakeWorld::with_authz(authz);
    crate::usecases::upload::testing::provision_keys(&world).await;
    let (drive, root) = world.shared_drive("Team", "alice").await;
    world.add_member(drive.id, "bob", DriveRole::Member).await;
    world.add_member(drive.id, "carol", DriveRole::Member).await;
    world.authz.grant_drive("carol", drive.id, Access::Read);
    let cmd = CreateFolder {
        parent: root.id,
        name: "inbox".into(),
    };
    let inbox = tree::create_folder(&world.services, &world.ctx("alice"), cmd)
        .await
        .unwrap();
    Env {
        world,
        drive,
        inbox,
    }
}

impl Env {
    pub fn ctx(&self, who: &str) -> RequestContext {
        self.world.ctx(who)
    }

    /// A request on the inbox by `who`.
    pub async fn create(&self, who: &str, limits: UploadLimits) -> CreatedRequest {
        let cmd = NewFileRequest {
            folder: self.inbox.id,
            title: "Receipts".into(),
            instructions: Some("One PDF per receipt".into()),
            limits,
            require_sign_in: false,
            expires_at: None,
        };
        create_request(&self.world.services, &self.ctx(who), cmd)
            .await
            .unwrap()
    }

    /// Sends `content` as `name` through `token`, anonymously as Ann unless `caller` is set.
    pub async fn upload(
        &self,
        token: &str,
        caller: Option<&RequestContext>,
        name: &str,
        content: &[u8],
    ) -> Result<RequestUpload, AppError> {
        self.upload_from(
            token,
            caller,
            name,
            content,
            IpAddr::V4(Ipv4Addr::LOCALHOST),
        )
        .await
    }

    pub async fn upload_from(
        &self,
        token: &str,
        caller: Option<&RequestContext>,
        name: &str,
        content: &[u8],
        ip: IpAddr,
    ) -> Result<RequestUpload, AppError> {
        let cmd = RequestUploadCmd {
            secret: secret(token),
            client_ip: Some(ip),
            name: name.into(),
            uploader_name: Some("Ann".into()),
            declared_type: None,
            body: body(content),
            routed_to: None,
        };
        upload_to_request(&self.world.services, caller, cmd).await
    }

    /// Names in `folder` as alice sees them.
    pub async fn listed(&self, folder: &Node) -> Vec<String> {
        let cmd = ListChildren {
            parent: folder.id,
            query: ChildQuery::default(),
            page: PageRequest::first(100),
        };
        tree::list_children(&self.world.services, &self.ctx("alice"), cmd)
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|v| v.node.name.to_string())
            .collect()
    }

    /// The child folder of the inbox named `name`, if any.
    pub async fn subfolder(&self, name: &str) -> Option<Node> {
        let state = self.world.uow.state().await;
        state
            .tree
            .nodes
            .values()
            .find(|n| n.parent == Some(self.inbox.id) && n.name.as_str() == name)
            .cloned()
    }

    /// Runs every queued `virus_scan` job with the fake scanner (EICAR is infected).
    pub async fn scan_all(&self) {
        let s = &self.world.services;
        let scanner = Arc::new(FakeVirusScan::default());
        let handler = VirusScanJob::new(s.uow.clone(), s.blobs.clone(), s.keys.clone(), scanner);
        let jobs: Vec<_> = self
            .world
            .uow
            .state()
            .await
            .jobs
            .jobs
            .into_values()
            .collect();
        for job in jobs
            .into_iter()
            .filter(|j| j.kind == VIRUS_SCAN_KIND && j.state == JobState::Queued)
        {
            handler.run(&job).await.unwrap();
        }
    }

    /// Queued `virus_scan` jobs.
    pub async fn scan_jobs(&self) -> Vec<JobId> {
        let state = self.world.uow.state().await;
        state
            .jobs
            .jobs
            .values()
            .filter(|j| j.kind == VIRUS_SCAN_KIND)
            .map(|j| j.id)
            .collect()
    }
}

pub(super) fn secret(token: &str) -> [u8; TOKEN_BYTES] {
    URL_SAFE_NO_PAD.decode(token).unwrap().try_into().unwrap()
}

pub(super) fn body(content: &[u8]) -> ByteStream {
    let bytes = Bytes::copy_from_slice(content);
    Box::pin(futures::stream::iter([Ok(bytes)]))
}

pub(super) fn pdfs(max_files: Option<u32>) -> UploadLimits {
    UploadLimits {
        max_files,
        allowed_mime_types: vec!["application/pdf".into()],
        ..UploadLimits::default()
    }
}
