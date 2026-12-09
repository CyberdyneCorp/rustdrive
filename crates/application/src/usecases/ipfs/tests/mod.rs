//! The IPFS pin use cases over the fakes (tasks 2.2, 2.3, 2.4, 2.6, 2.8 and 2.9; decisions C2,
//! C3, C5, C6 and C9): the `ipfs.pin` job records the locally checked CID, a node answering
//! another CID fails the pin, unpin keeps the node's pin while another file names the CID, the
//! storage state derives `shredded`, the remote pinning settings are guarded and sealed, and
//! the orphan sweep ends pins of purged versions.

use rustdrive_domain::{Access, BlockClass, DriveId, Node, RemotePinState, Role};

use super::*;
use crate::error::ErrorCode;
use crate::fakes::{FakeEgress, FakeIpfs, FakeWorld, RemoteCall};
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;
use crate::usecases::ipfs::remote::{PutSettings, get_settings, put_settings};
use crate::usecases::ipfs::status::file_storage;
use crate::usecases::ipfs::sweep::OrphanSweep;
use crate::usecases::ipfs::unpin::{self, UnpinJob, request_unpin};
use crate::usecases::keys::{self, ShredTarget};
use crate::usecases::upload::testing::{provision_keys, upload_bytes};

/// Plaintext long enough that any window of it in the ciphertext would be a leak.
const PLAINTEXT: &[u8] = b"quarterly payroll: alice 100, bob 200, carol 300 (confidential)";
const ENDPOINT: &str = "https://pins.example.com/psa";

struct Env {
    world: FakeWorld,
    publishing: Publishing,
    drive: DriveId,
    /// alice's personal drive root.
    root: Node,
}

/// alice (who owns her drive and holds `drive.storage.pin_ipfs`), bob and carol joined.
async fn env() -> Env {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    for who in ["alice", "bob", "carol"] {
        world.join(who).await;
    }
    let (drive, root) = world.personal_drive("alice").await;
    let publishing = world.publishing();
    Env {
        world,
        publishing,
        drive: drive.id,
        root,
    }
}

impl Env {
    /// `subject` as a member whose organization grants `drive.storage.pin_ipfs` (C3).
    fn pinner(&self, subject: &str) -> RequestContext {
        let mut ctx = self.world.ctx(subject);
        ctx.permissions.insert(Permission::PinIpfs);
        ctx
    }

    /// Gives `subject` read-only access to alice's drive.
    fn reader(&self, subject: &str) {
        self.world
            .authz
            .grant_drive(subject, self.drive, Access::Read);
    }

    fn alice(&self) -> RequestContext {
        self.pinner("alice")
    }

    async fn upload(&self, name: &str, data: &[u8]) -> Node {
        upload_bytes(&self.world, &self.alice(), self.root.id, name, data)
            .await
            .node
    }

    fn ports(&self) -> IpfsJobPorts {
        let s = &self.world.services;
        IpfsJobPorts {
            uow: s.uow.clone(),
            blobs: s.blobs.clone(),
            keys: s.keys.clone(),
            clock: s.clock.clone(),
            ids: s.ids.clone(),
            publishing: self.publishing.clone(),
        }
    }

    async fn pin(&self, file: NodeId) -> IpfsPin {
        request_pin(&self.world.services, &self.publishing, &self.alice(), file)
            .await
            .unwrap()
    }

    async fn unpin(&self, file: NodeId) -> IpfsPin {
        request_unpin(&self.world.services, &self.publishing, &self.alice(), file)
            .await
            .unwrap()
    }

    async fn jobs(&self, kind: &str) -> Vec<Job> {
        let state = self.world.uow.state().await;
        state
            .jobs
            .jobs
            .values()
            .filter(|j| j.kind == kind)
            .cloned()
            .collect()
    }

    /// Runs every queued job of the IPFS kinds once, oldest first.
    async fn run_jobs(&self) {
        let pin = PinJob::new(self.ports());
        let unpin = UnpinJob::new(self.ports());
        for job in self.jobs(KIND).await {
            pin.run(&job).await.unwrap();
        }
        for job in self.jobs(unpin::KIND).await {
            unpin.run(&job).await.unwrap();
        }
    }

    async fn row(&self, id: PinId) -> IpfsPin {
        let state = self.world.uow.state().await;
        state
            .ipfs_pins
            .pins
            .values()
            .find(|p| p.id == id)
            .cloned()
            .unwrap()
    }

