//! The exit gate of retention's first release (retention task 6.3) on a served
//! `api,worker,s3,dav` node with PostgreSQL and an S3 store: a held file survives every deletion
//! that a client can start over REST, S3 or WebDAV, or that the node starts itself, and after
//! each one its versions read the same over REST and its current one over all three.
//!
//! The comments name the rows of `scripts/deletion_paths.toml`. The rows that need a crash, a
//! second shard or a service this node lacks (P8, P12 to P14, P19, P24, P25, P27, P29) run with
//! all the others, but below the interfaces, in `crates/adapters/postgres/tests/deletion_paths.rs`.
//! What an upgraded installation without policies does is in
//! `crates/adapters/postgres/tests/retention_upgrade.rs`.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role that may create databases, and `psql`),
//! `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3 store with the dev credentials) and `curl`, which signs
//! the S3 requests; skipped without them unless `RUSTDRIVE_REQUIRE_DATABASE` or
//! `RUSTDRIVE_REQUIRE_CONFORMANCE` is set (CI sets both).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::process::Command;

use rustdrive_client::types::ErrorCode;
use rustdrive_client::types::access_keys::{AccessKeyKind, CreateAccessKeyRequest};
use rustdrive_client::types::admin::{RotationState, ShredRequest, ShredTarget};
use rustdrive_client::types::comments::CreateCommentRequest;
use rustdrive_client::types::file_requests::{CreateFileRequestRequest, RequestUploadQuery};
use rustdrive_client::types::files::ListFilesQuery;
use rustdrive_client::types::legal_holds::{LegalHold, ReleaseHoldRequest};
use rustdrive_client::types::links::{CreateLinkRequest, LinkRole};
use rustdrive_client::types::retention::{
    PreviewRetentionRequest, PutRetentionPolicyRequest, RetentionRules, TENANT_SCOPE, TrashDays,
};
use rustdrive_client::{Client, Error, NewUpload, UploadTarget};
use sqlx::{AssertSqlSafe, Connection as _, PgConnection};
use uuid::Uuid;

use support::node::{Node, free_port};
use support::office::{
    Office, backing_services, contents, folder, new_version, personal_drive, place_hold, until,
    upload, versions,
};

/// What the held file says, oldest version first; the last one is written over S3 and WebDAV.
const VERSIONS: [&str; 4] = ["over REST", "again over REST", "over S3", "over WebDAV"];
/// The refusal, which names no hold.
const KEPT: &str = "this content is kept by your organization's retention rules";
const EICAR: &str = r"X5O!P%@AP[4\PZX54(P^)7CC)7}$EICAR-STANDARD-ANTIVIRUS-TEST-FILE!$H+H*";

struct Gate {
    // Dropped in order: the node before the cluster, which drops the database.
    node: Node,
    office: Office,
    member: Client,
    counsel: Client,
    s3: Protocol,
    dav: Protocol,
    drive: Uuid,
    root: Uuid,
    /// Under the hold, with `file` in it.
    folder: Uuid,
    file: Uuid,
    hold: LegalHold,
}

/// A listener with the member's credential for it.
struct Protocol {
    url: String,
    /// `<key id>:<secret>`.
    user: String,
}

/// A request's answer.
struct Answer {
    status: u16,
    body: String,
}

impl Protocol {
    async fn new(member: &Client, kind: AccessKeyKind, url: String) -> Self {
        let request = CreateAccessKeyRequest {
            kind,
            label: "gate".into(),
            read_only: false,
            root_id: None,
            expires_at: None,
        };
        let created = member.create_access_key(&request).await.unwrap();
        let user = format!("{}:{}", created.key.id, created.secret);
        Self { url, user }
    }

