//! `share`, `link` and `request` end to end (phase 4b task 3.3): a link printed with its
//! expiry, exit 4 without share rights, and each command's round trip.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod sharing_harness;

use std::sync::Arc;
use std::time::Duration;

use rustdrive_cli::{Env, Exit};
use rustdrive_client::auth::FileTokenStore;
use rustdrive_client::types::sharing::CreateGroupRequest;
use sharing_harness::{Harness, User, unique};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

const WEEK: Duration = Duration::from_hours(7 * 24);

/// `expires` is about `lifetime` from now (the command ran within the last minute).
fn assert_expires_in(expires: &str, lifetime: Duration) {
    let at = OffsetDateTime::parse(expires, &Rfc3339).unwrap();
    let left = at - OffsetDateTime::now_utc();
    let lifetime = time::Duration::try_from(lifetime).unwrap();
    assert!(
        left <= lifetime && left > lifetime - time::Duration::minutes(1),
        "expires {expires}: {left} left"
    );
}

async fn a_link_prints_its_url_and_expiry(h: &Harness) {
    let name = unique("report");
    let root = h.personal_root(&h.owner).await;
    h.mkdir(&h.owner, root, &name).await;
    let path = format!("drive:/{name}");

    let created = h
        .run(
            &h.owner,
            &["link", "create", &path, "--role", "view", "--expires", "7d"],
        )
        .await;
    assert_eq!(created.exit, Exit::Success, "{created:?}");
    let lines: Vec<&str> = created.out.lines().collect();
    assert_eq!(lines.len(), 2, "{created:?}");
    assert!(lines[0].contains("/s/"), "the URL first: {created:?}");
    let expires = lines[1].strip_prefix("expires: ").expect("an expiry line");
    assert_expires_in(expires, WEEK);

    // With --json: the created link, its password read from stdin and its download cap.
    let args = [
        "--json",
        "link",
        "create",
        &path,
        "--role",
        "view",
        "--expires",
        "12h",
        "--password-stdin",
        "--max-downloads",
        "3",
    ];
    let json = h.run_with_input(&h.owner, &args, "s3cret-pass\n").await;
    assert_eq!(json.exit, Exit::Success, "{json:?}");
    let doc = json.json();
    assert!(doc["url"].as_str().unwrap().contains("/s/"));
    assert_eq!(doc["link"]["hasPassword"], true);
    assert_eq!(doc["link"]["maxDownloads"], 3);
    assert_expires_in(
        doc["link"]["expiresAt"].as_str().unwrap(),
        Duration::from_hours(12),
    );
}

/// `owner`'s new folder in their personal drive, as a remote path.
async fn owned_folder(h: &Harness, prefix: &str) -> String {
    let root = h.personal_root(&h.owner).await;
    let name = unique(prefix);
    h.mkdir(&h.owner, root, &name).await;
    format!("drive:/{name}")
}

async fn links_are_listed_and_revoked(h: &Harness) {
    let path = owned_folder(h, "deck").await;
    let created = h.run(&h.owner, &["--json", "link", "create", &path]).await;
    let link_id = created.json()["link"]["id"].as_str().unwrap().to_owned();

    let listed = h.run(&h.owner, &["link", "list", &path]).await;
    let listed = listed.expect(Exit::Success).out_has("expires never");
    assert!(listed.out.starts_with(&link_id), "{listed:?}");

    h.run(&h.owner, &["link", "revoke", &path, &link_id])
        .await
        .expect(Exit::Success)
        .out_has(&format!("revoked link {link_id}"));
    let listed = h.run(&h.owner, &["--json", "link", "list", &path]).await;
    assert!(!listed.json()[0]["revokedAt"].is_null(), "{listed:?}");
}

/// A mistyped path never revokes another node's link.
async fn a_link_is_revoked_on_its_own_node_only(h: &Harness) {
    let path = owned_folder(h, "deck").await;
    let other = owned_folder(h, "other").await;
    let created = h.run(&h.owner, &["--json", "link", "create", &path]).await;
    let link_id = created.json()["link"]["id"].as_str().unwrap().to_owned();

    h.run(&h.owner, &["link", "revoke", &other, &link_id])
        .await
        .expect(Exit::Failure)
        .err_has("has no link");
    let listed = h.run(&h.owner, &["--json", "link", "list", &path]).await;
    assert!(listed.json()[0]["revokedAt"].is_null(), "{listed:?}");
}

