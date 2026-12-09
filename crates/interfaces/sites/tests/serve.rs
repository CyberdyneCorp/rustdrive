#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]
//! The `sites` role over HTTP (task 5.3): host → slug → snapshot, the security headers on
//! every response, directories, listings, the SPA fallback, ranges, shredded content and the
//! lookup cache.

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use rustdrive_application::UnitOfWork as _;
use rustdrive_application::fakes::FakeWorld;
use rustdrive_application::ports::Clock as _;
use rustdrive_application::usecases::download::testing::{SeededFile, seed_file};
use rustdrive_application::usecases::sites::serve::{
    MAX_CACHED_SLUGS, MAX_LISTED_FILES, SiteServer,
};
use rustdrive_domain::{
    KekState, KekVersion, Site, SiteId, SitePath, SiteSlug, SiteSnapshot, SiteState, SiteTarget,
    SnapshotFile, SnapshotId, SubjectId,
};
use rustdrive_sites::SitesState;
use tower::ServiceExt;
use uuid::Uuid;

const DOMAIN: &str = "sites.localhost";
const TTL: Duration = Duration::from_secs(30);

struct Options {
    target: SiteTarget,
    spa_fallback: bool,
    listings: bool,
    csp: Option<String>,
    /// The server's listing and cache limits.
    limits: (u32, usize),
}

impl Default for Options {
    fn default() -> Self {
        Self {
            target: SiteTarget::Rustdrive,
            spa_fallback: false,
            listings: false,
            csp: None,
            limits: (MAX_LISTED_FILES, MAX_CACHED_SLUGS),
        }
    }
}

struct Fixture {
    world: FakeWorld,
    app: Router,
    site: SiteId,
    files: Vec<SeededFile>,
}

/// Publishes `paths` (each with its content and media type) as site `blog`.
async fn publish(paths: &[(&str, &[u8], &str)], options: Options) -> Fixture {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let tenant = world.tenant();
    let site_id = SiteId::from_uuid(Uuid::from_u128(0x51));
    let snapshot_id = SnapshotId::from_uuid(Uuid::from_u128(0x52));
    let mut files = Vec::new();
    let mut rows = Vec::new();
    for (i, (path, content, mime)) in paths.iter().enumerate() {
        let seeded = seed_file(&world, &root, &format!("f{i}"), &[content], 16).await;
        rows.push(SnapshotFile {
            tenant,
            snapshot: snapshot_id,
            path: SitePath::from_request(path).unwrap(),
            node: seeded.node.id,
            version: seeded.current().id,
            blob: seeded.current().blob,
            size: content.len() as u64,
            mime_type: (*mime).into(),
        });
        files.push(seeded);
    }
    let now = world.clock.now();
    let site = Site {
        id: site_id,
        tenant,
        folder: root.id,
        slug: SiteSlug::parse("blog", &[]).unwrap(),
        target: options.target,
        state: SiteState::Published,
        current_snapshot: Some(snapshot_id),
        spa_fallback: options.spa_fallback,
        listings: options.listings,
        csp: options.csp,
        custom_domain: None,
        sealed_ipns_key: None,
        ipns_kek_version: None,
        ipns_name: None,
        ipfs_root_cid: None,
        arweave_manifest_id: None,
        arns_name: None,
        published_by: SubjectId::new("alice"),
        published_at: now,
        unpublished_at: None,
    };
    let snapshot = SiteSnapshot {
        id: snapshot_id,
        tenant,
        site: site_id,
        file_count: u32::try_from(rows.len()).unwrap(),
        total_bytes: rows.iter().map(|f| f.size).sum(),
        created_by: SubjectId::new("alice"),
        created_at: now,
    };
    let mut tx = world.uow.begin().await.unwrap();
    tx.sites().insert(&site).await.unwrap();
    tx.site_snapshots().insert(&snapshot, &rows).await.unwrap();
    tx.commit().await.unwrap();
    let (listed, cached) = options.limits;
    let server = SiteServer::from_services(&world.services, TTL).with_limits(listed, cached);
    let state = SitesState::new(server, DOMAIN, "default-src 'self'").unwrap();
    let app = rustdrive_sites::router(state, Router::new());
    Fixture {
        world,
        app,
        site: site_id,
        files,
    }
}