    /// Sends one request with `curl` and `args`.
    fn curl(&self, method: &str, path: &str, args: &[&str]) -> Answer {
        let url = format!("{}/{path}", self.url);
        let out = Command::new("curl")
            .args([
                "-sS",
                "-X",
                method,
                "-u",
                &self.user,
                "-w",
                "\n%{http_code}",
            ])
            .args(args)
            .arg(&url)
            .output()
            .expect("curl is needed");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{method} {url}: {stderr}");
        let answer = String::from_utf8(out.stdout).unwrap();
        let (body, status) = answer.rsplit_once('\n').unwrap();
        Answer {
            status: status.parse().unwrap(),
            body: body.to_owned(),
        }
    }
}

/// Counts the held versions as `versions` rows, whatever a deletion did to the node.
const HELD_ROWS: &str = "SELECT count(*) FROM versions v JOIN blobs b
     ON b.tenant_id = v.tenant_id AND b.id = v.blob_id AND b.wrapped_dek IS NOT NULL
     WHERE v.node_id = ";

impl Gate {
    async fn start(database: &str, s3: &str) -> Self {
        let mut office = Office::new(database, s3).await;
        let (s3_at, dav_at) = (free_port(), free_port());
        for (key, value) in [
            ("RUSTDRIVE_S3__LISTEN", &*format!("127.0.0.1:{s3_at}")),
            ("RUSTDRIVE_DAV__LISTEN", &format!("127.0.0.1:{dav_at}")),
            ("RUSTDRIVE_DAV__ALLOW_INSECURE_HTTP", "true"),
        ] {
            office.cluster.set(key, value);
        }
        let node = office.cluster.start("api,worker,s3,dav").await;
        let (member, counsel) = (office.member_on(&node), office.counsel_on(&node));
        let s3_url = format!("http://127.0.0.1:{s3_at}/personal");
        let dav_url = format!("http://127.0.0.1:{dav_at}/dav/personal");
        let s3 = Protocol::new(&member, AccessKeyKind::S3, s3_url).await;
        let dav = Protocol::new(&member, AccessKeyKind::Webdav, dav_url).await;
        let (drive, root) = personal_drive(&member).await;
        let evidence = folder(&member, root, "held").await;
        let file = upload(&member, evidence, "held.txt", VERSIONS[0]).await;
        new_version(&member, file, VERSIONS[1]).await;
        let hold = place_hold(&counsel, "Case 7", &[evidence]).await;
        let gate = Self {
            node,
            office,
            member,
            counsel,
            s3,
            dav,
            drive,
            root,
            folder: evidence,
            file,
            hold,
        };
        let put = gate.s3("PUT", "held/held.txt", &["--data-binary", VERSIONS[2]]);
        assert_eq!(put.status, 200, "{}", put.body);
        let put = gate
            .dav
            .curl("PUT", "held/held.txt", &["--data-binary", VERSIONS[3]]);
        assert_eq!(put.status, 204, "{}", put.body);
        gate.assert_intact("before").await;
        gate
    }

    /// An S3 request, signed.
    fn s3(&self, method: &str, key: &str, args: &[&str]) -> Answer {
        let signed = ["--aws-sigv4", "aws:amz:us-east-1:s3"];
        self.s3.curl(method, key, &[&signed[..], args].concat())
    }

    /// Every version reads as it was written, and the file is served on every protocol.
    async fn assert_intact(&self, after: &str) {
        assert_eq!(contents(&self.member, self.file).await, VERSIONS, "{after}");
        let current = VERSIONS[VERSIONS.len() - 1];
        for answer in [
            self.s3("GET", "held/held.txt", &[]),
            self.dav.curl("GET", "held/held.txt", &[]),
        ] {
            assert_eq!((answer.status, &*answer.body), (200, current), "{after}");
        }
    }

    /// The file is in the trash, and comes back as it was.
    async fn assert_trashed_whole(&self, after: &str) {
        let file = self.member.get_file(self.file).await.unwrap();
        assert!(file.trashed, "{after}");
        self.member.restore_file(self.file).await.unwrap();
        self.assert_intact(after).await;
    }