    /// The stored ciphertext of `file`'s current version.
    async fn ciphertext(&self, file: NodeId) -> bytes::Bytes {
        let state = self.world.uow.state().await;
        let version = state.tree.nodes[&file].current_version.unwrap();
        let blob = state.versions.versions[&version].blob;
        let key = &state.blobs.blobs[&blob].object_key;
        self.world.blobs.object(key).unwrap()
    }

    async fn events(&self, kind: EventKind) -> usize {
        self.world.uow.events_of(kind).await.len()
    }
}

#[tokio::test]
async fn a_pin_records_the_checked_cid_and_emits_pinned() {
    let env = env().await;
    let file = env.upload("payroll.txt", PLAINTEXT).await;
    let pin = env.pin(file.id).await;
    assert_eq!(pin.state, PinState::Pinning);
    assert_eq!(pin.version, file.current_version.unwrap());
    assert_eq!(env.jobs(KIND).await.len(), 1);
    assert_eq!(env.events(EventKind::IpfsPinRequested).await, 1);

    env.run_jobs().await;
    let row = env.row(pin.id).await;
    let expected = FakeIpfs::cid_of(&env.ciphertext(file.id).await);
    assert_eq!(row.state, PinState::Pinned);
    assert_eq!(row.cid.as_ref(), Some(&expected));
    assert!(env.world.ipfs.pins().contains(&expected));
    let pinned = env.world.uow.events_of(EventKind::IpfsPinned).await;
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].payload["cid"], expected.as_str());
    assert_eq!(pinned[0].node, Some(file.id));

    // A second request returns the live pin; a rerun of the job does nothing.
    let again = env.pin(file.id).await;
    assert_eq!(again.id, pin.id);
    assert_eq!(env.jobs(KIND).await.len(), 1);
    env.run_jobs().await;
    assert_eq!(env.events(EventKind::IpfsPinned).await, 1);
}

#[tokio::test]
async fn a_node_answering_another_cid_fails_the_pin_and_pins_nothing() {
    let env = env().await;
    let file = env.upload("payroll.txt", PLAINTEXT).await;
    let pin = env.pin(file.id).await;
    env.world.ipfs.answer_next_add(FakeIpfs::cid_of(b"other"));
    env.run_jobs().await;
    let row = env.row(pin.id).await;
    assert_eq!(row.state, PinState::Failed);
    assert_eq!(row.reason.as_deref(), Some("cid_mismatch"));
    assert_eq!(row.cid, None);
    assert!(env.world.ipfs.pins().is_empty());
    assert_eq!(env.events(EventKind::IpfsPinned).await, 0);
    let failed = env.world.uow.events_of(EventKind::IpfsPinFailed).await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].payload["reason"], "cid_mismatch");

    // A failed pin is not live: the file can be pinned again.
    let retry = env.pin(file.id).await;
    assert_ne!(retry.id, pin.id);
}

#[tokio::test]
async fn a_node_that_is_down_retries_the_job() {
    let env = env().await;
    let file = env.upload("payroll.txt", PLAINTEXT).await;
    let pin = env.pin(file.id).await;
    env.world.ipfs.go_down();
    let job = env.jobs(KIND).await.remove(0);
    let err = PinJob::new(env.ports()).run(&job).await.unwrap_err();
    assert!(err.retryable, "{err:?}");
    assert_eq!(env.row(pin.id).await.state, PinState::Pinning);
    env.world.ipfs.come_back();
    env.run_jobs().await;
    assert_eq!(env.row(pin.id).await.state, PinState::Pinned);
}

/// Task 2.6: what the node serves for the CID is the stored ciphertext, byte for byte, and no
/// window of the plaintext appears in it.
#[tokio::test]
async fn the_bytes_behind_the_cid_are_the_ciphertext_never_the_plaintext() {
    let env = env().await;
    let file = env.upload("payroll.txt", PLAINTEXT).await;
    let pin = env.pin(file.id).await;
    env.run_jobs().await;
    let cid = env.row(pin.id).await.cid.unwrap();
    let served = env.world.ipfs.content(&cid).unwrap();
    assert_eq!(served, env.ciphertext(file.id).await);
    for window in PLAINTEXT.windows(16) {
        assert!(
            !served.windows(window.len()).any(|w| w == window),
            "a plaintext window reached IPFS"
        );
    }
}

