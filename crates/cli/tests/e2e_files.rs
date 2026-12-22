//! `ls`, `cp`, `mv` and `rm` end to end (task 3.2) against [`Stack::start`], plus the 2 GB
//! interrupted upload against a local tus server that counts bytes instead of storing them
//! (the source is a sparse file, so the test needs neither the disk nor the memory).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod cli_support;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path as UrlPath, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, options};
use axum::{Json, Router};
use cli_support::{ADMIN, Cli, MEMBER, Stack, personal_root, scratch, unique};
use rustdrive_cli::Exit;
use rustdrive_client::UploadTarget;
use rustdrive_client::types::drives::{
    Access, CreateDriveRequest, Drive, DriveKind, DriveList, DriveRole, PutDriveMemberRequest,
};
use rustdrive_client::types::files::{File, FileKind, FileList};
use rustdrive_client::types::headers::{self, tus};
use rustdrive_client::types::legal_holds::{HoldOn, PlaceHoldRequest};
use rustdrive_client::types::me::Me;
use rustdrive_domain::Access as DomainAccess;
use time::OffsetDateTime;
use uuid::Uuid;

async fn upload_text(cli: &Cli, dir: &std::path::Path, name: &str, text: &str, to: &str) {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    cli.run(&["cp", path.to_str().unwrap(), to])
        .await
        .assert_ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn ls_prints_names_and_json_nodes() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let folder = scratch(&stack).await;
    let local = tempfile::tempdir().unwrap();
    upload_text(
        &cli,
        local.path(),
        "a.txt",
        "hello",
        &format!("drive:/{folder}/"),
    )
    .await;
    upload_text(
        &cli,
        local.path(),
        "sub",
        "x",
        &format!("drive:/{folder}/tmp"),
    )
    .await;
    cli.run(&[
        "mv",
        &format!("drive:/{folder}/tmp"),
        &format!("drive:/{folder}/b.txt"),
    ])
    .await
    .assert_ok();

    let ls = cli.run(&["ls", &format!("drive:/{folder}")]).await;
    assert_eq!(ls.assert_ok().out, "a.txt\nb.txt\n");
    let json = cli
        .run(&["ls", &format!("drive:/{folder}"), "--json"])
        .await;
    let nodes = json.assert_ok().json();
    let nodes = nodes.as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["name"], "a.txt");
    assert_eq!(nodes[0]["kind"], "file");
    assert_eq!(nodes[0]["size"], 5);
    assert_eq!(nodes[0]["mimeType"], "text/plain");
    assert!(nodes[0]["id"].as_str().unwrap().parse::<Uuid>().is_ok());
    assert!(nodes[0]["modifiedAt"].as_str().unwrap().contains('T'));

    let one = cli
        .run(&["ls", &format!("drive:/{folder}/a.txt"), "--json"])
        .await;
    assert_eq!(one.assert_ok().json()[0]["name"], "a.txt");
    let root = cli.run(&["ls"]).await;
    assert!(
        root.assert_ok().out.contains(&format!("{folder}/\n")),
        "{}",
        root.out
    );
    let long = cli.run(&["ls", "-l", &format!("drive:/{folder}")]).await;
    assert!(
        long.assert_ok().out.starts_with("file            5 "),
        "{}",
        long.out
    );
    let missing = cli.run(&["ls", &format!("drive:/{folder}/nope/x")]).await;
    assert_eq!(missing.exit, Exit::Failure);
    assert!(
        missing.err.contains("no such file or folder"),
        "{}",
        missing.err
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cp_uploads_downloads_and_copies() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let folder = scratch(&stack).await;
    let remote = format!("drive:/{folder}");
    let local = tempfile::tempdir().unwrap();
    // Above one chunk (4 x 5 MiB), so it goes through tus and the resume cache.
    let big: Vec<u8> = (0..21 * 1024 * 1024)
        .map(|i: u32| (i % 251) as u8)
        .collect();
    std::fs::write(local.path().join("big.bin"), &big).unwrap();
    std::fs::write(local.path().join("small.txt"), "v1").unwrap();

    let up = cli
        .run(&[
            "cp",
            local.path().join("big.bin").to_str().unwrap(),
            &remote,
            "--json",
        ])
        .await;
    assert_eq!(up.assert_ok().json()["size"], big.len());
    let up = cli
        .run(&[
            "cp",
            local.path().join("small.txt").to_str().unwrap(),
            &format!("{remote}/s.txt"),
        ])
        .await;
    assert_eq!(up.assert_ok().out, "s.txt\n");
    let resume_cache = std::fs::read_to_string(cli.dir.path().join("uploads.json")).unwrap();
    assert!(
        !resume_cache.contains("big.bin"),
        "a finished upload is forgotten: {resume_cache}"
    );

    // Uploading onto an existing file adds a version; the folder still holds two files.
    std::fs::write(local.path().join("small.txt"), "version two").unwrap();
    cli.run(&[
        "cp",
        local.path().join("small.txt").to_str().unwrap(),
        &format!("{remote}/s.txt"),
    ])
    .await
    .assert_ok();
    let listed = cli.run(&["ls", &remote]).await;
    assert_eq!(listed.assert_ok().out, "big.bin\ns.txt\n");

    let down = tempfile::tempdir().unwrap();
    let got = cli
        .run(&[
            "cp",
            &format!("{remote}/big.bin"),
            down.path().to_str().unwrap(),
        ])
        .await;
    got.assert_ok();
    assert_eq!(std::fs::read(down.path().join("big.bin")).unwrap(), big);
    let named = down.path().join("renamed.txt");
    cli.run(&["cp", &format!("{remote}/s.txt"), named.to_str().unwrap()])
        .await
        .assert_ok();
    assert_eq!(std::fs::read_to_string(&named).unwrap(), "version two");
    assert!(!down.path().join("renamed.txt.rustdrive-part").exists());

    cli.run(&[
        "cp",
        &format!("{remote}/s.txt"),
        &format!("{remote}/copy.txt"),
    ])
    .await
    .assert_ok();
    let listed = cli.run(&["ls", &remote]).await;
    assert_eq!(listed.assert_ok().out, "big.bin\ncopy.txt\ns.txt\n");

    let local_only = cli.run(&["cp", "./a", "./b"]).await;
    assert_eq!(local_only.exit, Exit::Usage);
}