    async fn sql(&self, sql: &str) -> i64 {
        let url = self.office.cluster.database_url();
        let mut conn = PgConnection::connect(url).await.unwrap();
        sqlx::query_scalar(AssertSqlSafe(sql.to_owned()))
            .fetch_one(&mut conn)
            .await
            .unwrap()
    }

    async fn held_rows(&self) -> i64 {
        self.sql(&format!("{HELD_ROWS}'{}'", self.file)).await
    }

    async fn is_gone(&self, file: Uuid) -> Option<()> {
        let found = self.member.get_file(file).await;
        let code = found.err()?.code();
        assert_eq!(code, Some(ErrorCode::NotFound));
        Some(())
    }
}

fn assert_retained<T: std::fmt::Debug>(deletion: Result<T, Error>) {
    let err = deletion.unwrap_err();
    assert_eq!(
        (err.status(), err.code()),
        (Some(409), Some(ErrorCode::Retained)),
        "{err}"
    );
    let problem = serde_json::to_value(err.problem().unwrap()).unwrap();
    assert_eq!(problem["detail"], KEPT, "{problem}");
}

// --- REST ---------------------------------------------------------------------------------------

impl Gate {
    /// P5, P6, P9 and P1: permanent deletes are refused, live and in the trash.
    async fn deletes_over_rest(&self) {
        let member = &self.member;
        let old = versions(member, self.file).await[0].id;
        assert_retained(member.delete_version(self.file, old).await);
        for node in [self.file, self.folder] {
            assert_retained(member.delete_file(node).await);
        }
        self.assert_intact("permanent deletes over REST").await;

        let free = upload(member, self.root, "free.txt", "free").await;
        for node in [self.file, free] {
            member.trash_file(node).await.unwrap();
        }
        assert_retained(member.delete_file(self.file).await);
        let emptied = member.empty_trash(self.drive).await.unwrap();
        assert_eq!((emptied.deleted, emptied.kept), (1, 1));
        self.assert_trashed_whole("emptying the trash").await;
    }

    /// P15 to P17: no key of the content is destroyed, and a rotation leaves it readable.
    async fn keys_over_rest(&self) {
        let version_id = Some(versions(&self.member, self.file).await[0].id);
        let blob = ShredRequest {
            target: ShredTarget::Blob,
            version_id,
            confirm_tenant_id: None,
        };
        let tenant = ShredRequest {
            target: ShredTarget::Tenant,
            version_id: None,
            confirm_tenant_id: Some(self.counsel.get_me().await.unwrap().tenant_id),
        };
        for request in [blob, tenant] {
            assert_retained(self.counsel.shred_keys(&request).await);
        }
        self.counsel.rotate_keys().await.unwrap();
        until("the rotation", || async {
            let rotation = self.counsel.key_status().await.unwrap().rotation;
            (rotation?.state == RotationState::Completed).then_some(())
        })
        .await;
        self.assert_intact("shredding and rotation").await;
    }

    /// P11, P20, P21, P26 and P28: what is deleted around the file takes nothing of it.
    async fn what_is_around_it_goes(&self) {
        let member = &self.member;
        let link = CreateLinkRequest {
            role: LinkRole::View,
            expires_at: None,
            password: None,
            max_downloads: None,
        };
        let link = member.create_link(self.file, &link).await.unwrap().link.id;
        member.revoke_link(link).await.unwrap();
        let comment = CreateCommentRequest {
            body: "a remark".into(),
            anchor: None,
            parent_id: None,
        };
        let comment = member.create_comment(self.file, &comment).await.unwrap().id;
        member.delete_comment(self.file, comment).await.unwrap();
        // The same content again shares the held blob: only its staged copy goes.
        let twin = upload(member, self.root, "twin.txt", VERSIONS[0]).await;
        member.delete_file(twin).await.unwrap();
        let session = self.open_an_upload().await;
        member.terminate_upload(session).await.unwrap();
        self.an_infected_upload_is_deleted().await;
        self.assert_intact("deletions around it").await;
    }