#[tokio::test]
async fn pins_need_the_permission_write_access_and_an_enabled_node() {
    let env = env().await;
    let file = env.upload("payroll.txt", PLAINTEXT).await;
    let s = &env.world.services;
    let call = |ctx: RequestContext, publishing: Publishing| async move {
        request_pin(s, &publishing, &ctx, file.id).await
    };
    // Without the permission (members hold none by default): 403.
    let err = call(env.world.ctx("alice"), env.publishing.clone()).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Forbidden);
    // Read-only access with the permission: 403.
    env.reader("bob");
    let err = call(env.pinner("bob"), env.publishing.clone()).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Forbidden);
    // Unreadable with the permission: 404.
    let err = call(env.pinner("carol"), env.publishing.clone()).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
    // Allowed, but `ipfs.mode = off`: 503, nothing recorded.
    let err = call(env.alice(), Publishing::off()).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Unavailable);
    // The unpin follows the same rules.
    let err = request_unpin(s, &env.publishing, &env.pinner("carol"), file.id).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
    assert!(env.world.uow.state().await.ipfs_pins.pins.is_empty());
}

#[tokio::test]
async fn only_files_with_content_are_pinned() {
    let env = env().await;
    let err = request_pin(
        &env.world.services,
        &env.publishing,
        &env.world.admin_ctx("alice"),
        env.root.id,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
}

#[tokio::test]
async fn unpin_keeps_the_node_pin_while_another_file_names_the_cid() {
    let env = env().await;
    // Convergent encryption: the same plaintext in one tenant is one blob, so one CID.
    let first = env.upload("a.txt", PLAINTEXT).await;
    let second = env.upload("b.txt", PLAINTEXT).await;
    assert_eq!(
        env.ciphertext(first.id).await,
        env.ciphertext(second.id).await
    );
    let a = env.pin(first.id).await;
    let b = env.pin(second.id).await;
    env.run_jobs().await;
    let cid = env.row(a.id).await.cid.unwrap();
    assert_eq!(env.row(b.id).await.cid.as_ref(), Some(&cid));

    let ending = env.unpin(first.id).await;
    assert_eq!(ending.state, PinState::Unpinning);
    env.run_jobs().await;
    assert_eq!(env.row(a.id).await.state, PinState::Unpinned);
    assert!(env.world.ipfs.pins().contains(&cid), "b.txt still pins it");
    assert_eq!(env.events(EventKind::IpfsUnpinned).await, 1);

    env.unpin(second.id).await;
    env.run_jobs().await;
    assert!(!env.world.ipfs.pins().contains(&cid));
    assert_eq!(env.events(EventKind::IpfsUnpinned).await, 2);

    let err = request_unpin(&env.world.services, &env.publishing, &env.alice(), first.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict, "nothing left to unpin");
}

/// Two rows naming one CID, both `unpinning`, whose jobs run at once: each checks the other
/// before either finishes, and the node's pin must still be released.
#[tokio::test]
async fn concurrent_unpins_of_one_cid_release_the_node_pin() {
    let env = env().await;
    let first = env.upload("a.txt", PLAINTEXT).await;
    let second = env.upload("b.txt", PLAINTEXT).await;
    let a = env.pin(first.id).await;
    let b = env.pin(second.id).await;
    env.run_jobs().await;
    let cid = env.row(a.id).await.cid.unwrap();
    env.unpin(first.id).await;
    env.unpin(second.id).await;
    let (a, b) = (env.row(a.id).await, env.row(b.id).await);
    assert_eq!(
        (a.state, b.state),
        (PinState::Unpinning, PinState::Unpinning)
    );

    // Both jobs release before either marks its row `unpinned`.
    let ports = env.ports();
    ports.release(&a, &cid).await.unwrap();
    ports.release(&b, &cid).await.unwrap();
    assert!(!env.world.ipfs.pins().contains(&cid), "the node pin leaked");
    env.run_jobs().await;
    assert_eq!(env.row(a.id).await.state, PinState::Unpinned);
    assert_eq!(env.row(b.id).await.state, PinState::Unpinned);
}

#[tokio::test]
async fn a_pin_while_its_unpin_runs_is_a_conflict_until_the_unpin_ends() {
    let env = env().await;
    let file = env.upload("payroll.txt", PLAINTEXT).await;
    let first = env.pin(file.id).await;
    env.run_jobs().await;
    env.unpin(file.id).await;
    let s = &env.world.services;
    let err = request_pin(s, &env.publishing, &env.alice(), file.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    assert_eq!(env.jobs(KIND).await.len(), 1, "no pin job queued");

    env.run_jobs().await;
    let again = env.pin(file.id).await;
    assert_ne!(again.id, first.id);
    assert_eq!(again.state, PinState::Pinning);
    env.run_jobs().await;
    let cid = env.row(again.id).await.cid.unwrap();
    assert_eq!(env.row(again.id).await.state, PinState::Pinned);
    assert!(
        env.world.ipfs.pins().contains(&cid),
        "the last request wins"
    );
}

#[tokio::test]
async fn unpinning_before_the_job_ran_ends_the_pin_at_once() {
    let env = env().await;
    let file = env.upload("payroll.txt", PLAINTEXT).await;
    let pin = env.pin(file.id).await;
    let ended = env.unpin(file.id).await;
    assert_eq!(ended.state, PinState::Unpinned);
    assert_eq!(env.jobs(unpin::KIND).await.len(), 0);
    env.run_jobs().await;
    assert_eq!(env.row(pin.id).await.state, PinState::Unpinned);
    assert!(env.world.ipfs.pins().is_empty(), "the pin job did nothing");
}

#[tokio::test]
async fn storage_state_for_readers_with_shredded_derived_from_the_blob() {
    let env = env().await;
    let file = env.upload("payroll.txt", PLAINTEXT).await;
    let pin = env.pin(file.id).await;
    env.run_jobs().await;
    let s = &env.world.services;
    env.reader("bob");

    let state = file_storage(s, &env.world.ctx("bob"), file.id)
        .await
        .unwrap();
    assert_eq!(state.version, file.current_version.unwrap());
    assert!(state.rustfs_present && !state.rustfs_shredded);
    assert_eq!(state.pins.len(), 1);
    assert_eq!(state.pins[0].0.id, pin.id);
    assert_eq!(state.pins[0].0.state, PinState::Pinned);
    assert!(!state.pins[0].1);

    let err = file_storage(s, &env.world.ctx("carol"), file.id).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);

    let mut admin = env.world.admin_ctx("root");
    admin.permissions.insert(Permission::AdminKeys);
    let target = ShredTarget::Blob {
        version: file.current_version.unwrap(),
    };
    keys::shred(s, &admin, target).await.unwrap();
    let state = file_storage(s, &env.world.ctx("bob"), file.id)
        .await
        .unwrap();
    assert!(!state.rustfs_present && state.rustfs_shredded);
    assert!(
        state.pins[0].1,
        "the pinned ciphertext can no longer be decrypted"
    );

    // A shredded version is not pinned again.
    env.unpin(file.id).await;
    let err = request_pin(s, &env.publishing, &env.alice(), file.id).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::ContentDestroyed);
}