/// A destination ending in `/` names a folder: a missing one is an error, not a new file.
#[tokio::test(flavor = "multi_thread")]
async fn cp_to_a_trailing_slash_needs_the_folder() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let folder = scratch(&stack).await;
    let remote = format!("drive:/{folder}");
    let local = tempfile::tempdir().unwrap();
    let path = local.path().join("a.txt");
    std::fs::write(&path, "a").unwrap();

    let missing = cli
        .run(&["cp", path.to_str().unwrap(), &format!("{remote}/newdir/")])
        .await;
    assert_eq!(missing.exit, Exit::Failure, "{}", missing.err);
    assert!(missing.err.contains("is not a folder"), "{}", missing.err);
    assert_eq!(cli.run(&["ls", &remote]).await.out, "");

    cli.run(&["cp", path.to_str().unwrap(), &format!("{remote}/")])
        .await
        .assert_ok();
    let onto_file = cli
        .run(&["cp", path.to_str().unwrap(), &format!("{remote}/a.txt/")])
        .await;
    assert_eq!(onto_file.exit, Exit::Failure, "{}", onto_file.err);
    let copy = cli
        .run(&["cp", &format!("{remote}/a.txt"), &format!("{remote}/sub/")])
        .await;
    assert_eq!(copy.exit, Exit::Failure, "{}", copy.err);
    assert_eq!(cli.run(&["ls", &remote]).await.out, "a.txt\n");
}

/// Regression: a download into a folder joined the server's name unchecked, so a shared file
/// named `..\\x` could land outside that folder on Windows.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_refuses_a_remote_name_that_is_not_one_segment() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let client = stack.member_client();
    let folder = scratch(&stack).await;
    let parent = client_child(&client, personal_root(&client).await, &folder).await;
    let hostile = "..\\..\\evil.bat";
    let target = UploadTarget::NewFile {
        parent_id: parent,
        name: hostile.into(),
    };
    client
        .upload_file(&target, "text/plain", "x")
        .await
        .unwrap();

    let outer = tempfile::tempdir().unwrap();
    let down = outer.path().join("downloads");
    std::fs::create_dir(&down).unwrap();
    let source = format!("drive:/{folder}/{hostile}");
    let got = cli.run(&["cp", &source, down.to_str().unwrap()]).await;
    assert_eq!(got.exit, Exit::Failure, "{}", got.err);
    assert!(
        got.err.contains("not a safe local file name"),
        "{}",
        got.err
    );
    assert_eq!(std::fs::read_dir(&down).unwrap().count(), 0);
    assert_eq!(std::fs::read_dir(outer.path()).unwrap().count(), 1);

    // An explicit file path is the user's choice and still works.
    let named = down.join("evil.txt");
    cli.run(&["cp", &source, named.to_str().unwrap()])
        .await
        .assert_ok();
    assert_eq!(std::fs::read_to_string(named).unwrap(), "x");
}