    /// P11: a hold on the folder does not keep what the virus scan refuses there.
    async fn an_infected_upload_is_deleted(&self) {
        let request = CreateFileRequestRequest {
            title: "Receipts".into(),
            instructions: None,
            max_file_bytes: Some(100),
            max_files: None,
            max_total_bytes: None,
            allowed_mime_types: vec![],
            require_sign_in: false,
            expires_at: None,
        };
        let created = self.member.create_file_request(self.folder, &request).await;
        let created = created.unwrap();
        let query = RequestUploadQuery {
            name: "receipt.txt".into(),
            uploader_name: Some("Ann".into()),
        };
        let send = |body: String| {
            self.member
                .upload_to_file_request(&created.token, &query, body)
        };
        let large = send("x".repeat(101)).await.unwrap_err();
        assert_eq!(large.status(), Some(413), "{large}");
        send(EICAR.into()).await.unwrap();
        let received = "SELECT count(*) FROM nodes WHERE name = 'receipt.txt'";
        self.until_none(received).await;
        let request = created.request.id;
        self.member.delete_file_request(request).await.unwrap();
    }
}

// --- S3 -----------------------------------------------------------------------------------------

const DELETE_OBJECTS: &str = "<Delete><Object><Key>held/held.txt</Key></Object></Delete>";

impl Gate {
    /// P2 and P23: deletes only trash, and nothing pretends to delete a version or lock one.
    async fn deletes_over_s3(&self) {
        let held = "held/held.txt";
        for (method, key, header) in [
            ("DELETE", "held/held.txt?versionId=1", "accept: */*"),
            ("DELETE", held, "x-amz-bypass-governance-retention: true"),
            ("PUT", held, "x-amz-object-lock-legal-hold: OFF"),
        ] {
            let refused = self.s3(method, key, &["-H", header]);
            assert_eq!(refused.status, 501, "{method} {key}: {}", refused.body);
        }
        self.assert_intact("refused S3 requests").await;

        let deleted = self.s3("DELETE", held, &[]);
        assert_eq!(deleted.status, 204, "{}", deleted.body);
        assert_eq!(self.s3("GET", held, &[]).status, 404);
        self.assert_trashed_whole("DeleteObject").await;
        let deleted = self.s3("POST", "?delete=", &["--data-binary", DELETE_OBJECTS]);
        assert!(deleted.body.contains("<Deleted>"), "{}", deleted.body);
        self.assert_trashed_whole("DeleteObjects").await;

        let started = self.s3("POST", &format!("{held}?uploads="), &[]);
        let (_, id) = started.body.split_once("<UploadId>").unwrap();
        let (id, _) = id.split_once('<').unwrap();
        let part = format!("{held}?partNumber=1&uploadId={id}");
        let sent = self.s3("PUT", &part, &["--data-binary", "a part"]);
        assert_eq!(sent.status, 200, "{}", sent.body);
        let aborted = self.s3("DELETE", &format!("{held}?uploadId={id}"), &[]);
        assert_eq!(aborted.status, 204, "{}", aborted.body);
        self.assert_intact("an aborted multipart upload").await;
    }
}

// --- WebDAV -------------------------------------------------------------------------------------

impl Gate {
    /// P3 and P4: deletes and overwrites only trash, and a safe save merges nothing.
    async fn deletes_over_webdav(&self) {
        let deleted = self.dav.curl("DELETE", "held/held.txt", &[]);
        assert_eq!(deleted.status, 204, "{}", deleted.body);
        self.assert_trashed_whole("DELETE").await;

        upload(&self.member, self.root, "other.txt", "other").await;
        self.rename("other.txt", "held/held.txt", 204);
        let other = self.dav.curl("GET", "held/held.txt", &[]);
        assert_eq!(other.body, "other");
        self.rename("held/held.txt", "other.txt", 201);
        self.assert_trashed_whole("a MOVE onto it").await;

        self.a_safe_save_keeps_both_files().await;
    }