async fn sharing_without_share_rights_is_exit_4(h: &Harness) {
    // The member edits the team drive's files but does not manage them.
    let team = unique("team");
    let root = h.team_drive(&team).await;
    let name = unique("plan");
    h.mkdir(&h.owner, root, &name).await;
    let path = format!("{team}:/{name}");

    let owner = h.owner.subject.as_str();
    let share = ["share", "add", &path, "--user", owner, "--role", "viewer"];
    let denied = h.run(&h.member, &share).await.expect(Exit::Forbidden);
    assert!(denied.err.starts_with("rustdrive: "), "{denied:?}");
    assert_eq!(denied.out, "");

    h.run(&h.member, &["link", "create", &path])
        .await
        .expect(Exit::Forbidden);
    let json = h.run(&h.member, &["--json", "link", "list", &path]).await;
    assert_eq!(
        json.expect(Exit::Forbidden).json_error()["error"]["exitCode"],
        4
    );

    // The organizer may.
    h.run(&h.owner, &share).await.expect(Exit::Success);
}

async fn a_user_permission_is_added_listed_and_removed(h: &Harness) {
    let path = owned_folder(h, "budget").await;
    let member = h.member.subject.as_str();

    let add = [
        "share",
        "add",
        &path,
        "--user",
        member,
        "--role",
        "commenter",
    ];
    let added = h.run(&h.owner, &add).await.expect(Exit::Success);
    assert!(
        added.out.starts_with(&format!("granted {path}: ")),
        "{added:?}"
    );
    let added = added.out_has(&format!("commenter  user:{member}"));

    let listed = h.run(&h.owner, &["--json", "share", "list", &path]).await;
    let permissions = listed.json();
    let mine = permissions
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["subject"]["id"] == member)
        .expect("the member's permission");
    let id = mine["id"].as_str().unwrap();
    assert!(added.out.contains(id), "{added:?}");

    let removed = h.run(&h.owner, &["share", "remove", &path, id]).await;
    let removed = removed.expect(Exit::Success);
    assert_eq!(
        removed.out,
        format!("removed permission {id} from {path}\n")
    );
    let listed = h.run(&h.owner, &["share", "list", &path]).await;
    assert!(!listed.out.contains(member), "{listed:?}");
}

/// A group permission, and `share remove` through another path never removing it.
async fn a_group_permission_is_removed_on_its_own_node_only(h: &Harness) {
    let path = owned_folder(h, "roadmap").await;
    let other = owned_folder(h, "other").await;
    let request = CreateGroupRequest {
        name: unique("team"),
    };
    let group = h.admin.client.create_group(&request).await.unwrap().id;
    let group = group.to_string();

    let add = [
        "--json", "share", "add", &path, "--group", &group, "--role", "viewer",
    ];
    let added = h.run(&h.owner, &add).await.expect(Exit::Success).json();
    assert_eq!(added["subject"]["type"], "group", "{added}");
    assert_eq!(added["subject"]["id"], group.as_str(), "{added}");
    let id = added["id"].as_str().unwrap().to_owned();
    let listed = h.run(&h.owner, &["share", "list", &path]).await;
    listed
        .expect(Exit::Success)
        .out_has(&format!("{id}  viewer  group:{group}"));

    h.run(&h.owner, &["share", "remove", &other, &id])
        .await
        .expect(Exit::Failure);
    h.run(&h.owner, &["share", "list", &path])
        .await
        .out_has(&format!("{id}  viewer  group:{group}"));
    h.run(&h.owner, &["share", "remove", &path, &id])
        .await
        .expect(Exit::Success);
}

async fn the_organization_is_granted_with_everyone(h: &Harness) {
    let path = owned_folder(h, "handbook").await;
    let mut args = vec!["--json".to_owned()];
    args.extend(h.org_args().await);
    args.extend(["share", "add", &path, "--everyone", "--role", "viewer"].map(String::from));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let org = h.run(&h.owner, &args).await.expect(Exit::Success);
    assert_eq!(org.json()["subject"]["type"], "org");

    h.run(&h.owner, &["share", "remove", &path, "not-an-id"])
        .await
        .expect(Exit::Usage)
        .err_has("not a permission ID");
}

