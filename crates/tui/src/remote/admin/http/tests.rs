//! The admin area over HTTP against the in-process `/v1` router over the application's fakes:
//! each screen's calls as a tenant admin, and the server's refusal (403) of a member.

use std::path::Path;
use std::sync::Arc;

use rustdrive_application::fakes::FakeWorld;
use rustdrive_client::auth::{FileTokenStore, Session, TokenSet, TokenStore};
use rustdrive_client::resume::ResumeCache;
use uuid::Uuid;

use crate::remote::admin::types::{BindingChange, JobQuery, PinningForm, WebhookForm};
use crate::remote::http::test_server::{ADMIN, MEMBER, serve};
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
async fn jobs_and_keys() {
    let Served { admin, member, .. } = admin_and_member().await;
    let jobs = admin.list_jobs(JobQuery::default()).await.unwrap();
    assert!(jobs.next.is_none(), "{jobs:?}");
    forbidden(&member.list_jobs(JobQuery::default()).await);
    forbidden(&member.key_status().await);
    // A mismatched tenant confirmation is refused by the server and shreds nothing.
    let wrong = admin
        .shred(crate::remote::admin::types::Shred::Tenant {
            confirm: Uuid::from_u128(1),
        })
        .await;
    assert!(wrong.is_err(), "{wrong:?}");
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
    let members = admin.list_members(group.id).await.unwrap();
    assert_eq!(
        members
            .iter()
            .map(|m| m.subject.as_str())
            .collect::<Vec<_>>(),
        ["bob"]
    );
    let listed = admin.list_groups(None).await.unwrap();
    let found = listed.rows.iter().find(|g| g.id == group.id).unwrap();
    assert_eq!(found.members, 1);
    admin.remove_member(group.id, "bob".into()).await.unwrap();
    assert_eq!(admin.list_members(group.id).await.unwrap().len(), 0);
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
async fn hooks_credits_pinning_aliases_keys_and_sites() {
    let Served { admin, member, .. } = admin_and_member().await;
    assert_eq!(admin.list_hooks(None).await.unwrap().rows.len(), 0);
    assert_eq!(admin.list_bindings().await.unwrap().len(), 0);
    let missing = admin
        .change_binding(Uuid::from_u128(9), BindingChange::FailOpen(true))
        .await;
    assert!(matches!(missing, Err(RemoteError::NotFound)), "{missing:?}");
    forbidden(&member.list_bindings().await);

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

    let aliases = admin.list_aliases(None).await.unwrap();
    assert_eq!(aliases.rows.len(), 0);
    forbidden(&member.list_aliases(None).await);

    // Creating a key needs the tenant's KEK, which the test server's tenant lacks; listing and
    // revoking go through.
    assert_eq!(admin.list_keys(None).await.unwrap().rows.len(), 0);
    assert_eq!(member.list_keys(None).await.unwrap().rows.len(), 0);
    let unknown = admin.revoke_key("RDKAAAAAAAAAAAAAAAAA".into()).await;
    assert!(matches!(unknown, Err(RemoteError::NotFound)), "{unknown:?}");

    let sites = admin.list_sites(None).await.unwrap();
    assert_eq!(sites.rows.len(), 0);
}