async fn send(
    app: &Router,
    method: &str,
    host: &str,
    path: &str,
    extra: &[(&str, &str)],
) -> Response {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host);
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let h = response.headers();
    assert!(h.get(header::SET_COOKIE).is_none(), "no cookie on {path}");
    assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff", "{path}");
    assert_eq!(h[header::REFERRER_POLICY], "no-referrer", "{path}");
    assert_eq!(h["cross-origin-resource-policy"], "same-site", "{path}");
    assert!(h.contains_key(header::CONTENT_SECURITY_POLICY), "{path}");
    response
}

async fn get(app: &Router, path: &str) -> Response {
    send(app, "GET", "blog.sites.localhost", path, &[]).await
}

async fn body(response: Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

const INDEX: &[u8] = b"<h1>home of the blog</h1>";

fn site_files() -> Vec<(&'static str, &'static [u8], &'static str)> {
    vec![
        ("index.html", INDEX, "text/html"),
        ("about/index.html", b"<p>about us</p>", "text/html"),
        ("docs/<a>.txt", b"escaped name", "text/plain"),
        ("docs/img/logo.svg", b"<svg/>", "image/svg+xml"),
        ("app.js", b"console.log('hello, sites');", "text/javascript"),
    ]
}

#[tokio::test]
async fn the_host_names_the_site_and_the_path_the_file() {
    let f = publish(&site_files(), Options::default()).await;
    let response = get(&f.app, "/").await;
    assert_eq!(response.status(), StatusCode::OK);
    let h = response.headers();
    assert_eq!(h[header::CONTENT_TYPE], "text/html");
    assert_eq!(h[header::CONTENT_SECURITY_POLICY], "default-src 'self'");
    assert_eq!(h[header::CACHE_CONTROL], "public, max-age=60");
    assert_eq!(h[header::CONTENT_LENGTH], INDEX.len().to_string().as_str());
    let etag = h[header::ETAG].to_str().unwrap().to_owned();
    assert!(etag.starts_with('"') && etag.contains('-'), "{etag}");
    assert_eq!(body(response).await.as_bytes(), INDEX);

    let script = get(&f.app, "/app.js").await;
    assert_eq!(script.headers()[header::CONTENT_TYPE], "text/javascript");
    assert_ne!(script.headers()[header::ETAG], etag.as_str());
    assert_eq!(body(script).await, "console.log('hello, sites');");

    let about = get(&f.app, "/about/").await;
    assert_eq!(body(about).await, "<p>about us</p>");
    let index = get(&f.app, "/index.html").await;
    assert_eq!(index.headers()[header::ETAG], etag.as_str());
}

#[tokio::test]
async fn unknown_hosts_slugs_and_paths_are_404() {
    let f = publish(&site_files(), Options::default()).await;
    for (host, path) in [
        ("blog.example.com", "/"),
        ("other.sites.localhost", "/"),
        ("a.blog.sites.localhost", "/"),
        ("xy.sites.localhost", "/"),
        ("blog.sites.localhost", "/missing.html"),
        ("blog.sites.localhost", "/../index.html"),
        ("blog.sites.localhost", "/docs%2Fimg/logo.svg"),
    ] {
        let response = send(&f.app, "GET", host, path, &[]).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{host}{path}");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
    let apex = send(&f.app, "GET", DOMAIN, "/", &[]).await;
    assert_eq!(apex.status(), StatusCode::OK);
    let post = send(&f.app, "POST", "blog.sites.localhost", "/", &[]).await;
    assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(post.headers()[header::ALLOW], "GET, HEAD");
}

#[tokio::test]
async fn directories_without_an_index_are_404_unless_listed() {
    let f = publish(&site_files(), Options::default()).await;
    assert_eq!(get(&f.app, "/docs/").await.status(), StatusCode::NOT_FOUND);
    let redirect = get(&f.app, "/about").await;
    assert_eq!(redirect.status(), StatusCode::PERMANENT_REDIRECT);
    assert_eq!(redirect.headers()[header::LOCATION], "/about/");

    let options = Options {
        listings: true,
        ..Options::default()
    };
    let f = publish(&site_files(), options).await;
    let listing = get(&f.app, "/docs/").await;
    assert_eq!(listing.status(), StatusCode::OK);
    assert_eq!(
        listing.headers()[header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );
    let html = body(listing).await;
    assert!(html.contains("href=\"./img/\">img/</a>"), "{html}");
    assert!(
        html.contains("href=\"./%3Ca%3E.txt\">&lt;a&gt;.txt</a>"),
        "{html}"
    );
    assert!(!html.contains("<a>.txt"), "{html}");
    assert!(!html.contains("incomplete"), "{html}");
}

#[tokio::test]
async fn a_listing_of_more_files_than_the_limit_says_it_is_incomplete() {
    let options = Options {
        listings: true,
        limits: (1, MAX_CACHED_SLUGS),
        ..Options::default()
    };
    let f = publish(&site_files(), options).await;
    // docs/ holds two files; only the first by path is read.
    let html = body(get(&f.app, "/docs/").await).await;
    assert!(html.contains("&lt;a&gt;.txt"), "{html}");
    assert!(!html.contains("img/"), "{html}");
    assert!(html.contains("This listing is incomplete"), "{html}");

    let html = body(get(&f.app, "/docs/img/").await).await;
    assert!(html.contains("logo.svg"), "{html}");
    assert!(!html.contains("incomplete"), "{html}");
}

#[tokio::test]
async fn the_spa_fallback_serves_the_root_index_for_unknown_paths() {
    let options = Options {
        spa_fallback: true,
        ..Options::default()
    };
    let f = publish(&site_files(), options).await;
    let response = get(&f.app, "/settings/profile").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await.as_bytes(), INDEX);
    assert_eq!(get(&f.app, "/docs/").await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_site_csp_replaces_the_default() {
    let options = Options {
        csp: Some("default-src 'none'; img-src 'self'".into()),
        ..Options::default()
    };
    let f = publish(&site_files(), options).await;
    let response = get(&f.app, "/").await;
    assert_eq!(
        response.headers()[header::CONTENT_SECURITY_POLICY],
        "default-src 'none'; img-src 'self'"
    );
}

#[tokio::test]
async fn ranges_and_conditional_requests_follow_the_download_rules() {
    let f = publish(&site_files(), Options::default()).await;
    let host = "blog.sites.localhost";
    let partial = send(&f.app, "GET", host, "/app.js", &[("range", "bytes=0-6")]).await;
    assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(partial.headers()[header::CONTENT_RANGE], "bytes 0-6/28");
    let etag = partial.headers()[header::ETAG].to_str().unwrap().to_owned();
    assert_eq!(body(partial).await, "console");

    let stale = send(
        &f.app,
        "GET",
        host,
        "/app.js",
        &[("range", "bytes=0-6"), ("if-range", "\"old\"")],
    )
    .await;
    assert_eq!(stale.status(), StatusCode::OK);

    let unsatisfiable = send(&f.app, "GET", host, "/app.js", &[("range", "bytes=99-")]).await;
    assert_eq!(unsatisfiable.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(unsatisfiable.headers()[header::CONTENT_RANGE], "bytes */28");

    let cached = send(&f.app, "GET", host, "/app.js", &[("if-none-match", &etag)]).await;
    assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(body(cached).await, "");

    let head = send(&f.app, "HEAD", host, "/app.js", &[]).await;
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(head.headers()[header::CONTENT_LENGTH], "28");
    assert_eq!(body(head).await, "");
}

#[tokio::test]
async fn head_reads_no_blob_storage() {
    let f = publish(&site_files(), Options::default()).await;
    let host = "blog.sites.localhost";
    let before = f.world.blobs.calls().gets;
    let head = send(&f.app, "HEAD", host, "/app.js", &[("range", "bytes=0-6")]).await;
    assert_eq!(head.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(head.headers()[header::CONTENT_LENGTH], "7");
    assert_eq!(
        f.world.blobs.calls().gets,
        before,
        "HEAD read the blob store"
    );

    let get = send(&f.app, "GET", host, "/app.js", &[]).await;
    assert_eq!(body(get).await, "console.log('hello, sites');");
    assert!(
        f.world.blobs.calls().gets > before,
        "GET reads the blob store"
    );
}

#[tokio::test]
async fn a_shredded_version_is_410() {
    let f = publish(&site_files(), Options::default()).await;
    let mut tx = f.world.uow.begin().await.unwrap();
    let blob = f.files[4].current().blob;
    tx.blobs().destroy(f.world.tenant(), blob).await.unwrap();
    tx.commit().await.unwrap();
    let response = get(&f.app, "/app.js").await;
    assert_eq!(response.status(), StatusCode::GONE);
    assert_eq!(get(&f.app, "/").await.status(), StatusCode::OK);
}

#[tokio::test]
async fn content_under_a_destroyed_kek_is_410() {
    let f = publish(&site_files(), Options::default()).await;
    let mut tx = f.world.uow.begin().await.unwrap();
    tx.tenants()
        .set_kek_state(f.world.tenant(), KekVersion(1), KekState::Destroyed)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    f.world.services.keys.invalidate(f.world.tenant());
    for path in ["/", "/app.js"] {
        let response = get(&f.app, path).await;
        assert_eq!(response.status(), StatusCode::GONE, "{path}");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
}

/// Marks the site unpublished in the database (the cache does not see it).
async fn unpublish_behind_the_cache(f: &Fixture) {
    let state = f.world.uow.shared_state();
    let mut state = state.lock().await;
    let site = state
        .sites
        .sites
        .get_mut(&(f.world.tenant(), f.site))
        .unwrap();
    site.state = SiteState::Unpublished;
    site.unpublished_at = Some(f.world.clock.now());
}

#[tokio::test]
async fn unknown_slugs_do_not_push_served_sites_out_of_the_cache() {
    let options = Options {
        limits: (MAX_LISTED_FILES, 3),
        ..Options::default()
    };
    let f = publish(&site_files(), options).await;
    assert_eq!(get(&f.app, "/").await.status(), StatusCode::OK);
    unpublish_behind_the_cache(&f).await;
    for slug in ["spray-a", "spray-b", "spray-c", "spray-d", "spray-e"] {
        let host = format!("{slug}.{DOMAIN}");
        let response = send(&f.app, "GET", &host, "/", &[]).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{host}");
    }
    // Still the cached lookup: the site was not evicted by the unknown slugs.
    assert_eq!(get(&f.app, "/").await.status(), StatusCode::OK);
}

#[tokio::test]
async fn unpublish_is_visible_once_the_cache_expires() {
    let f = publish(&site_files(), Options::default()).await;
    assert_eq!(get(&f.app, "/").await.status(), StatusCode::OK);
    unpublish_behind_the_cache(&f).await;
    // The clock does not move: the cached lookup still serves the site.
    assert_eq!(get(&f.app, "/").await.status(), StatusCode::OK);
    f.world
        .clock
        .advance(TTL.saturating_sub(Duration::from_secs(1)));
    assert_eq!(get(&f.app, "/").await.status(), StatusCode::OK);
    f.world.clock.advance(Duration::from_secs(1));
    assert_eq!(get(&f.app, "/").await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn only_published_rustdrive_sites_are_served() {
    let options = Options {
        target: SiteTarget::Ipfs,
        ..Options::default()
    };
    let f = publish(&site_files(), options).await;
    assert_eq!(get(&f.app, "/").await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn extra_routes_carry_the_headers_too() {
    let world = FakeWorld::new();
    let server = SiteServer::from_services(&world.services, TTL);
    let state = SitesState::new(server, DOMAIN, "default-src 'self'").unwrap();
    let health = Router::new().route("/healthz", axum::routing::get(|| async { "ok" }));
    let app = rustdrive_sites::router(state, health);
    let response = send(&app, "GET", "anything", "/healthz", &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        SitesState::new(
            SiteServer::from_services(&world.services, TTL),
            DOMAIN,
            "bad\nvalue"
        )
        .is_err()
    );
}

/// Phase 7 (S12): a served file counts its bytes in
/// `rustdrive_download_bytes_total{interface="sites"}`; a HEAD moves no body and counts nothing.
#[tokio::test]
async fn served_bytes_count_in_the_sites_download_series() {
    let f = publish(&site_files(), Options::default()).await;
    let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    // `#[tokio::test]` runs on one thread, so the response body streams into this recorder.
    let _guard = metrics::set_default_local_recorder(&recorder);
    let series = r#"rustdrive_download_bytes_total{interface="sites"} "#;
    let counted = || {
        let text = handle.render();
        let value = text.lines().find_map(|l| l.strip_prefix(series));
        value.map(|v| v.trim().parse::<usize>().unwrap())
    };

    let head = send(&f.app, "HEAD", "blog.sites.localhost", "/", &[]).await;
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(counted().unwrap_or(0), 0, "HEAD counts nothing");

    assert_eq!(body(get(&f.app, "/").await).await.as_bytes(), INDEX);
    assert_eq!(counted(), Some(INDEX.len()));
}