#[tokio::test(flavor = "multi_thread")]
async fn mv_renames_and_moves_into_folders() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let folder = scratch(&stack).await;
    let remote = format!("drive:/{folder}");
    let local = tempfile::tempdir().unwrap();
    upload_text(&cli, local.path(), "a.txt", "a", &format!("{remote}/")).await;
    let client = stack.member_client();
    let root = personal_root(&client).await;
    let scratch_id = client_child(&client, root, &folder).await;
    cli_support::mkdir(&client, scratch_id, "archive").await;

    let renamed = cli
        .run(&["mv", &format!("{remote}/a.txt"), &format!("{remote}/b.txt")])
        .await;
    assert_eq!(renamed.assert_ok().out, "b.txt\n");
    cli.run(&[
        "mv",
        &format!("{remote}/b.txt"),
        &format!("{remote}/archive"),
    ])
    .await
    .assert_ok();
    let listed = cli.run(&["ls", &format!("{remote}/archive")]).await;
    assert_eq!(listed.assert_ok().out, "b.txt\n");
    let across = cli
        .run(&["mv", &format!("{remote}/archive"), "Other:/x"])
        .await;
    assert_eq!(across.exit, Exit::Usage);
}

#[tokio::test(flavor = "multi_thread")]
async fn rm_trashes_and_permanent_delete_needs_a_confirmation() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let folder = scratch(&stack).await;
    let remote = format!("drive:/{folder}");
    let local = tempfile::tempdir().unwrap();
    upload_text(&cli, local.path(), "a.txt", "a", &format!("{remote}/")).await;
    upload_text(&cli, local.path(), "b.txt", "b", &format!("{remote}/")).await;

    let trashed = cli.run(&["rm", &format!("{remote}/a.txt")]).await;
    assert_eq!(trashed.assert_ok().out, format!("trashed {remote}/a.txt\n"));
    let in_trash = cli.run(&["ls", "--trashed", &remote]).await;
    assert_eq!(in_trash.assert_ok().out, "a.txt\n");

    // Not on a terminal, and no --yes: nothing is deleted.
    let refused = cli
        .run(&["rm", "--permanent", &format!("{remote}/b.txt")])
        .await;
    assert_eq!(refused.exit, Exit::Failure);
    assert!(refused.err.contains("--yes"), "{}", refused.err);
    assert_eq!(cli.run(&["ls", &remote]).await.out, "b.txt\n");
    // On a terminal, "no" deletes nothing either.
    let declined = cli
        .run_with(
            &["rm", "--permanent", &format!("{remote}/b.txt")],
            "n\n",
            true,
        )
        .await;
    assert_eq!(declined.exit, Exit::Failure);
    assert_eq!(cli.run(&["ls", &remote]).await.out, "b.txt\n");

    // A missing path among several removes nothing.
    let typo = cli
        .run(&["rm", &format!("{remote}/b.txt"), &format!("{remote}/nope")])
        .await;
    assert_eq!(typo.exit, Exit::Failure);
    assert_eq!(cli.run(&["ls", &remote]).await.out, "b.txt\n");

    let deleted = cli
        .run(&[
            "rm",
            "--permanent",
            "--yes",
            &format!("{remote}/b.txt"),
            "--json",
        ])
        .await;
    assert_eq!(deleted.assert_ok().json()[0]["permanent"], true);
    assert_eq!(cli.run(&["ls", &remote]).await.out, "");
}