    fn rename(&self, from: &str, to: &str, expected: u16) {
        let destination = format!("Destination: {}/{to}", self.dav.url);
        let moved = self.dav.curl("MOVE", from, &["-H", &destination]);
        assert_eq!(moved.status, expected, "{from} to {to}: {}", moved.body);
    }

    /// P4: what an app does that writes a new file and deletes the old one.
    async fn a_safe_save_keeps_both_files(&self) {
        self.rename("held/held.txt", "held/held.txt.bak", 201);
        let saved = ["--data-binary", "saved"];
        assert_eq!(self.dav.curl("PUT", "held/held.txt", &saved).status, 201);
        let deleted = self.dav.curl("DELETE", "held/held.txt.bak", &[]);
        assert_eq!(deleted.status, 204, "{}", deleted.body);
        let saved = self.child("held.txt").await;
        assert_ne!(saved, self.file, "not merged into the held file");
        assert_eq!(contents(&self.member, saved).await, ["saved"]);
        assert_eq!(contents(&self.member, self.file).await, VERSIONS);

        assert_retained(self.member.delete_file(saved).await);
        self.rename("held/held.txt", "held/saved.txt", 201);
        self.member.restore_file(self.file).await.unwrap();
        self.rename("held/held.txt.bak", "held/held.txt", 201);
        self.assert_intact("a safe save").await;
    }

    /// The file named `name` in the held folder.
    async fn child(&self, name: &str) -> Uuid {
        let query = ListFilesQuery {
            parent_id: Some(self.folder),
            ..ListFilesQuery::default()
        };
        let files = self.member.list_files(&query).await.unwrap().files;
        files.iter().find(|f| f.name == name).expect(name).id
    }
}

// --- the node's own jobs ------------------------------------------------------------------------

impl Gate {
    /// P7, P10, P18 and P22, all due at the next start: the trash purge and version pruning by a
    /// policy of a day and one version, blob GC and the upload expiry take what nothing keeps.
    async fn automatic_deletion(&mut self) {
        self.keep_a_day_and_one_version().await;
        let versioned = self.file_with_two_versions("old.txt").await;
        let rubbish = upload(&self.member, self.root, "rubbish.txt", "rubbish").await;
        self.open_an_upload().await;
        for file in [self.file, rubbish] {
            self.member.trash_file(file).await.unwrap();
        }
        let unreferenced = "SELECT count(*) FROM blobs WHERE refcount = 0";
        assert!(self.sql(unreferenced).await > 0, "blob GC has work");
        self.age_everything().await;
        self.restart().await;
        self.assert_first_passes(versioned, rubbish).await;
        self.assert_trashed_whole("automatic deletion").await;
        self.prune_again().await;
    }

    async fn assert_first_passes(&self, versioned: Uuid, rubbish: Uuid) {
        until("the rubbish to be purged", || self.is_gone(rubbish)).await;
        self.assert_pruned(versioned).await;
        // The purge released newer ones, whose day of grace has only begun.
        self.until_none(
            "SELECT count(*) FROM blobs
             WHERE refcount = 0 AND gc_candidate_at < now() - interval '2 days'",
        )
        .await;
        self.until_none("SELECT count(*) FROM uploads").await;
    }

    /// Out of the trash, the held file's old versions are due as well: one more pass over them.
    async fn prune_again(&mut self) {
        let versioned = self.file_with_two_versions("next.txt").await;
        self.age_everything().await;
        self.restart().await;
        self.assert_pruned(versioned).await;
        self.assert_intact("pruning").await;
    }

    async fn file_with_two_versions(&self, name: &str) -> Uuid {
        let file = upload(&self.member, self.root, name, "old").await;
        new_version(&self.member, file, "new").await;
        file
    }

