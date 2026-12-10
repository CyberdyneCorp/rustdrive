use std::net::{IpAddr, Ipv4Addr};

use rustdrive_domain::shard::ShardId;
use rustdrive_domain::{CredentialKind, Role, Scope, Timestamp};

use super::*;
use crate::fakes::{FakeRoleDirectory, FakeWorld};
use crate::ports::Wake;
use crate::uow::UnitOfWork as _;
use crate::usecases::access_keys::{NewAccessKey, create_access_key, revoke_access_key};
use crate::usecases::download::testing::provision_keys;

const BURST: u32 = 3;

fn settings(cache_ttl: Duration) -> CredentialSettings {
    CredentialSettings {
        cache_ttl,
        failed_auth: Rate {
            burst: BURST,
            per: Duration::from_mins(5),
        },
    }
}

struct Setup {
    world: FakeWorld,
    roles: Arc<FakeRoleDirectory>,
    verifier: CredentialVerifier,
}

async fn setup_with(cache_ttl: Duration) -> Setup {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let roles = Arc::new(FakeRoleDirectory::default());
    let verifier = CredentialVerifier::new(&world.services, roles.clone(), settings(cache_ttl));
    Setup {
        world,
        roles,
        verifier,
    }
}

async fn setup() -> Setup {
    setup_with(Duration::from_mins(1)).await
}

impl Setup {
    /// Another node on the same database.
    fn node(&self) -> CredentialVerifier {
        let settings = settings(Duration::from_mins(1));
        CredentialVerifier::new(&self.world.services, self.roles.clone(), settings)
    }

    async fn issue(
        &self,
        kind: CredentialKind,
        adjust: impl FnOnce(&mut NewAccessKey),
    ) -> (Presented, CredentialSecret) {
        let mut cmd = NewAccessKey {
            kind,
            label: "test".into(),
            read_only: false,
            root: None,
            expires_at: None,
        };
        adjust(&mut cmd);
        let alice = self.world.ctx("alice");
        let created = create_access_key(&self.world.services, &alice, cmd)
            .await
            .unwrap();
        (
            presented(created.credential.key_id.as_str()),
            created.secret,
        )
    }

    async fn last_used(&self, presented: &Presented) -> Option<Timestamp> {
        let mut tx = self.world.uow.begin().await.unwrap();
        let key = KeyId::parse(presented.key_id.as_str()).unwrap();
        tx.credentials()
            .get(self.world.tenant(), &key)
            .await
            .unwrap()
            .and_then(|c| c.last_used_at)
    }
}

fn presented(key: &str) -> Presented {
    Presented {
        key_id: key.to_owned(),
        client_ip: Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7))),
    }
}

fn wrong() -> CredentialSecret {
    CredentialSecret::presented("not the password")
}

fn code<T: fmt::Debug>(result: Result<T, AppError>) -> ErrorCode {
    result.unwrap_err().code()
}

#[tokio::test]
async fn an_s3_key_gives_its_secret_and_principal() {
    let s = setup().await;
    let (p, secret) = s.issue(CredentialKind::S3, |c| c.read_only = true).await;
    let found = s.verifier.s3_secret(&p).await.unwrap();
    assert!(secrets::same_secret(&found, &secret));
    let principal = s.verifier.s3_principal(&p).await.unwrap();
    assert_eq!(principal.ctx.tenant, s.world.tenant());
    assert_eq!(principal.ctx.subject.as_str(), "alice");
    assert!(principal.ctx.roles.contains(&Role::Member));
    assert!(principal.scope.read_only);
    assert!(!principal.ctx.has_scope(Scope::Write));
    assert_eq!(principal.key_id.as_str(), p.key_id);
    assert_eq!(s.last_used(&p).await, Some(s.world.clock.now()));
}

