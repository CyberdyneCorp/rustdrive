//! The WebDAV endpoint over the fakes, with app passwords from the fake authenticator.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    dead_code,
    reason = "test support shared by several test binaries"
)]

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::header::{AUTHORIZATION, CONTENT_LENGTH};
use axum::http::{HeaderMap, Request, StatusCode, request};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use http_body_util::BodyExt;
use rustdrive_application::Settings;
use rustdrive_application::credentials::{CredentialScope, Principal};
use rustdrive_application::fakes::{FakeCredentialAuthenticator, FakeWorld};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::upload::testing::provision_keys;
use rustdrive_domain::{CredentialSecret, EventKind, KeyId, Node, NodeId};
use rustdrive_webdav::{DavGateway, DavSettings, router};
use tower::ServiceExt;

pub struct Dav {
    pub world: FakeWorld,
    pub auth: Arc<FakeCredentialAuthenticator>,
    app: Router,
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Reply {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The `href`s of a multi-status body, in order.
    pub fn hrefs(&self) -> Vec<String> {
        let text = self.text();
        text.split("href>")
            .skip(1)
            .step_by(2)
            .map(|s| s.trim_end_matches("</D:").trim_end_matches('<').to_owned())
            .collect()
    }
}

impl Dav {
    /// Plain HTTP allowed, the seeded tenant's keys provisioned.
    pub async fn new() -> Self {
        Self::with(FakeWorld::new(), |_| {}).await
    }

    pub async fn with(world: FakeWorld, settings: impl FnOnce(&mut Settings)) -> Self {
        Self::with_window(world, settings, 30).await
    }

    /// Like [`Self::with`] with `dav.safe_save_window_seconds` set to `window`.
    pub async fn with_window(
        mut world: FakeWorld,
        settings: impl FnOnce(&mut Settings),
        window: u64,
    ) -> Self {
        settings(&mut world.services.settings);
        provision_keys(&world).await;
        let auth = Arc::new(FakeCredentialAuthenticator::default());
        let gateway = DavGateway::new(
            Arc::new(TenantRouter::single(world.services.clone())),
            auth.clone(),
            DavSettings {
                allow_insecure_http: true,
                max_lock_seconds: 3600,
                safe_save_window_seconds: window,
            },
        );
        Self {
            world,
            auth,
            app: router(gateway),
        }
    }

    /// Like [`Self::new`] in production mode, trusting proxies in 10.0.0.0/8.
    pub async fn production() -> Self {
        let world = FakeWorld::new();
        provision_keys(&world).await;
        let auth = Arc::new(FakeCredentialAuthenticator::default());
        let settings = DavSettings {
            allow_insecure_http: false,
            max_lock_seconds: 3600,
            safe_save_window_seconds: 30,
        };
        let gateway = DavGateway::new(
            Arc::new(TenantRouter::single(world.services.clone())),
            auth.clone(),
            settings,
        )
        .trusting(vec!["10.0.0.0/8".parse().unwrap()]);
        Self {
            world,
            auth,
            app: router(gateway),
        }
    }

    /// The `Authorization` header of an app password of `subject` with `scope`.
    pub fn login(&self, subject: &str, scope: CredentialScope) -> String {
        self.issue(self.world.principal(subject, scope))
    }

    /// Like [`Self::login`] with a key ID of its own, for a second credential of `subject`.
    pub fn login_with_key(&self, subject: &str, scope: CredentialScope, seed: u8) -> String {
        let mut principal = self.world.principal(subject, scope);
        principal.key_id = KeyId::generate(&[seed; KeyId::RANDOM_BYTES]);
        self.issue(principal)
    }

    pub fn issue(&self, principal: Principal) -> String {
        let seed = principal
            .key_id
            .as_str()
            .bytes()
            .fold(7u8, u8::wrapping_add);
        let password =
            CredentialSecret::app_password(&[seed; CredentialSecret::APP_PASSWORD_BYTES]);
        let basic = STANDARD.encode(format!(
            "{}:{}",
            principal.key_id.as_str(),
            password.expose()
        ));
        self.auth.issue(principal, password);
        format!("Basic {basic}")
    }

    pub async fn send(&self, req: Request<Body>) -> Reply {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            headers,
            body,
        }
    }

    /// The live node named `name` (the first, if several).
    pub async fn node(&self, name: &str) -> Node {
        self.nodes(name).await.into_iter().next().expect("node")
    }

    pub async fn nodes(&self, name: &str) -> Vec<Node> {
        let state = self.world.uow.state().await;
        state
            .tree
            .nodes
            .values()
            .filter(|n| n.name.as_str() == name && !n.is_trashed())
            .cloned()
            .collect()
    }

    pub async fn get_node(&self, id: NodeId) -> Node {
        self.world.uow.state().await.tree.nodes[&id].clone()
    }

    pub async fn version_count(&self, node: NodeId) -> usize {
        let state = self.world.uow.state().await;
        state
            .versions
            .versions
            .values()
            .filter(|v| v.node == node)
            .count()
    }

    pub async fn events(&self, kind: EventKind) -> usize {
        self.world.uow.events_of(kind).await.len()
    }
}

pub fn req(method: &str, uri: &str, auth: &str) -> request::Builder {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(AUTHORIZATION, auth)
}

pub fn put(uri: &str, auth: &str, data: &[u8]) -> Request<Body> {
    req("PUT", uri, auth)
        .header(CONTENT_LENGTH, data.len())
        .body(Body::from(data.to_vec()))
        .unwrap()
}

pub fn propfind(uri: &str, auth: &str, depth: &str) -> Request<Body> {
    req("PROPFIND", uri, auth)
        .header("depth", depth)
        .body(Body::empty())
        .unwrap()
}

pub fn empty(method: &str, uri: &str, auth: &str) -> Request<Body> {
    req(method, uri, auth).body(Body::empty()).unwrap()
}

/// `method` from `from` to `to` (MOVE, COPY).
pub fn transfer(method: &str, from: &str, to: &str, auth: &str) -> Request<Body> {
    req(method, from, auth)
        .header("destination", to)
        .body(Body::empty())
        .unwrap()
}

/// `req` as if it arrived from `peer`.
pub fn from_peer(mut req: Request<Body>, peer: &str) -> Request<Body> {
    let addr = SocketAddr::new(peer.parse().unwrap(), 40000);
    req.extensions_mut().insert(ConnectInfo(addr));
    req
}

/// `len` bytes of a repeating, position-dependent pattern.
pub fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| {
            u8::try_from(i % 251)
                .unwrap()
                .wrapping_mul(31)
                .wrapping_add(seed)
        })
        .collect()
}
