//! The S3 read surface over the fakes (tasks 2.1 to 2.3): `ListBuckets`, `HeadBucket`,
//! `GetBucketLocation`, `ListObjectsV2` and `GetObject`/`HeadObject`, through real `SigV4`
//! signatures and the fake credential authenticator (until W2-CREDS wires the real one). Runs
//! against either authorization fake (`RUSTDRIVE_TEST_AUTHZ=rebac`).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod buckets;
mod list;
mod objects;
mod presigned;
mod sign;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, Response, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::credentials::{CredentialScope, Principal};
use rustdrive_application::fakes::{FakeCredentialAuthenticator, FakeWorld};
use rustdrive_application::ports::{Clock, IdGen};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::{RequestContext, UnitOfWork};
use rustdrive_domain::{
    BucketAlias, CredentialSecret, DriveSlug, EventKind, KeyId, NewNode, Node, NodeId, NodeKind,
    NodeName, SubjectId,
};
use rustdrive_s3::{S3Gateway, S3Settings, router};
use tower::ServiceExt;

pub use sign::Signed;

/// A gateway over a fresh world, with Alice's unrestricted key issued.
#[derive(Debug)]
pub struct Harness {
    pub world: FakeWorld,
    pub app: axum::Router,
    pub authenticator: Arc<FakeCredentialAuthenticator>,
    pub alice: Signed,
    /// Alice's personal drive root.
    pub root: Node,
}

#[derive(Debug)]
pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// The text of every `<tag>` element, in order.
    pub fn all(&self, tag: &str) -> Vec<String> {
        let text = self.text();
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        text.split(&open)
            .skip(1)
            .filter_map(|rest| rest.split_once(&close).map(|(v, _)| v.to_owned()))
            .collect()
    }

    pub fn one(&self, tag: &str) -> Option<String> {
        self.all(tag).into_iter().next()
    }
}

impl Harness {
    pub async fn new() -> Self {
        Self::with_gateway(|g| g).await
    }

    pub async fn with_gateway(configure: impl FnOnce(S3Gateway) -> S3Gateway) -> Self {
        Self::over(FakeWorld::new(), configure).await
    }

    pub async fn over(world: FakeWorld, configure: impl FnOnce(S3Gateway) -> S3Gateway) -> Self {
        world.join("alice").await;
        let (_, root) = world.personal_drive("alice").await;
        let authenticator = Arc::new(FakeCredentialAuthenticator::default());
        let principal = world.principal("alice", CredentialScope::UNRESTRICTED);
        let alice = issue(&authenticator, principal, 7);
        let gateway = S3Gateway::new(
            Arc::new(TenantRouter::single(world.services.clone())),
            authenticator.clone(),
            S3Settings {
                region: sign::REGION.into(),
                ..S3Settings::default()
            },
        );
        Self {
            app: router(configure(gateway)),
            world,
            authenticator,
            alice,
            root,
        }
    }

    /// Issues a key for `subject` with `scope`; `seed` makes its key ID distinct.
    pub fn key(&self, subject: &str, scope: CredentialScope, seed: u8) -> Signed {
        let principal = self.world.principal(subject, scope);
        issue(&self.authenticator, principal, seed)
    }

    pub async fn send(&self, req: Request<Body>) -> Reply {
        let res: Response<Body> = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        Reply {
            status,
            headers,
            body,
        }
    }

    pub async fn get(&self, key: &Signed, path: &str, query: &[(&str, &str)]) -> Reply {
        self.send(key.request("GET", path, query, &[])).await
    }

    pub async fn add(&self, parent: &Node, name: &str, kind: NodeKind) -> Node {
        let new = NewNode {
            id: NodeId::from_uuid(self.world.ids.next()),
            kind,
            name: NodeName::parse(name).unwrap(),
            created_by: SubjectId::new("alice"),
            at: self.world.clock.now(),
        };
        let node = Node::child_of(parent, new, self.world.services.settings.max_depth).unwrap();
        let mut tx = self.world.uow.begin().await.unwrap();
        tx.tree().insert(&node).await.unwrap();
        tx.commit().await.unwrap();
        node
    }

    pub async fn alias(&self, name: &str, folder: &Node) {
        let alias = BucketAlias {
            tenant: self.world.tenant(),
            name: DriveSlug::parse(name).unwrap(),
            node: folder.id,
            created_by: SubjectId::new("root"),
            created_at: self.world.clock.now(),
        };
        let mut tx = self.world.uow.begin().await.unwrap();
        assert!(tx.bucket_aliases().insert(&alias).await.unwrap());
        tx.commit().await.unwrap();
    }

    pub async fn denials(&self) -> Vec<rustdrive_domain::Event> {
        self.world.uow.events_of(EventKind::AuthzDenied).await
    }

    pub fn alice_ctx(&self) -> RequestContext {
        self.world.ctx("alice")
    }
}

fn issue(authenticator: &FakeCredentialAuthenticator, principal: Principal, seed: u8) -> Signed {
    let principal = Principal {
        key_id: KeyId::generate(&[seed; KeyId::RANDOM_BYTES]),
        ..principal
    };
    let secret = CredentialSecret::s3(&[seed; CredentialSecret::S3_BYTES]);
    let signed = Signed::new(principal.key_id.as_str(), secret.expose());
    authenticator.issue(principal, secret);
    signed
}

/// `req` as if it arrived over a connection from `peer`.
pub fn from_peer(mut req: Request<Body>, peer: &str) -> Request<Body> {
    let addr: SocketAddr = format!("{peer}:5000").parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    req
}