/// Retention R20: content the organization must keep is refused with the server's reason and the
/// exit code of any conflict. Holds need a permission only the fakes' admin has.
#[tokio::test(flavor = "multi_thread")]
async fn permanent_delete_of_kept_content_exits_1_with_the_reason() {
    let stack = Stack::fake().await;
    let cli = stack.member();
    let folder = scratch(&stack).await;
    let remote = format!("drive:/{folder}");
    let local = tempfile::tempdir().unwrap();
    upload_text(&cli, local.path(), "a.txt", "a", &format!("{remote}/")).await;
    let root = personal_root(&stack.member_client()).await;
    let hold = PlaceHoldRequest {
        name: "Case 7".into(),
        reason: "litigation".into(),
        targets: vec![HoldOn::NodeId(root)],
    };
    stack.admin_client().place_legal_hold(&hold).await.unwrap();

    let args = ["--json", "rm", "--permanent", "--yes", remote.as_str()];
    let plain = cli.run(&args[1..]).await;
    assert_eq!(plain.exit, Exit::Failure);
    assert!(plain.err.contains(KEPT), "{}", plain.err);
    let refused = cli.run(&args).await;
    assert_eq!(refused.exit, Exit::Failure);
    let problem: serde_json::Value = serde_json::from_str(&refused.err).unwrap();
    assert_eq!(problem["code"], "retained");
    assert_eq!(problem["exitCode"], 1);
    for out in [&plain.err, &refused.err] {
        assert!(!out.contains("Case 7"), "{out}");
    }
    assert_eq!(cli.run(&["ls", &remote]).await.out, "a.txt\n");
}

/// The problem+json title and detail of a deletion the retention rules refuse.
const KEPT: &str = "Conflict: this content is kept by your organization's retention rules";

/// A shared-drive member may write but not delete permanently (that takes manage access).
#[tokio::test(flavor = "multi_thread")]
async fn permanent_delete_without_manage_access_exits_4() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let member = stack.member_client();
    member.get_me().await.unwrap();
    let admin = stack.admin_client();
    let name = unique("cli-team");
    let drive = admin
        .create_drive(&CreateDriveRequest { name: name.clone() }, None)
        .await
        .unwrap();
    admin
        .put_drive_member(
            drive.id,
            MEMBER,
            &PutDriveMemberRequest {
                role: DriveRole::Member,
            },
        )
        .await
        .unwrap();
    let target = UploadTarget::NewFile {
        parent_id: drive.root_id,
        name: "f.txt".into(),
    };
    admin
        .upload_file(&target, "text/plain", "data")
        .await
        .unwrap();

    let denied = cli
        .run(&["rm", "--permanent", "--yes", &format!("{name}:/f.txt")])
        .await;
    assert_eq!(denied.exit, Exit::Forbidden, "{}", denied.err);
    let listed = cli.run(&["ls", &format!("{name}:/")]).await;
    assert_eq!(listed.assert_ok().out, "f.txt\n");
}

/// The problem+json title and detail the server answers a write without write access with.
const DENIED: &str = "Forbidden: this operation needs write access";

/// `mv` on a file the caller can only read: the server's problem title and detail, exit 4,
/// and nothing moved. Only the fakes can grant read-only access to a drive (a real server's
/// phase-1 rule knows organizers and members only), so this runs on them always.
#[tokio::test(flavor = "multi_thread")]
async fn mv_of_a_read_only_file_exits_4_with_the_problem() {
    let stack = Stack::fake().await;
    let world = stack.world().unwrap();
    let name = unique("read-only");
    let (drive, root) = world.shared_drive(&name, ADMIN).await;
    let target = UploadTarget::NewFile {
        parent_id: root.id.as_uuid(),
        name: "a.txt".into(),
    };
    stack
        .admin_client()
        .upload_file(&target, "text/plain", "data")
        .await
        .unwrap();
    world
        .authz
        .grant_drive(MEMBER, drive.id, DomainAccess::Read);

    let cli = stack.member();
    let listed = cli.run(&["ls", &format!("{name}:/")]).await;
    assert_eq!(listed.assert_ok().out, "a.txt\n");
    let denied = cli
        .run(&["mv", &format!("{name}:/a.txt"), &format!("{name}:/b.txt")])
        .await;
    assert_eq!(denied.exit, Exit::Forbidden);
    assert_eq!(denied.err, format!("rustdrive: {DENIED}\n"));
    let json = cli
        .run(&[
            "mv",
            &format!("{name}:/a.txt"),
            &format!("{name}:/b.txt"),
            "--json",
        ])
        .await;
    let err: serde_json::Value = serde_json::from_str(&json.err).unwrap();
    assert_eq!((&err["exitCode"], &err["status"]), (&4.into(), &403.into()));
    assert_eq!(
        format!(
            "{}: {}",
            err["title"].as_str().unwrap(),
            err["detail"].as_str().unwrap()
        ),
        DENIED
    );
    assert_eq!(cli.run(&["ls", &format!("{name}:/")]).await.out, "a.txt\n");
}