#[tokio::test]
async fn an_app_password_gives_its_principal_and_nothing_else_does() {
    let s = setup().await;
    let (p, password) = s.issue(CredentialKind::Webdav, |_| {}).await;
    let principal = s.verifier.basic(&p, &password).await.unwrap();
    assert_eq!(principal.ctx.subject.as_str(), "alice");
    let unauthenticated = ErrorCode::Unauthenticated;
    assert_eq!(code(s.verifier.basic(&p, &wrong()).await), unauthenticated);
    assert_eq!(
        code(s.verifier.s3_secret(&p).await),
        unauthenticated,
        "not S3"
    );

    let (s3, secret) = s.issue(CredentialKind::S3, |_| {}).await;
    assert_eq!(code(s.verifier.basic(&s3, &secret).await), unauthenticated);
    for bad in ["", "RDKAAAAAAAAAAAAAAAAA", "alice@example.com"] {
        // From an unknown address: the per-address limit already counted three failures.
        let p = Presented {
            client_ip: None,
            ..presented(bad)
        };
        let err = code(s.verifier.s3_secret(&p).await);
        assert_eq!(err, unauthenticated, "{bad:?}");
    }
}

#[tokio::test]
async fn a_verified_password_skips_argon2id_until_the_cache_expires() {
    let s = setup().await;
    let (p, password) = s.issue(CredentialKind::Webdav, |_| {}).await;
    let checks = &s.world.services.settings.links.password_checks;
    s.verifier.basic(&p, &password).await.unwrap();
    let runs = checks.runs();
    s.verifier.basic(&p, &password).await.unwrap();
    assert_eq!(checks.runs(), runs, "served from the cache");
    assert!(s.verifier.basic(&p, &wrong()).await.is_err());
    assert_eq!(checks.runs(), runs + 1, "a wrong password is checked");

    let uncached = setup_with(Duration::ZERO).await;
    let (p, password) = uncached.issue(CredentialKind::Webdav, |_| {}).await;
    let checks = &uncached.world.services.settings.links.password_checks;
    uncached.verifier.basic(&p, &password).await.unwrap();
    let runs = checks.runs();
    uncached.verifier.basic(&p, &password).await.unwrap();
    assert_eq!(checks.runs(), runs + 1);
}

#[tokio::test]
async fn an_expired_credential_is_refused_even_when_cached() {
    let s = setup().await;
    let expiry = s.world.clock.now() + time::Duration::minutes(10);
    let (p, _) = s
        .issue(CredentialKind::S3, |c| c.expires_at = Some(expiry))
        .await;
    s.verifier.s3_principal(&p).await.unwrap();
    s.world.clock.advance(Duration::from_mins(10));
    let err = code(s.verifier.s3_principal(&p).await);
    assert_eq!(err, ErrorCode::Unauthenticated);
}

#[tokio::test]
async fn a_key_revoked_on_one_node_fails_on_another_at_its_next_request() {
    let s = setup().await;
    let (node_a, node_b) = (s.node(), s.node());
    let mut follower_b = node_b
        .revocation_follower(&ShardId::single())
        .expect("the verifier's shard");
    follower_b.on_wake(Wake::Resync).await.unwrap();
    let (p, password) = s.issue(CredentialKind::Webdav, |_| {}).await;
    node_a.basic(&p, &password).await.unwrap();
    node_b.basic(&p, &password).await.unwrap();

    let alice = s.world.ctx("alice");
    revoke_access_key(&s.world.services, &alice, &p.key_id)
        .await
        .unwrap();
    let seq = {
        let mut tx = s.world.uow.begin().await.unwrap();
        tx.event_reader().safe_watermark().await.unwrap()
    };
    // Node B is woken by the bus (LISTEN/NOTIFY in production).
    follower_b.on_wake(Wake::Committed(seq)).await.unwrap();
    let err = code(node_b.basic(&p, &password).await);
    assert_eq!(err, ErrorCode::Unauthenticated);
}

