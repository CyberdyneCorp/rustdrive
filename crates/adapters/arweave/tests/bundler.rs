//! The `bundler` transport against an in-process Turbo-compatible stub (task 3.9), the
//! GraphQL status of bundled items, and the egress rules on the adapter's requests
//! (`ssrf_arweave_*`, run by `ssrf.yml`).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod common;

use std::io;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use bytes::Bytes;
use futures::StreamExt;
use rustdrive_application::error::ErrorCode;
use rustdrive_application::fakes::FakeBlobStore;
use rustdrive_application::ports::blob_store::ByteStream;
use rustdrive_application::ports::{
    ArweavePort, BlobStore, DataItem, ItemData, ItemStatus, Submission, Tag,
};
use rustdrive_application::publishing::CiphertextSource;
use rustdrive_arweave::{ArweaveAdapter, ArweaveSettings, Transport, ans104};
use rustdrive_domain::ArweaveId;
use rustdrive_egress::{EgressGuard, EgressSettings, Resolver};
use serde_json::json;

use common::{relaxed_egress, wallet};

/// One upload the stub received.
#[derive(Debug, Clone)]
struct Upload {
    content_type: Option<String>,
    content_length: Option<String>,
    body: Bytes,
}

#[derive(Debug, Clone, Default)]
struct Stub {
    uploads: Arc<Mutex<Vec<Upload>>>,
    /// Answer this ID instead of the item's.
    wrong_id: bool,
    /// Answer every upload with a redirect here.
    redirect: Option<String>,
}

impl Stub {
    fn uploads(&self) -> Vec<Upload> {
        self.uploads.lock().unwrap().clone()
    }
}