async fn a_file_request_is_created_and_listed(h: &Harness) {
    let path = owned_folder(h, "inbox").await;
    let create = [
        "request",
        "create",
        &path,
        "--title",
        "Receipts",
        "--instructions",
        "PDF only",
        "--expires",
        "7d",
        "--max-files",
        "5",
    ];
    let created = h.run(&h.owner, &create).await.expect(Exit::Success);
    let lines: Vec<&str> = created.out.lines().collect();
    assert!(lines[0].contains("/r/"), "{created:?}");
    assert_expires_in(lines[1].strip_prefix("expires: ").unwrap(), WEEK);

    let listed = h.run(&h.owner, &["--json", "request", "list", &path]).await;
    let request = &listed.json()[0];
    assert_eq!(request["title"], "Receipts");
    assert_eq!(request["instructions"], "PDF only");
    assert_eq!(request["maxFiles"], 5);

    // The member's `drive:` is their own personal drive: the owner's folder is not there.
    h.run(&h.member, &["request", "list", &path])
        .await
        .expect(Exit::Failure)
        .err_has("not found");
}

/// A request is closed only through its own folder.
async fn a_file_request_is_closed(h: &Harness) {
    let path = owned_folder(h, "inbox").await;
    let elsewhere = owned_folder(h, "elsewhere").await;
    let created = h
        .run(
            &h.owner,
            &["--json", "request", "create", &path, "--title", "Scans"],
        )
        .await;
    let id = created.json()["request"]["id"].as_str().unwrap().to_owned();

    h.run(&h.owner, &["request", "close", &elsewhere, &id])
        .await
        .expect(Exit::Failure)
        .err_has("has no file request");
    let closed = h.run(&h.owner, &["request", "close", &path, &id]).await;
    let closed = closed.expect(Exit::Success).out_has("  closed 20");
    assert!(
        closed.out.starts_with(&format!("closed: {id}")),
        "{closed:?}"
    );
}

async fn a_missing_path_is_reported(h: &Harness) {
    let path = format!("drive:/{}/nested", unique("missing"));
    let outcome = h.run(&h.owner, &["share", "list", &path]).await;
    let outcome = outcome.expect(Exit::Failure);
    assert_eq!(outcome.err, format!("rustdrive: `{path}` not found\n"));
    h.run(&h.owner, &["link", "list", "No Such Drive:/x"])
        .await
        .expect(Exit::Failure)
        .err_has("no drive named `No Such Drive`");
}

on_both!(link_create, a_link_prints_its_url_and_expiry);
on_both!(link_list_revoke, links_are_listed_and_revoked);
on_both!(link_revoke_own_node, a_link_is_revoked_on_its_own_node_only);
on_both!(no_share_rights, sharing_without_share_rights_is_exit_4);
on_both!(share_user, a_user_permission_is_added_listed_and_removed);
on_both!(
    share_group,
    a_group_permission_is_removed_on_its_own_node_only
);
on_both!(share_everyone, the_organization_is_granted_with_everyone);
on_both!(request_create, a_file_request_is_created_and_listed);
on_both!(request_close, a_file_request_is_closed);
on_both!(missing_paths, a_missing_path_is_reported);

#[tokio::test]
async fn without_a_session_commands_exit_3() {
    let h = Harness::fakes().await;
    let dir = tempfile::tempdir().unwrap();
    let empty = FileTokenStore::new(dir.path().join("tokens.json"));
    let stranger = User {
        subject: "stranger".into(),
        env: Env {
            tokens: Some(Arc::new(empty)),
            state_dir: Some(dir.path().join("state")),
        },
        client: h.member.client.clone(),
    };
    let outcome = h.run(&stranger, &["share", "list", "drive:/"]).await;
    assert_eq!(outcome.exit, Exit::Unauthenticated, "{outcome:?}");
    assert!(outcome.err.contains("rustdrive login"), "{outcome:?}");
}