async fn client_child(client: &rustdrive_client::Client, parent: Uuid, name: &str) -> Uuid {
    let query = rustdrive_client::types::files::ListFilesQuery {
        parent_id: Some(parent),
        page_size: Some(1000),
        ..Default::default()
    };
    let files = client.list_files(&query).await.unwrap();
    files.files.iter().find(|f| f.name == name).unwrap().id
}

// --- the 2 GB resume ---------------------------------------------------------------------------

const GIB: u64 = 1 << 30;
const CHUNK_MULTIPLE: u64 = 5 * 1024 * 1024;

/// A tus server that keeps offsets, not bytes, with one personal drive and an empty root.
#[derive(Debug, Default)]
struct TusState {
    length: u64,
    offset: u64,
    uploads_created: usize,
    patches: usize,
    /// The patch (1-based) answered with a 503, as a dropped connection would end it.
    fail_patch: Option<usize>,
    /// The offset of every patch received.
    patch_offsets: Vec<u64>,
    bytes_received: u64,
}

#[derive(Debug, Clone, Default)]
struct Tus(Arc<Mutex<TusState>>);

const ROOT: Uuid = Uuid::from_u128(1);
const DRIVE: Uuid = Uuid::from_u128(2);
const FILE: Uuid = Uuid::from_u128(3);
const UPLOAD: Uuid = Uuid::from_u128(4);

impl Tus {
    async fn serve(self) -> String {
        let app = Router::new()
            .route("/v1/me", get(me))
            .route("/v1/drives", get(drives))
            .route("/v1/files", get(list))
            .route("/v1/files/{id}", get(file))
            .route("/v1/uploads", options(tus_options).post(create))
            .route("/v1/uploads/{id}", axum::routing::head(offset).patch(patch))
            .with_state(self);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    fn state(&self) -> std::sync::MutexGuard<'_, TusState> {
        self.0.lock().unwrap()
    }
}

fn node(id: Uuid, name: &str, kind: FileKind, size: u64) -> File {
    File {
        id,
        name: name.into(),
        kind,
        drive_id: DRIVE,
        parent_id: (id != ROOT).then_some(ROOT),
        mime_type: None,
        size,
        etag: "\"e\"".into(),
        current_version_id: None,
        shortcut_target_id: None,
        description: None,
        starred: false,
        trashed: false,
        trashed_at: None,
        confidential: false,
        has_thumbnail: false,
        can_describe: false,
        created_by: "mock".into(),
        created_at: OffsetDateTime::UNIX_EPOCH,
        modified_at: OffsetDateTime::UNIX_EPOCH,
        labels: None,
        metadata: None,
    }
}

async fn me() -> Json<Me> {
    Json(Me {
        install_permissions: Vec::new(),
        subject: "mock".into(),
        tenant_id: Uuid::nil(),
        roles: vec!["member".into()],
        permissions: vec![],
        scopes: vec![],
    })
}

async fn drives() -> Json<DriveList> {
    Json(DriveList {
        drives: vec![Drive {
            id: DRIVE,
            name: "My Drive".into(),
            kind: DriveKind::Personal,
            root_id: ROOT,
            owner: Some("mock".into()),
            access: Access::Manage,
            created_at: OffsetDateTime::UNIX_EPOCH,
        }],
        next_page_token: None,
    })
}

async fn list() -> Json<FileList> {
    Json(FileList {
        files: vec![],
        next_page_token: None,
    })
}

async fn file(State(tus): State<Tus>, UrlPath(id): UrlPath<Uuid>) -> Json<File> {
    if id == ROOT {
        Json(node(ROOT, "My Drive", FileKind::Folder, 0))
    } else {
        Json(node(FILE, "big.bin", FileKind::File, tus.state().length))
    }
}