async fn upload(State(stub): State<Stub>, headers: HeaderMap, body: Bytes) -> Response {
    let text = |name| {
        headers
            .get(name)
            .map(|v: &header::HeaderValue| v.to_str().unwrap().to_owned())
    };
    stub.uploads.lock().unwrap().push(Upload {
        content_type: text(header::CONTENT_TYPE),
        content_length: text(header::CONTENT_LENGTH),
        body: body.clone(),
    });
    if let Some(location) = &stub.redirect {
        return (StatusCode::FOUND, [(header::LOCATION, location.clone())]).into_response();
    }
    let Ok(id) = ans104::verify(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let id = if stub.wrong_id {
        "w".repeat(43)
    } else {
        id.to_string()
    };
    axum::Json(json!({ "id": id, "owner": "stub" })).into_response()
}

/// The ID made of 43 copies of `c`.
fn id_of(c: char) -> ArweaveId {
    ArweaveId::parse(c.to_string().repeat(43)).unwrap()
}

/// Items this stub received were mined at height 10. Other IDs follow their first character:
/// `n` unknown, `p` not mined yet, anything else mined at height 10. (A received item's ID is
/// a randomized RSA-PSS signature, so it may start with any character.)
async fn graphql(
    State(stub): State<Stub>,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> axum::Json<serde_json::Value> {
    let received: Vec<String> = stub
        .uploads()
        .iter()
        .filter_map(|upload| ans104::parse(&upload.body).ok())
        .map(|item| item.id().as_str().to_owned())
        .collect();
    let ids = body["variables"]["ids"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let edges: Vec<_> = ids
        .iter()
        .map(|id| id.as_str().unwrap())
        .filter(|id| received.iter().any(|r| r == id) || !id.starts_with('n'))
        .map(|id| {
            let mined = received.iter().any(|r| r == id) || !id.starts_with('p');
            let block = if mined {
                json!({ "height": 10 })
            } else {
                json!(null)
            };
            json!({ "node": { "id": id, "block": block } })
        })
        .collect();
    axum::Json(json!({ "data": { "transactions": { "edges": edges } } }))
}

/// `GET /tx/{id}/status`: `a…` pending (202), `b…` arlocal's 200 `Pending`, `c…` five
/// confirmations, anything else unknown.
async fn tx_status(Path(id): Path<String>) -> Response {
    match id.chars().next() {
        Some('a') => StatusCode::ACCEPTED.into_response(),
        Some('b') => "Pending".into_response(),
        Some('c') => axum::Json(json!({ "number_of_confirmations": 5 })).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A stub bundler and gateway on loopback; its base URL.
async fn serve(stub: Stub) -> String {
    let app = Router::new()
        .route("/tx", post(upload))
        .route("/graphql", post(graphql))
        .route(
            "/info",
            get(|| async { axum::Json(json!({ "height": 12 })) }),
        )
        .route("/price/{bytes}", get(|| async { "1234" }))
        .route("/tx/{id}/status", get(tx_status))
        .with_state(stub);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn adapter(base: &str) -> ArweaveAdapter {
    let settings = ArweaveSettings {
        gateway_url: base.to_owned(),
        transport: Transport::Bundler {
            url: base.to_owned(),
        },
        wallet: Some(wallet()),
        wallet_address: None,
    };
    ArweaveAdapter::new(settings, relaxed_egress()).unwrap()
}

async fn ciphertext(bytes: &'static [u8]) -> ItemData {
    let blobs = Arc::new(FakeBlobStore::default());
    let body: ByteStream = futures::stream::iter([Ok(Bytes::from_static(bytes))]).boxed();
    blobs.put("t/obj", body, bytes.len() as u64).await.unwrap();
    ItemData::Ciphertext(CiphertextSource::new(blobs, "t/obj", bytes.len() as u64))
}

fn archive_tags() -> Vec<Tag> {
    vec![
        Tag::new("Content-Type", "application/octet-stream"),
        Tag::new("App-Name", "Rustdrive"),
        Tag::new("Encrypted", "true"),
    ]
}

#[tokio::test]
async fn the_bundler_transport_streams_one_item_with_its_headers() {
    let stub = Stub::default();
    let base = serve(stub.clone()).await;
    let adapter = adapter(&base);
    let item = DataItem {
        tags: archive_tags(),
        data: ciphertext(b"sealed segments").await,
    };
    let submission = adapter.submit(vec![item]).await.unwrap();
    assert_eq!(
        submission.bundle_tx, None,
        "a bundler names no layer-1 transaction"
    );

    let uploads = stub.uploads();
    assert_eq!(uploads.len(), 1);
    let upload = &uploads[0];
    assert_eq!(
        upload.content_type.as_deref(),
        Some("application/octet-stream")
    );
    assert_eq!(upload.content_length, Some(upload.body.len().to_string()));
    let parsed = ans104::parse(&upload.body).unwrap();
    assert_eq!(parsed.id(), submission.item_ids[0]);
    assert_eq!(parsed.tags, archive_tags());
    assert_eq!(parsed.data, b"sealed segments");
    assert_eq!(parsed.owner, wallet().owner());

    // Mined at height 10 with the network at 12: three confirmations.
    let status = adapter.status(&submission).await.unwrap();
    assert_eq!(status, ItemStatus::Confirmed { confirmations: 3 });
    assert_eq!(adapter.price(1000).await.unwrap().get(), 1234);
}

#[tokio::test]
async fn each_item_is_its_own_upload() {
    let stub = Stub::default();
    let adapter = adapter(&serve(stub.clone()).await);
    let item = |data: &'static [u8]| DataItem {
        tags: vec![Tag::new("Type", "proof-of-existence")],
        data: ItemData::Bytes(Bytes::from_static(data)),
    };
    let submission = adapter
        .submit(vec![item(b"{}"), item(b"[]")])
        .await
        .unwrap();
    let uploads = stub.uploads();
    assert_eq!(uploads.len(), 2);
    for (upload, id) in uploads.iter().zip(&submission.item_ids) {
        assert_eq!(&ans104::verify(&upload.body).unwrap(), id);
    }
}

#[tokio::test]
async fn a_bundler_acknowledging_another_item_fails_the_submission() {
    let stub = Stub {
        wrong_id: true,
        ..Stub::default()
    };
    let adapter = adapter(&serve(stub).await);
    let item = DataItem {
        tags: Vec::new(),
        data: ItemData::Bytes(Bytes::from_static(b"x")),
    };
    let err = adapter.submit(vec![item]).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
}

#[tokio::test]
async fn a_node_without_the_wallet_cannot_submit_but_knows_the_address() {
    let base = serve(Stub::default()).await;
    let settings = ArweaveSettings {
        gateway_url: base.clone(),
        transport: Transport::Bundler { url: base },
        wallet: None,
        wallet_address: Some(wallet().address().to_owned()),
    };
    let adapter = ArweaveAdapter::new(settings, relaxed_egress()).unwrap();
    assert_eq!(
        adapter.wallet_address().as_deref(),
        Some(wallet().address())
    );
    let item = DataItem {
        tags: Vec::new(),
        data: ItemData::Bytes(Bytes::new()),
    };
    let err = adapter.submit(vec![item]).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    let empty = Submission {
        item_ids: Vec::new(),
        bundle_tx: None,
    };
    assert_eq!(adapter.status(&empty).await.unwrap(), ItemStatus::NotFound);
}

async fn status_of(adapter: &ArweaveAdapter, item: char, bundle: Option<char>) -> ItemStatus {
    let submission = Submission {
        item_ids: vec![id_of(item)],
        bundle_tx: bundle.map(id_of),
    };
    adapter.status(&submission).await.unwrap()
}

#[tokio::test]
async fn bundled_item_status_follows_the_graphql_answer() {
    let adapter = adapter(&serve(Stub::default()).await);
    assert_eq!(status_of(&adapter, 'n', None).await, ItemStatus::NotFound);
    assert_eq!(status_of(&adapter, 'p', None).await, ItemStatus::Pending);
    assert_eq!(
        status_of(&adapter, 'm', None).await,
        ItemStatus::Confirmed { confirmations: 3 }
    );
}

#[tokio::test]
async fn bundle_status_follows_the_transaction_status_answer() {
    let adapter = adapter(&serve(Stub::default()).await);
    let pending = status_of(&adapter, 'm', Some('a')).await;
    assert_eq!(pending, ItemStatus::Pending, "202");
    let pending = status_of(&adapter, 'm', Some('b')).await;
    assert_eq!(pending, ItemStatus::Pending, "200 Pending");
    assert_eq!(
        status_of(&adapter, 'm', Some('c')).await,
        ItemStatus::Confirmed { confirmations: 5 }
    );
    assert_eq!(
        status_of(&adapter, 'm', Some('x')).await,
        ItemStatus::NotFound
    );
}

/// A gateway's item reads: with `raw`, an ar.io gateway (`/raw/{id}` answers, `/{id}` redirects
/// to `sandbox`); without, arlocal (no `/raw`, `/{id}` answers, IDs starting with `z` unknown).
async fn serve_gateway(raw: bool, sandbox: String) -> String {
    let plain = move |Path(id): Path<String>| {
        let sandbox = sandbox.clone();
        async move {
            if raw {
                let location = format!("{sandbox}/{id}");
                (StatusCode::FOUND, [(header::LOCATION, location)]).into_response()
            } else if id.starts_with('z') {
                StatusCode::NOT_FOUND.into_response()
            } else {
                format!("plain:{id}").into_response()
            }
        }
    };
    let mut app = Router::new().route("/{id}", get(plain));
    if raw {
        let raw_item = |Path(id): Path<String>| async move { format!("raw:{id}") };
        app = app.route("/raw/{id}", get(raw_item));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn fetch_item_reads_raw_and_never_follows_the_sandbox_redirect() {
    let sandbox = serve(Stub::default()).await;
    let adapter = adapter(&serve_gateway(true, sandbox).await);
    let id = id_of('m');
    let body = adapter.fetch_item(&id).await.unwrap();
    assert_eq!(&body[..], format!("raw:{id}").as_bytes());
}

#[tokio::test]
async fn fetch_item_falls_back_to_the_plain_path_without_raw() {
    let adapter = adapter(&serve_gateway(false, String::new()).await);
    let id = id_of('m');
    let body = adapter.fetch_item(&id).await.unwrap();
    assert_eq!(&body[..], format!("plain:{id}").as_bytes());
    let err = adapter.fetch_item(&id_of('z')).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn ssrf_arweave_a_bundler_redirect_is_not_followed() {
    let target = Stub::default();
    let elsewhere = serve(target.clone()).await;
    let redirecting = Stub {
        redirect: Some(format!("{elsewhere}/tx")),
        ..Stub::default()
    };
    let adapter = adapter(&serve(redirecting.clone()).await);
    let item = DataItem {
        tags: Vec::new(),
        data: ItemData::Bytes(Bytes::from_static(b"x")),
    };
    let err = adapter.submit(vec![item]).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert_eq!(redirecting.uploads().len(), 1);
    assert!(target.uploads().is_empty(), "the redirect was followed");
}

/// Resolves every name to one address.
#[derive(Debug)]
struct To(IpAddr);

#[async_trait]
impl Resolver for To {
    async fn resolve(&self, _host: &str, _port: u16) -> io::Result<Vec<IpAddr>> {
        Ok(vec![self.0])
    }
}

/// With the production rules, a gateway name that resolves to a private or loopback address
/// is refused, and nothing outside the configured hosts is reachable.
#[tokio::test]
async fn ssrf_arweave_gateway_on_a_private_address_is_refused() {
    for address in ["10.0.0.7", "127.0.0.1", "169.254.169.254"] {
        let guard = EgressGuard::new(EgressSettings::default())
            .unwrap()
            .with_resolver(Arc::new(To(address.parse().unwrap())));
        let settings = ArweaveSettings {
            gateway_url: "https://gateway.example.com".into(),
            transport: Transport::Direct,
            wallet: None,
            wallet_address: None,
        };
        let adapter = ArweaveAdapter::new(settings, Arc::new(guard)).unwrap();
        let err = adapter.price(1).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::EgressBlocked, "{address}");
    }
}

#[tokio::test]
async fn ssrf_arweave_plain_http_is_refused_by_the_production_rules() {
    let base = serve(Stub::default()).await;
    let guard = EgressGuard::new(EgressSettings::default()).unwrap();
    let settings = ArweaveSettings {
        gateway_url: base,
        transport: Transport::Direct,
        wallet: None,
        wallet_address: None,
    };
    let adapter = ArweaveAdapter::new(settings, Arc::new(guard)).unwrap();
    let err = adapter.price(1).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::EgressBlocked);
}
