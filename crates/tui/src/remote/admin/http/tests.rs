//! The admin area over HTTP against the in-process `/v1` router over the application's fakes:
//! each screen's calls as a tenant admin on seeded data (so every row mapping of `convert.rs`
//! runs), and the server's refusal (403) of a member.

use std::path::Path;
use std::sync::Arc;

use rustdrive_application::fakes::FakeWorld;
use rustdrive_application::jobs::testing::dead_job;
use rustdrive_application::usecases::keys::testing::provision_keys;
use rustdrive_client::auth::{FileTokenStore, Session, TokenSet, TokenStore};
use rustdrive_client::resume::ResumeCache;
use rustdrive_client::types::files::{CreateFileRequest, CreateKind};
use rustdrive_client::types::hooks::{
    CreateHookBindingRequest, HookBindingFilter, HookBindingTrigger,
};
use uuid::Uuid;

use crate::remote::admin::AdminRemote as _;
use crate::remote::admin::types::{
    BindingChange, HookSample, JobQuery, JobState, KeyKind, NewAccessKey, PinningForm,
    RotationState, Shred, WebhookForm,
};
use crate::remote::http::test_server::{ADMIN, MEMBER, client, serve};
use crate::remote::http::{HttpConfig, HttpRemote};
use crate::remote::{Remote, RemoteError};

/// An [`HttpRemote`] for `base` signed in with `token`, its local state in `dir`.
fn signed_in(base: &str, token: &str, dir: &Path) -> Arc<dyn Remote> {
    let store = FileTokenStore::new(dir.join("tokens.json"));
    store
        .save(&Session {
            server: base.to_owned(),
            issuer: base.to_owned(),
            client_id: "rustdrive-cli".into(),
            tokens: TokenSet {
                access_token: token.into(),
                refresh_token: None,
                expires_at: None,
                scope: None,
            },
        })
        .unwrap();
    let config = HttpConfig {
        server: base.to_owned(),
        org: None,
        store: Arc::new(store),
        resume: ResumeCache::new(dir.join("uploads.json")),
        queue_file: dir.join("queue.json"),
        start_dir: dir.to_owned(),
        state_dir: Some(dir.join("state")),
    };
    Arc::new(HttpRemote::new(config).unwrap())
}

/// The served world with an admin's and a member's remote.
struct Served {
    world: FakeWorld,
    base: String,
    admin: Arc<dyn Remote>,
    member: Arc<dyn Remote>,
    dir: tempfile::TempDir,
}

async fn admin_and_member() -> Served {
    let (world, base) = serve().await;
    let dir = tempfile::tempdir().unwrap();
    let admin = signed_in(&base, ADMIN, &dir.path().join("admin"));
    let member = signed_in(&base, MEMBER, &dir.path().join("member"));
    Served {
        world,
        base,
        admin,
        member,
        dir,
    }
}