#[tokio::test]
async fn the_role_directory_decides_and_never_fails_open() {
    let s = setup().await;
    let (p, _) = s.issue(CredentialKind::S3, |_| {}).await;
    s.roles.set(s.world.tenant(), "alice", &[Role::Admin]);
    let principal = s.verifier.s3_principal(&p).await.unwrap();
    assert!(principal.ctx.roles.contains(&Role::Admin));
    assert!(
        !principal.ctx.has_scope(Scope::Admin),
        "never the admin scope"
    );

    s.roles.set(s.world.tenant(), "alice", &[]);
    let err = code(s.verifier.s3_principal(&p).await);
    assert_eq!(err, ErrorCode::Unauthenticated, "no role in the tenant");
    s.roles.go_down();
    let err = code(s.verifier.s3_principal(&p).await);
    assert_eq!(err, ErrorCode::Unavailable);
}

#[tokio::test]
async fn last_used_is_written_at_most_once_a_minute() {
    let s = setup().await;
    let (p, _) = s.issue(CredentialKind::S3, |_| {}).await;
    assert_eq!(s.last_used(&p).await, None);
    let first = s.world.clock.now();
    s.verifier.s3_principal(&p).await.unwrap();
    assert_eq!(s.last_used(&p).await, Some(first));
    s.world.clock.advance(Duration::from_secs(30));
    s.node().s3_principal(&p).await.unwrap();
    let throttled = s.last_used(&p).await;
    assert_eq!(throttled, Some(first), "the store throttles across nodes");
    s.world.clock.advance(Duration::from_secs(31));
    s.node().s3_principal(&p).await.unwrap();
    assert_eq!(s.last_used(&p).await, Some(s.world.clock.now()));
}

#[tokio::test]
async fn wrong_passwords_are_limited_per_key_then_429() {
    let s = setup_with(Duration::ZERO).await;
    let (p, password) = s.issue(CredentialKind::Webdav, |_| {}).await;
    for _ in 0..BURST {
        s.verifier.basic(&p, &password).await.unwrap();
    }
    for _ in 0..BURST {
        let err = code(s.verifier.basic(&p, &wrong()).await);
        assert_eq!(err, ErrorCode::Unauthenticated);
    }
    let err = s.verifier.basic(&p, &password).await.unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::RateLimited,
        "even the right password"
    );
    assert!(err.retry_after().is_some());
    s.world.clock.advance(Duration::from_mins(5));
    s.verifier.basic(&p, &password).await.unwrap();
}

#[tokio::test]
async fn failures_are_limited_per_client_address_across_keys() {
    let s = setup().await;
    let (p, password) = s.issue(CredentialKind::Webdav, |_| {}).await;
    for n in 0..BURST {
        let unknown = presented(&format!("RDKAAAAAAAAAAAAAAAA{}", n + 2));
        assert!(s.verifier.basic(&unknown, &wrong()).await.is_err());
    }
    let err = code(s.verifier.basic(&p, &password).await);
    assert_eq!(err, ErrorCode::RateLimited, "same address");
    let elsewhere = Presented {
        client_ip: Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1))),
        ..p
    };
    s.verifier.basic(&elsewhere, &password).await.unwrap();
}

#[tokio::test]
async fn s3_signature_failures_and_unknown_keys_count() {
    let s = setup().await;
    let (p, _) = s.issue(CredentialKind::S3, |_| {}).await;
    for _ in 0..BURST {
        s.verifier.s3_secret(&p).await.unwrap();
        s.verifier.s3_signature_failed(&p).await.unwrap();
    }
    let err = code(s.verifier.s3_secret(&p).await);
    assert_eq!(err, ErrorCode::RateLimited);

    let unknown = Presented {
        client_ip: None,
        ..presented("RDKAAAAAAAAAAAAAAAAA")
    };
    for _ in 0..BURST {
        let err = code(s.verifier.s3_secret(&unknown).await);
        assert_eq!(err, ErrorCode::Unauthenticated);
    }
    let err = code(s.verifier.s3_secret(&unknown).await);
    assert_eq!(err, ErrorCode::RateLimited, "unknown keys count too");
}