    async fn assert_pruned(&self, file: Uuid) {
        until("the old version to be pruned", || async {
            (versions(&self.member, file).await.len() == 1).then_some(())
        })
        .await;
        assert_eq!(contents(&self.member, file).await, ["new"]);
    }

    /// A resumable upload to the held file that nobody finishes.
    async fn open_an_upload(&self) -> Uuid {
        let session = NewUpload {
            target: UploadTarget::NewVersion { file_id: self.file },
            length: 10,
            mime_type: None,
        };
        self.member.create_upload(&session).await.unwrap()
    }

    async fn until_none(&self, count: &str) {
        until(count, || async {
            (self.sql(count).await == 0).then_some(())
        })
        .await;
    }

    async fn keep_a_day_and_one_version(&self) {
        let rules = RetentionRules {
            trash_days: Some(TrashDays::Days(1)),
            version_keep_last: Some(1),
            version_keep_days: None,
        };
        let preview = PreviewRetentionRequest {
            scope: TENANT_SCOPE.into(),
            rules,
        };
        let preview = self
            .counsel
            .preview_retention_policy(&preview)
            .await
            .unwrap();
        let put = PutRetentionPolicyRequest {
            rules,
            confirmation_token: preview.confirmation_token,
        };
        let policy = self.counsel.put_retention_policy(TENANT_SCOPE, &put).await;
        assert!(policy.unwrap().pending.is_some(), "it waits for 72 hours");
    }

    /// Moves everything a job waits for 40 days into the past.
    async fn age_everything(&self) {
        let aged = "WITH n AS (
                 UPDATE nodes SET trashed_at = trashed_at - interval '40 days'
                 WHERE trashed_at IS NOT NULL),
             v AS (UPDATE versions SET created_at = created_at - interval '40 days'),
             b AS (UPDATE blobs SET gc_candidate_at = gc_candidate_at - interval '40 days'
                   WHERE gc_candidate_at IS NOT NULL),
             u AS (UPDATE uploads SET expires_at = expires_at - interval '40 days'),
             p AS (UPDATE retention_policies SET created_at = created_at - interval '40 days',
                                                 effective_at = effective_at - interval '40 days')
             SELECT 0::bigint";
        self.sql(aged).await;
    }

    /// Stops the node and starts it again, whose worker runs every job at once.
    async fn restart(&mut self) {
        self.node.terminate();
        assert!(self.node.wait_exit().success());
        self.node = self.office.cluster.start("api,worker,s3,dav").await;
        self.member = self.office.member_on(&self.node);
        self.counsel = self.office.counsel_on(&self.node);
    }

    /// Once the hold is lifted the same deletes go through, so it was the hold that stopped them.
    async fn lifted(&self) {
        let lift = ReleaseHoldRequest {
            reason: "settled".into(),
            confirm_name: self.hold.name.clone(),
        };
        let hold = self.counsel.release_legal_hold(self.hold.id, &lift).await;
        assert!(hold.unwrap().release.is_some());
        let old = versions(&self.member, self.file).await[0].id;
        self.member.delete_version(self.file, old).await.unwrap();
        self.member.delete_file(self.folder).await.unwrap();
        self.is_gone(self.file).await.unwrap();
        assert_eq!(self.held_rows().await, 0);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_file_survives_every_deletion_over_rest_s3_and_webdav() {
    let Some((database, s3)) = backing_services() else {
        return;
    };
    let mut gate = Gate::start(&database, &s3).await;
    gate.deletes_over_rest().await;
    gate.keys_over_rest().await;
    gate.what_is_around_it_goes().await;
    gate.deletes_over_s3().await;
    gate.deletes_over_webdav().await;
    gate.automatic_deletion().await;
    assert_eq!(gate.held_rows().await, 4);
    gate.lifted().await;
}