/// Task 2.9: a version purged under a live pin leaves an orphan row; the sweep ends it and the
/// node releases the CID, while the pins of existing versions stay.
#[tokio::test]
async fn the_orphan_sweep_unpins_purged_versions_only() {
    let env = env().await;
    let purged = env.upload("old.txt", PLAINTEXT).await;
    let kept = env.upload("kept.txt", b"another file entirely").await;
    let gone = env.pin(purged.id).await;
    let live = env.pin(kept.id).await;
    env.run_jobs().await;
    let gone_cid = env.row(gone.id).await.cid.unwrap();
    let live_cid = env.row(live.id).await.cid.unwrap();
    // What phase 1's purge paths do to the version row; the pin row has no foreign key.
    let mut tx = env.world.uow.begin().await.unwrap();
    tx.versions()
        .delete(env.world.tenant(), gone.version)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let sweep = OrphanSweep::new(env.ports());
    let mut guard = NoGuard;
    sweep.tick(&mut guard).await.unwrap();
    assert_eq!(env.row(gone.id).await.state, PinState::Unpinning);
    env.run_jobs().await;
    assert_eq!(env.row(gone.id).await.state, PinState::Unpinned);
    assert_eq!(env.row(live.id).await.state, PinState::Pinned);
    assert!(!env.world.ipfs.pins().contains(&gone_cid));
    assert!(env.world.ipfs.pins().contains(&live_cid));
    let unpinned = env.world.uow.events_of(EventKind::IpfsUnpinned).await;
    assert_eq!(unpinned.len(), 1);
    assert_eq!(unpinned[0].actor, None, "the sweep has no actor");
    // A second tick finds nothing.
    sweep.tick(&mut guard).await.unwrap();
    assert_eq!(env.jobs(unpin::KIND).await.len(), 1);
}