fn tus_headers(pairs: &[(&'static str, String)]) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        tus::RESUMABLE,
        HeaderValue::from_static(tus::PROTOCOL_VERSION),
    );
    for (name, value) in pairs {
        h.insert(*name, HeaderValue::from_str(value).unwrap());
    }
    h
}

async fn tus_options() -> Response {
    let h = tus_headers(&[
        (tus::VERSION, tus::PROTOCOL_VERSION.into()),
        (tus::MAX_SIZE, (8 * GIB).to_string()),
        (headers::CHUNK_MULTIPLE, CHUNK_MULTIPLE.to_string()),
    ]);
    (StatusCode::NO_CONTENT, h).into_response()
}

async fn create(State(tus): State<Tus>, request_headers: HeaderMap) -> Response {
    let length = request_headers[tus::UPLOAD_LENGTH]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let mut state = tus.state();
    state.length = length;
    state.uploads_created += 1;
    let h = tus_headers(&[("location", format!("/v1/uploads/{UPLOAD}"))]);
    (StatusCode::CREATED, h).into_response()
}

async fn offset(State(tus): State<Tus>) -> Response {
    let state = tus.state();
    let h = tus_headers(&[
        (tus::UPLOAD_OFFSET, state.offset.to_string()),
        (tus::UPLOAD_LENGTH, state.length.to_string()),
    ]);
    (StatusCode::OK, h).into_response()
}

async fn patch(State(tus): State<Tus>, request: Request) -> Response {
    let at: u64 = request.headers()[tus::UPLOAD_OFFSET]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let fail = {
        let mut state = tus.state();
        state.patches += 1;
        state.patch_offsets.push(at);
        assert_eq!(at, state.offset, "a chunk at the server's offset");
        state.fail_patch == Some(state.patches)
    };
    let received = axum::body::to_bytes(request.into_body(), usize::MAX)
        .await
        .unwrap()
        .len() as u64;
    if fail {
        return (StatusCode::SERVICE_UNAVAILABLE, Body::from("gone away")).into_response();
    }
    let mut state = tus.state();
    state.bytes_received += received;
    state.offset += received;
    let mut pairs = vec![(tus::UPLOAD_OFFSET, state.offset.to_string())];
    if state.offset == state.length {
        pairs.push((headers::FILE_ID, FILE.to_string()));
    }
    (StatusCode::NO_CONTENT, tus_headers(&pairs)).into_response()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_2_gib_upload_interrupted_resumes_from_the_servers_offset() {
    let tus = Tus::default();
    tus.state().fail_patch = Some(10);
    let base = tus.clone().serve().await;
    let local = tempfile::tempdir().unwrap();
    let path = local.path().join("big.bin");
    std::fs::File::create(&path)
        .unwrap()
        .set_len(2 * GIB)
        .unwrap();
    let cli = Cli::signed_in(&base, "token");
    let args = ["cp", path.to_str().unwrap(), "drive:/"];

    let interrupted = cli.run(&args).await;
    assert_eq!(interrupted.exit, Exit::Failure, "{}", interrupted.err);
    let stopped_at = tus.state().offset;
    assert!(stopped_at > 0 && stopped_at < 2 * GIB, "{stopped_at}");
    let cache = std::fs::read_to_string(cli.dir.path().join("uploads.json")).unwrap();
    assert!(cache.contains(&UPLOAD.to_string()), "{cache}");

    let resumed = cli.run(&args).await;
    let node = resumed.assert_ok();
    assert_eq!(node.out, "big.bin\n");
    let state = tus.state();
    assert_eq!(
        state.uploads_created, 1,
        "the rerun resumed instead of starting over"
    );
    assert_eq!(state.offset, 2 * GIB);
    assert_eq!(state.bytes_received, 2 * GIB, "no byte stored twice");
    let failed = state.fail_patch.unwrap();
    assert_eq!(
        state.patch_offsets[failed], stopped_at,
        "the rerun's first chunk starts at the server's offset"
    );
    drop(state);
    let cache = std::fs::read_to_string(cli.dir.path().join("uploads.json")).unwrap();
    assert!(!cache.contains(&UPLOAD.to_string()), "{cache}");
}