fn forbidden<T: std::fmt::Debug>(result: &Result<T, RemoteError>) {
    assert!(
        matches!(result, Err(RemoteError::Forbidden { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn dead_jobs_are_listed_and_requeued() {
    let Served {
        world,
        admin,
        member,
        ..
    } = admin_and_member().await;
    let id = dead_job(&world, "trash.purge").await;
    let dead = JobQuery {
        state: Some(JobState::Dead),
        ..JobQuery::default()
    };
    let jobs = admin.list_jobs(dead.clone()).await.unwrap();
    assert_eq!(jobs.rows.len(), 1, "{jobs:?}");
    let job = &jobs.rows[0];
    assert_eq!(job.id, id.as_uuid());
    assert_eq!(job.kind, "trash.purge");
    assert_eq!(job.state, JobState::Dead);
    assert_eq!((job.attempts, job.max_attempts), (1, 1));
    assert_eq!(job.last_error.as_deref(), Some("boom"));
    let requeued = admin.requeue_job(job.id).await.unwrap();
    assert_eq!(requeued.state, JobState::Queued);
    assert_eq!(admin.list_jobs(dead).await.unwrap().rows, []);
    forbidden(&member.list_jobs(JobQuery::default()).await);
    forbidden(&member.requeue_job(job.id).await);
}

#[tokio::test]
async fn key_status_rotation_and_shred_confirmation() {
    let Served {
        world,
        admin,
        member,
        ..
    } = admin_and_member().await;
    provision_keys(&world).await;
    let tenant = world.tenant().as_uuid();
    let status = admin.key_status(None).await.unwrap();
    assert_eq!(status.tenant, tenant, "read from GET /v1/me");
    assert_eq!(status.cipher, "xchacha20poly1305");
    assert_eq!(status.active_version, 1);
    assert_eq!(status.rotation, None);
    // A known tenant ID is not asked again: it is passed through as given.
    let known = Uuid::from_u128(5);
    assert_eq!(admin.key_status(Some(known)).await.unwrap().tenant, known);
    forbidden(&member.key_status(None).await);

    let rotation = admin.rotate_keys().await.unwrap();
    assert_eq!((rotation.from_version, rotation.to_version), (1, 2));
    assert_eq!(rotation.state, RotationState::Running);
    let before = admin.key_status(Some(tenant)).await.unwrap();
    assert_eq!(before.rotation.as_ref().map(|r| r.to_version), Some(2));

    // The server itself checks the typed tenant ID: a mismatch is refused and shreds nothing.
    let wrong = admin
        .shred(Shred::Tenant {
            confirm: Uuid::from_u128(1),
        })
        .await;
    assert!(
        matches!(&wrong, Err(RemoteError::Rejected { message, .. }) if message.contains("onfirm")),
        "{wrong:?}"
    );
    let after = admin.key_status(Some(tenant)).await.unwrap();
    assert_eq!(after, before, "nothing was shredded");
}

#[tokio::test]
async fn groups_and_members() {
    let Served {
        world,
        admin,
        member,
        ..
    } = admin_and_member().await;
    world.join("bob").await;
    let group = admin.create_group("design".into()).await.unwrap();
    assert_eq!(group.name, "design");
    let duplicate = admin.create_group("design".into()).await;
    assert!(duplicate.is_err(), "{duplicate:?}");
    admin.add_member(group.id, "bob".into()).await.unwrap();
    let members = admin.list_members(group.id, None).await.unwrap();
    assert_eq!(members.next, None);
    assert_eq!(
        members
            .rows
            .iter()
            .map(|m| m.subject.as_str())
            .collect::<Vec<_>>(),
        ["bob"]
    );
    let listed = admin.list_groups(None).await.unwrap();
    let found = listed.rows.iter().find(|g| g.id == group.id).unwrap();
    assert_eq!(found.members, 1);
    admin.remove_member(group.id, "bob".into()).await.unwrap();
    let members = admin.list_members(group.id, None).await.unwrap();
    assert_eq!(members.rows, []);
    forbidden(&member.create_group("x".into()).await);
    admin.delete_group(group.id).await.unwrap();
}

#[tokio::test]
async fn audit_log_verification_and_export() {
    let Served {
        admin, member, dir, ..
    } = admin_and_member().await;
    let log = admin.audit_log(None, None).await.unwrap();
    assert!(log.next.is_none(), "{log:?}");
    let verdict = admin.verify_log(None).await.unwrap();
    assert!(verdict.ok, "{verdict:?}");
    let path = dir.path().join("audit.jsonl");
    let exported = admin.export_audit(&path).await.unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    assert_eq!(exported.bytes, written.len() as u64);
    assert_eq!(exported.lines, written.lines().count() as u64);
    // Never over an existing file.
    let again = admin.export_audit(&path).await;
    assert!(matches!(again, Err(RemoteError::Local { .. })), "{again:?}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
    forbidden(&member.audit_log(None, None).await);
    forbidden(&member.verify_log(None).await);
}

#[tokio::test]
async fn egress_and_webhooks() {
    let Served { admin, member, .. } = admin_and_member().await;
    let hosts = vec!["hooks.example.com".to_owned()];
    let stored = admin.set_egress(Some(hosts.clone())).await.unwrap();
    assert_eq!(stored, Some(hosts.clone()));
    assert_eq!(admin.egress().await.unwrap(), Some(hosts));
    let bad = admin
        .set_egress(Some(vec!["https://x.example/".into()]))
        .await;
    assert!(bad.is_err(), "{bad:?}");
    forbidden(&member.set_egress(None).await);

    // The test server has no webhook signing key: creating answers 503, which the console
    // shows as such (never as a success).
    let listed = admin.list_webhooks(None).await.unwrap();
    assert_eq!(listed.rows.len(), 0);
    let form = WebhookForm {
        target_url: "https://hooks.example.com/in".into(),
        kinds: vec!["file.created".into()],
        active: None,
    };
    let created = admin.create_webhook(form).await;
    assert!(
        matches!(created, Err(RemoteError::Unavailable { .. })),
        "{created:?}"
    );
    let missing = admin.deliveries(Uuid::from_u128(7), None).await;
    assert!(missing.is_err(), "{missing:?}");
}

#[tokio::test]
async fn hook_components_runs_and_bindings() {
    let Served {
        base,
        admin,
        member,
        dir,
        ..
    } = admin_and_member().await;
    let wasm = dir.path().join("scan.wasm");
    std::fs::write(&wasm, b"\0asm").unwrap();
    let component = admin.upload_hook("scan".into(), &wasm).await.unwrap();
    assert_eq!((component.name.as_str(), component.version), ("scan", 1));
    let listed = admin.list_hooks(None).await.unwrap();
    assert_eq!(listed.rows, std::slice::from_ref(&component));

    let sample = HookSample {
        name: "invoice.json".into(),
        mime_type: "application/json".into(),
        body: "{}".into(),
    };
    admin.test_hook(component.id, sample).await.unwrap();
    let runs = admin.hook_runs(component.id).await.unwrap();
    // One run per phase of the dry run.
    assert_eq!(runs.rows.len(), 2, "{runs:?}");
    assert!(runs.rows.iter().all(|r| r.trigger == "test"), "{runs:?}");
    assert_eq!(runs.next, None);

    let request = CreateHookBindingRequest {
        component_id: component.id,
        trigger: HookBindingTrigger::PreCommit,
        filter: HookBindingFilter::default(),
        priority: 3,
        enabled: true,
        fail_open: false,
    };
    let created = client(&base, ADMIN)
        .create_hook_binding(&request)
        .await
        .unwrap();
    let bindings = admin.list_bindings(None).await.unwrap();
    assert_eq!(bindings.rows.len(), 1);
    let binding = &bindings.rows[0];
    assert_eq!(binding.id, created.id);
    assert_eq!(binding.component, component.id);
    assert_eq!(binding.trigger, "pre_commit");
    assert_eq!(
        (binding.priority, binding.enabled, binding.fail_open),
        (3, true, false)
    );
    let changed = admin
        .change_binding(binding.id, BindingChange::FailOpen(true))
        .await
        .unwrap();
    assert!(changed.fail_open);
    let missing = admin
        .change_binding(Uuid::from_u128(9), BindingChange::FailOpen(true))
        .await;
    assert!(matches!(missing, Err(RemoteError::NotFound)), "{missing:?}");
    forbidden(&member.list_bindings(None).await);
    admin.delete_binding(binding.id).await.unwrap();
    assert_eq!(admin.list_bindings(None).await.unwrap().rows, []);
}

#[tokio::test]
async fn credits_pinning_and_anchoring() {
    let Served { admin, member, .. } = admin_and_member().await;
    let credits = admin.credits(None).await.unwrap();
    assert!(credits.balance.parse::<i128>().is_ok(), "{credits:?}");
    forbidden(&member.credits(None).await);

    // No remote-pinning port in the test server: 503, the token sent once and never read back.
    let pinning = admin
        .set_pinning(PinningForm {
            endpoint: "https://pin.example/psa".into(),
            token: Some("t0ken".into()),
            enabled: true,
        })
        .await;
    assert!(
        matches!(pinning, Err(RemoteError::Unavailable { .. })),
        "{pinning:?}"
    );
    forbidden(&member.pinning().await);

    let anchoring = admin.anchoring().await.unwrap();
    assert!(anchoring.anchors.is_empty(), "{anchoring:?}");
    let stored = admin.set_anchoring(true, 30).await.unwrap();
    assert!(stored.enabled);
    assert_eq!(stored.interval_minutes, 30);
    let read = admin.anchoring().await.unwrap();
    assert_eq!((read.enabled, read.interval_minutes), (true, 30));
    forbidden(&member.set_anchoring(false, 30).await);
}

#[tokio::test]
async fn bucket_aliases_on_a_folder() {
    let Served {
        world,
        base,
        admin,
        member,
        ..
    } = admin_and_member().await;
    let (_, root) = world.shared_drive("Finance", "root").await;
    let folder = CreateFileRequest {
        name: "Invoices".into(),
        parent_id: root.id.as_uuid(),
        kind: CreateKind::Folder,
        shortcut_target_id: None,
        description: None,
    };
    let folder = client(&base, ADMIN)
        .create_file(&folder, None)
        .await
        .unwrap();
    let alias = admin
        .create_alias("invoices".into(), folder.id)
        .await
        .unwrap();
    assert_eq!((alias.name.as_str(), alias.folder), ("invoices", folder.id));
    assert_eq!(alias.created_by, "root");
    let listed = admin.list_aliases(None).await.unwrap();
    assert_eq!(listed.rows, [alias]);
    let taken = admin.create_alias("invoices".into(), folder.id).await;
    assert!(
        matches!(taken, Err(RemoteError::Rejected { status: 409, .. })),
        "{taken:?}"
    );
    forbidden(&member.list_aliases(None).await);
    admin.delete_alias("invoices".into()).await.unwrap();
    assert_eq!(admin.list_aliases(None).await.unwrap().rows, []);
}

#[tokio::test]
async fn access_keys_are_created_listed_and_revoked() {
    let Served {
        world,
        admin,
        member,
        ..
    } = admin_and_member().await;
    // Creating a key needs the tenant's KEK.
    provision_keys(&world).await;
    let new = NewAccessKey {
        kind: KeyKind::Webdav,
        label: "phone".into(),
        read_only: true,
    };
    let created = admin.create_key(new).await.unwrap();
    assert_ne!(created.secret, "");
    assert_eq!(created.key.kind, KeyKind::Webdav);
    assert_eq!(created.key.label, "phone");
    assert!(created.key.read_only);
    let listed = admin.list_keys(None).await.unwrap();
    assert_eq!(listed.rows, std::slice::from_ref(&created.key));
    // Keys are the caller's own: the member sees none of the admin's.
    assert_eq!(member.list_keys(None).await.unwrap().rows, []);
    admin.revoke_key(created.key.id.clone()).await.unwrap();
    assert_eq!(admin.list_keys(None).await.unwrap().rows, []);
    let unknown = admin.revoke_key("RDKAAAAAAAAAAAAAAAAA".into()).await;
    assert!(matches!(unknown, Err(RemoteError::NotFound)), "{unknown:?}");

    // Sites need the publishing layer, which this test server leaves out: the list is empty.
    assert_eq!(admin.list_sites(None).await.unwrap().rows, []);
}

#[tokio::test]
async fn home_tiles_read_the_jobs_backlog_and_key_health() {
    use crate::remote::http::test_server::serve_as;
    let (remote, _dir) = serve_as(ADMIN).await;
    let jobs = remote.jobs_health().await.unwrap();
    assert_eq!((jobs.dead, jobs.dead_more), (0, false));
    assert_eq!((jobs.queued, jobs.queued_more), (0, false));
    assert_eq!(jobs.oldest_queued, None);

    let (member, _dir) = serve_as(MEMBER).await;
    assert!(matches!(
        member.jobs_health().await,
        Err(RemoteError::Forbidden { .. })
    ));
    assert!(matches!(
        member.keys_health().await,
        Err(RemoteError::Forbidden { .. })
    ));
}

#[tokio::test]
async fn usage_shows_the_plan_and_sets_and_clears_a_users_cap() {
    use crate::remote::UsageFigure;

    let Served {
        world,
        admin,
        member,
        ..
    } = admin_and_member().await;
    world.join("alice").await;
    world.uow.shared_state().lock().await.usage.limit_tenant(
        world.tenant(),
        Some(100 << 30),
        time::OffsetDateTime::now_utc(),
    );
    let overview = admin.usage_overview().await.unwrap();
    let tenant = UsageFigure {
        limit: Some(100 << 30),
        ..UsageFigure::default()
    };
    assert_eq!(overview.usage.tenant, tenant);
    assert_eq!(overview.plan_status, "fallback");
    assert_eq!(overview.override_bytes, None);

    let alice = admin.set_cap("alice".into(), 20 << 30).await.unwrap();
    assert_eq!(
        (alice.subject.as_str(), alice.cap),
        ("alice", Some(20 << 30))
    );
    let listed = admin.list_user_usage(None).await.unwrap().rows;
    assert!(listed.contains(&alice), "{listed:?}");
    admin.clear_cap("alice".into()).await.unwrap();
    let listed = admin.list_user_usage(None).await.unwrap().rows;
    assert!(listed.iter().all(|user| user.cap.is_none()), "{listed:?}");
    let stranger = admin.set_cap("nobody".into(), 1).await;
    assert!(
        matches!(stranger, Err(RemoteError::Rejected { status: 422, .. })),
        "{stranger:?}"
    );
    admin.refresh_plan().await.unwrap();

    forbidden(&member.usage_overview().await);
    forbidden(&member.list_user_usage(None).await);
    forbidden(&member.set_cap("alice".into(), 1).await);
}

/// Alice's personal drive with a file in two versions, for the retention tests.
async fn kept_drive(world: &FakeWorld) -> (Uuid, Uuid, Uuid) {
    use rustdrive_application::usecases::upload::target_from;
    use rustdrive_application::usecases::upload::testing::{upload_bytes, upload_to};
    provision_keys(world).await;
    world.join("alice").await;
    let (_, root) = world.personal_drive("alice").await;
    let alice = world.ctx("alice");
    let file = upload_bytes(world, &alice, root.id, "a.txt", b"0123456789").await;
    let target = target_from(None, None, Some(file.node.id)).unwrap();
    upload_to(world, &alice, target, b"abcdefghij").await;
    (
        root.id.as_uuid(),
        file.node.id.as_uuid(),
        file.version.id.as_uuid(),
    )
}

#[tokio::test]
async fn a_shorter_policy_is_previewed_confirmed_and_cancelled() {
    use crate::remote::admin::types::{
        PolicyChange, PolicyOutcome, PolicyScope, Rules, Source, TrashPeriod,
    };
    let Served {
        world,
        admin,
        member,
        ..
    } = admin_and_member().await;
    let (root, file, _) = kept_drive(&world).await;
    let organization = PolicyScope::Organization;

    let listed = admin.list_policies().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].rules, Rules::default());
    assert_eq!(listed[0].effective.trash.source, Source::Installation);

    let rules = Rules {
        trash: Some(TrashPeriod::Forever),
        keep_last: Some(1),
        keep_days: None,
    };
    let unconfirmed = PolicyChange {
        scope: organization,
        rules,
        token: None,
    };
    let refused = admin.put_policy(unconfirmed.clone()).await.unwrap();
    assert_eq!(refused, PolicyOutcome::PreviewAgain);

    let preview = admin.preview_policy(organization, rules).await.unwrap();
    assert!(preview.shortens);
    assert_eq!((preview.due.versions, preview.due.version_bytes), (1, 10));
    assert!(preview.expires_at.is_some());
    let confirmed = PolicyChange {
        token: preview.token,
        ..unconfirmed
    };
    let PolicyOutcome::Stored(stored) = admin.put_policy(confirmed).await.unwrap() else {
        panic!("the preview was just made");
    };
    let waiting = stored.waiting.expect("it waits");
    assert_eq!((waiting.rules, waiting.by.as_str()), (rules, "root"));
    assert_eq!(waiting.effective_at, preview.effective_at);
    assert_eq!(stored.rules, Rules::default(), "the old rules still apply");
    admin.cancel_policy_change(organization).await.unwrap();
    let again = admin.cancel_policy_change(organization).await;
    assert!(matches!(again, Err(RemoteError::NotFound)), "{again:?}");

    // A longer period applies at once, and a folder names where its values come from.
    let longer = PolicyChange {
        scope: PolicyScope::Folder(root),
        rules: Rules {
            trash: Some(TrashPeriod::Days(90)),
            ..Rules::default()
        },
        token: None,
    };
    let stored = admin.put_policy(longer.clone()).await.unwrap();
    assert!(matches!(stored, PolicyOutcome::Stored(p) if p.rules == longer.rules));
    let folder = admin.policy(longer.scope).await.unwrap();
    assert_eq!(folder.effective.trash.source, Source::Policy(longer.scope));
    assert!(admin.policy(PolicyScope::Folder(file)).await.is_err());

    forbidden(&member.list_policies().await);
    forbidden(&member.preview_policy(organization, rules).await);
}

#[tokio::test]
async fn a_hold_is_placed_extended_and_lifted_and_its_refusals_do_not_name_it() {
    use crate::remote::admin::types::{HoldOn, NewHold};
    let Served {
        world,
        admin,
        member,
        ..
    } = admin_and_member().await;
    let (root, file, version) = kept_drive(&world).await;

    let new = NewHold {
        name: "Case 7".into(),
        reason: "dispute".into(),
        targets: vec![HoldOn::Node(file)],
    };
    let placed = admin.place_hold(new.clone()).await.unwrap();
    assert_eq!((placed.added, placed.hold.targets), (1, 1));
    assert_eq!(placed.partly_deleted, []);
    let hold = placed.hold.id;

    // The one deletion the console offers, a blob's shred, is refused without naming the hold.
    let refused = admin.shred(Shred::Blob { version }).await.unwrap_err();
    assert_eq!(
        refused.to_string(),
        "this content is kept by your organization's retention rules (HTTP 409)"
    );

    let more = vec![HoldOn::Node(root), HoldOn::User("alice".into())];
    let extended = admin.add_hold_targets(hold, more).await.unwrap();
    assert_eq!((extended.added, extended.hold.targets), (2, 3));
    let targets = admin.hold_targets(hold, None).await.unwrap().rows;
    let kinds: Vec<_> = targets.iter().map(|held| held.target.kind).collect();
    assert_eq!(targets.len(), 3);
    for kind in ["file", "drive", "user"] {
        assert!(kinds.contains(&kind), "{kinds:?}");
    }
    assert!(targets.iter().any(|held| held.target.id == "alice"));

    let lift = |name: &str| admin.lift_hold(hold, name.into(), "settled".into());
    assert!(matches!(
        lift("case 7").await,
        Err(RemoteError::Rejected { status: 400, .. })
    ));
    let lifted = lift("Case 7").await.unwrap();
    assert_eq!(lifted.lifted.unwrap().reason, "settled");
    assert_eq!(admin.list_holds(false, None).await.unwrap().rows, []);
    assert_eq!(admin.list_holds(true, None).await.unwrap().rows.len(), 1);

    forbidden(&member.list_holds(false, None).await);
    forbidden(&member.place_hold(new).await);
}