#[derive(Debug)]
struct NoGuard;

#[async_trait]
impl SingletonGuard for NoGuard {
    async fn still_held(&mut self) -> bool {
        true
    }

    async fn release(self: Box<Self>) -> Result<(), AppError> {
        Ok(())
    }
}

fn put(token: Option<&str>) -> PutSettings {
    PutSettings {
        endpoint: ENDPOINT.into(),
        token: token.map(str::to_owned),
        enabled: true,
    }
}

#[tokio::test]
async fn remote_pinning_settings_are_guarded_sealed_and_admin_only() {
    let env = env().await;
    let s = &env.world.services;
    let egress = FakeEgress::default();
    let admin = env.world.admin_ctx("root");

    // Every scope and permission, but the member role: the admin role is required.
    let mut member = env.world.admin_ctx("dave");
    member.roles = [Role::Member].into();
    let err = put_settings(s, &egress, &member, put(Some("psa-secret"))).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Forbidden);
    let err = get_settings(s, &member).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Forbidden);
    let err = get_settings(s, &env.alice()).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::InsufficientScope);
    let err = put_settings(s, &egress, &admin, put(None)).await;
    assert_eq!(
        err.unwrap_err().code(),
        ErrorCode::InvalidRequest,
        "token required"
    );

    egress.block_host("pins.example.com", BlockClass::PrivateAddress);
    let err = put_settings(s, &egress, &admin, put(Some("psa-secret"))).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::EgressBlocked);
    assert!(get_settings(s, &admin).await.unwrap().is_none());

    let egress = FakeEgress::default();
    let stored = put_settings(s, &egress, &admin, put(Some("psa-secret")))
        .await
        .unwrap();
    assert_eq!(stored.endpoint, ENDPOINT);
    let sealed = &stored.sealed_token;
    assert!(!sealed.windows(10).any(|w| w == b"psa-secret"), "sealed");
    // Without a token the stored one is kept.
    let kept = put_settings(s, &egress, &admin, put(None)).await.unwrap();
    assert_eq!(&kept.sealed_token, sealed);
    let events = env
        .world
        .uow
        .events_of(EventKind::TenantRemotePinningUpdated)
        .await;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].payload["endpointHost"], "pins.example.com");
    assert_eq!(events[1].payload["tokenChanged"], false);
    assert!(
        !serde_json::Value::Object(events[0].payload.clone())
            .to_string()
            .contains("psa-secret")
    );
}

#[tokio::test]
async fn a_stored_token_is_kept_only_for_the_same_origin() {
    let env = env().await;
    let s = &env.world.services;
    let egress = FakeEgress::default();
    let admin = env.world.admin_ctx("root");
    let stored = put_settings(s, &egress, &admin, put(Some("psa-secret")))
        .await
        .unwrap();
    let at = |endpoint: &str, token: Option<&str>| PutSettings {
        endpoint: endpoint.into(),
        token: token.map(str::to_owned),
        enabled: true,
    };

    // Another path on the same origin keeps the token.
    let moved = put_settings(s, &egress, &admin, at("https://PINS.example.com/v2", None))
        .await
        .unwrap();
    assert_eq!(moved.sealed_token, stored.sealed_token);
    // Another host, or another port, needs a new token: the stored one never follows.
    for endpoint in [
        "https://evil.example.net/psa",
        "https://pins.example.com:8443/psa",
    ] {
        let err = put_settings(s, &egress, &admin, at(endpoint, None)).await;
        assert_eq!(
            err.unwrap_err().code(),
            ErrorCode::InvalidRequest,
            "{endpoint}"
        );
    }
    let current = get_settings(s, &admin).await.unwrap().unwrap();
    assert_eq!(current.endpoint, "https://PINS.example.com/v2");
    let fresh = put_settings(
        s,
        &egress,
        &admin,
        at("https://evil.example.net/psa", Some("other-secret")),
    )
    .await
    .unwrap();
    assert_ne!(fresh.sealed_token, stored.sealed_token);
}

#[tokio::test]
async fn a_completed_pin_is_submitted_remotely_and_its_status_tracked() {
    let env = env().await;
    let s = &env.world.services;
    let admin = env.world.admin_ctx("root");
    put_settings(s, &FakeEgress::default(), &admin, put(Some("psa-secret")))
        .await
        .unwrap();
    let file = env.upload("payroll.txt", PLAINTEXT).await;
    let pin = env.pin(file.id).await;
    let job = env.jobs(KIND).await.remove(0);
    PinJob::new(env.ports()).run(&job).await.unwrap();

    let row = env.row(pin.id).await;
    let cid = row.cid.clone().unwrap();
    assert_eq!(row.remote_state, Some(RemotePinState::Queued));
    let request = row.remote_request_id.clone().unwrap();
    let calls = env.world.remote_pinning.calls();
    let add = RemoteCall::Add {
        endpoint: ENDPOINT.into(),
        cid,
        name: pin.id.to_string(),
    };
    assert_eq!(calls, vec![add]);

    // The service finishes; the next poll records it and schedules no further poll.
    env.world
        .remote_pinning
        .set_status(&request, RemotePinState::Pinned);
    let polls: Vec<Job> = env
        .jobs(KIND)
        .await
        .into_iter()
        .filter(|j| j.payload.get("remotePoll").is_some())
        .collect();
    assert_eq!(polls.len(), 1);
    PinJob::new(env.ports()).run(&polls[0]).await.unwrap();
    assert_eq!(
        env.row(pin.id).await.remote_state,
        Some(RemotePinState::Pinned)
    );
    assert_eq!(env.jobs(KIND).await.len(), 2, "no further poll");

    // Unpinning removes the remote pin too.
    env.unpin(file.id).await;
    env.run_jobs().await;
    let removed = RemoteCall::Remove {
        endpoint: ENDPOINT.into(),
        request_id: request,
    };
    assert!(env.world.remote_pinning.calls().contains(&removed));
}

#[tokio::test]
async fn a_failing_remote_service_never_fails_the_local_pin() {
    let env = env().await;
    let admin = env.world.admin_ctx("root");
    let egress = FakeEgress::default();
    put_settings(&env.world.services, &egress, &admin, put(Some("t")))
        .await
        .unwrap();
    env.world
        .remote_pinning
        .respond(Err(AppError::egress_blocked(BlockClass::PrivateAddress)));
    let file = env.upload("payroll.txt", PLAINTEXT).await;
    let pin = env.pin(file.id).await;
    env.run_jobs().await;
    let row = env.row(pin.id).await;
    assert_eq!(row.state, PinState::Pinned);
    assert_eq!(row.remote_state, Some(RemotePinState::Failed));
    assert_eq!(
        env.jobs(KIND).await.len(),
        1,
        "no poll of a failed submission"
    );
}

#[tokio::test]
async fn a_disabled_remote_service_is_not_called() {
    let env = env().await;
    let admin = env.world.admin_ctx("root");
    let mut disabled = put(Some("t"));
    disabled.enabled = false;
    put_settings(
        &env.world.services,
        &FakeEgress::default(),
        &admin,
        disabled,
    )
    .await
    .unwrap();
    let file = env.upload("payroll.txt", PLAINTEXT).await;
    let pin = env.pin(file.id).await;
    env.run_jobs().await;
    assert_eq!(env.row(pin.id).await.remote_state, None);
    assert_eq!(env.world.remote_pinning.calls(), Vec::<RemoteCall>::new());
}

#[test]
fn job_payloads_name_the_pin_and_the_poll() {
    let pin = PinId::from_uuid(Uuid::from_u128(7));
    let job = |payload: serde_json::Value| Job {
        id: JobId::from_uuid(Uuid::nil()),
        tenant: TenantId::from_uuid(Uuid::nil()),
        kind: KIND.into(),
        payload,
        state: crate::ports::job_queue::JobState::Queued,
        attempts: 0,
        max_attempts: 1,
        run_at: Timestamp::UNIX_EPOCH,
        locked_by: None,
        locked_until: None,
        last_error: None,
        created_at: Timestamp::UNIX_EPOCH,
        updated_at: Timestamp::UNIX_EPOCH,
        traceparent: None,
    };
    let parsed = job_target(&job(json!({ "pin": pin.to_string() }))).unwrap();
    assert_eq!(parsed, (pin, None));
    let parsed = job_target(&job(json!({ "pin": pin.to_string(), "remotePoll": 3 }))).unwrap();
    assert_eq!(parsed, (pin, Some(3)));
    assert!(job_target(&job(json!({}))).is_err());
}
