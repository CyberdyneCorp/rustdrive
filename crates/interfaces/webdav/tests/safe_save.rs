//! Safe saves (change `dav-safe-save-identity`): an app that renames the original away, moves
//! a new file into its place and deletes the renamed original keeps the original node, once
//! the DELETE merges the new file into it.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod common;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Dav, empty, put, transfer};
use rustdrive_application::credentials::CredentialScope;
use rustdrive_application::fakes::FakeWorld;
use rustdrive_application::ports::PageRequest;
use rustdrive_application::usecases::comments::{NewComment, create_comment, list_comments};
use rustdrive_application::usecases::legal_holds::{HoldOn, PlaceHold, place_hold};
use rustdrive_application::usecases::links::{CreateLink, create_link, list_links};
use rustdrive_application::usecases::sharing::grants::{self, NewGrant};
use rustdrive_application::usecases::tree::{self, SAFE_SAVE_REASON};
use rustdrive_domain::{
    DriveId, DriveRole, EventKind, LinkRole, Node, NodeId, ShareRole, Subject, SubjectId,
};

const ALL: CredentialScope = CredentialScope::UNRESTRICTED;

/// The names of the recorded macOS 27 `TextEdit` save of `Acme/SomeFile.md`.
const NAME: &str = "SomeFile.md";
const TEMP: &str = "SomeFile.md.sb-2f95bee3-va4WtZ";
const BACKUP: &str = "SomeFile.md.sb-2f95bee3-QiC7kN";
const DOUBLE: &str = "._SomeFile.md";
const DOUBLE_BACKUP: &str = "._SomeFile.md.sb-2f95bee3-QiC7kN";

const NEW_CONTENT: &[u8] = b"# Some file\n\nThe text TextEdit saved.\n";

async fn send(dav: &Dav, req: Request<Body>, expected: StatusCode) {
    let what = format!("{} {}", req.method(), req.uri());
    let res = dav.send(req).await;
    assert_eq!(res.status, expected, "{what}: {}", res.text());
}

async fn put_ok(dav: &Dav, uri: &str, auth: &str, data: &[u8]) {
    let res = dav.send(put(uri, auth, data)).await;
    assert!(res.status.is_success(), "PUT {uri}: {}", res.status);
}

async fn rename(dav: &Dav, from: &str, to: &str, auth: &str) {
    send(dav, transfer("MOVE", from, to, auth), StatusCode::CREATED).await;
}

/// The live node named `name` in `parent`.
async fn child(dav: &Dav, parent: NodeId, name: &str) -> Option<Node> {
    dav.nodes(name)
        .await
        .into_iter()
        .find(|n| n.parent == Some(parent))
}

/// The names of the trash roots of `drive`.
async fn trash_names(dav: &Dav, drive: DriveId) -> Vec<String> {
    let ctx = dav.world.ctx("alice");
    let trash = tree::list_trash(&dav.world.services, &ctx, drive, &PageRequest::first(50))
        .await
        .unwrap();
    trash
        .items
        .iter()
        .map(|v| v.node.name.as_str().to_owned())
        .collect()
}

/// Alice's personal drive with folder `Acme` holding `SomeFile.md` (two versions) and its
/// `AppleDouble` file. Returns the drive, the folder and the file.
async fn acme(dav: &Dav, auth: &str) -> (DriveId, Node, Node) {
    let (drive, _) = dav.world.personal_drive("alice").await;
    send(
        dav,
        empty("MKCOL", "/dav/personal/Acme", auth),
        StatusCode::CREATED,
    )
    .await;
    put_ok(dav, "/dav/personal/Acme/SomeFile.md", auth, b"first draft").await;
    put_ok(dav, "/dav/personal/Acme/SomeFile.md", auth, b"second draft").await;
    put_ok(
        dav,
        "/dav/personal/Acme/._SomeFile.md",
        auth,
        b"double original",
    )
    .await;
    let folder = dav.node("Acme").await;
    let file = child(dav, folder.id, NAME).await.unwrap();
    (drive.id, folder, file)
}

/// Sends each request in order, expecting `201` for MKCOL and MOVE and `204` otherwise.
async fn send_all(dav: &Dav, auth: &str, requests: &[(&str, String, Option<String>)]) {
    for (method, uri, to) in requests {
        let (req, status) = match (*method, to) {
            ("MOVE", Some(to)) => (transfer("MOVE", uri, to, auth), StatusCode::CREATED),
            ("MKCOL", _) => (empty("MKCOL", uri, auth), StatusCode::CREATED),
            _ => (empty(method, uri, auth), StatusCode::NO_CONTENT),
        };
        send(dav, req, status).await;
    }
}

/// A grant, a share link and a comment on `node`.
async fn attach_to(dav: &Dav, node: NodeId) {
    let ctx = dav.world.ctx("alice");
    let s = &dav.world.services;
    dav.world.join("bob").await;
    let subject = Subject::User(SubjectId::new("bob"));
    let role = ShareRole::Viewer;
    grants::grant(
        s,
        &ctx,
        NewGrant {
            node,
            subject,
            role,
        },
    )
    .await
    .unwrap();
    let link = CreateLink {
        node,
        role: LinkRole::View,
        expires_at: None,
        password: None,
        max_downloads: None,
    };
    create_link(s, &ctx, link).await.unwrap();
    let comment = NewComment {
        node,
        body: "keep me".into(),
        anchor: None,
        parent: None,
    };
    create_comment(s, &ctx, comment).await.unwrap();
}

/// The grant, the share link and the comment of [`attach_to`] are still on `node`.
async fn assert_attached(dav: &Dav, node: NodeId) {
    let ctx = dav.world.ctx("alice");
    let s = &dav.world.services;
    let page = PageRequest::first(10);
    let shared = grants::list(s, &ctx, node, &page).await.unwrap();
    assert_eq!(shared.items.len(), 1, "the grant stays");
    let links = list_links(s, &ctx, node, &page).await.unwrap();
    assert_eq!(links.items.len(), 1, "the link stays");
    let threads = list_comments(s, &ctx, node, None, &page).await.unwrap();
    assert_eq!(threads.items.len(), 1, "the comment stays");
}

/// The recorded `TextEdit` save of `Acme/SomeFile.md` up to the DELETEs of the backups, which
/// it returns (the file's and the `AppleDouble` file's).
async fn textedit_save(dav: &Dav, auth: &str) -> [String; 2] {
    let dir = "/dav/personal/Acme";
    let temp = format!("{dir}/{TEMP}");
    send_all(dav, auth, &[("MKCOL", format!("{temp}/"), None)]).await;
    put_ok(dav, &format!("{temp}/{NAME}"), auth, b"").await;
    put_ok(dav, &format!("{temp}/{NAME}"), auth, NEW_CONTENT).await;
    for data in [&b"double 1"[..], b"double 2", b"double 3"] {
        put_ok(dav, &format!("{temp}/{DOUBLE}"), auth, data).await;
    }
    let path = |dir: &str, name: &str| format!("{dir}/{name}");
    let moves = [
        (path(dir, NAME), path(dir, BACKUP)),
        (path(dir, DOUBLE), path(dir, DOUBLE_BACKUP)),
        (path(&temp, NAME), path(dir, NAME)),
        (path(&temp, DOUBLE), path(dir, DOUBLE)),
    ];
    let moves: Vec<_> = moves
        .into_iter()
        .map(|(a, b)| ("MOVE", a, Some(b)))
        .collect();
    send_all(dav, auth, &moves).await;
    [path(dir, BACKUP), path(dir, DOUBLE_BACKUP)]
}

#[tokio::test]
async fn a_textedit_save_keeps_the_original_node_its_history_and_what_is_attached_to_it() {
    let dav = Dav::new().await;
    let alice = dav.login("alice", ALL);
    let (drive, folder, original) = acme(&dav, &alice).await;
    let double = child(&dav, folder.id, DOUBLE).await.unwrap();
    attach_to(&dav, original.id).await;

    let backups = textedit_save(&dav, &alice).await;
    let saved = child(&dav, folder.id, NAME).await.unwrap();
    let saved_double = child(&dav, folder.id, DOUBLE).await.unwrap();
    assert_ne!(
        saved.id, original.id,
        "until the merge the saved file is a node of its own"
    );
    let temp = format!("/dav/personal/Acme/{TEMP}/");
    let deletes = [temp, backups[0].clone(), backups[1].clone()];
    let deletes: Vec<_> = deletes
        .into_iter()
        .map(|uri| ("DELETE", uri, None))
        .collect();
    send_all(&dav, &alice, &deletes).await;

    let file = child(&dav, folder.id, NAME).await.unwrap();
    assert_eq!(file.id, original.id, "the saved file is the original node");
    assert_eq!(
        dav.version_count(original.id).await,
        3,
        "two old versions and the new one"
    );
    let state = dav.world.uow.state().await;
    assert_eq!(
        state.versions.versions[&file.current_version.unwrap()].number,
        3
    );
    for id in [saved.id, saved_double.id] {
        assert!(
            !state.tree.nodes.contains_key(&id),
            "the saved file is gone for good"
        );
    }
    drop(state);
    assert_eq!(file.size, NEW_CONTENT.len() as u64);
    let got = dav
        .send(empty("GET", "/dav/personal/Acme/SomeFile.md", &alice))
        .await;
    assert_eq!(got.body.as_ref(), NEW_CONTENT);
    assert_eq!(child(&dav, folder.id, DOUBLE).await.unwrap().id, double.id);
    let got = dav
        .send(empty("GET", "/dav/personal/Acme/._SomeFile.md", &alice))
        .await;
    assert_eq!(got.body.as_ref(), b"double 3");
    assert_attached(&dav, original.id).await;
    for backup in &backups {
        let gone = dav.send(empty("GET", backup, &alice)).await;
        assert_eq!(gone.status, StatusCode::NOT_FOUND, "{backup}");
    }
    let trash = trash_names(&dav, drive).await;
    assert_eq!(trash, [TEMP], "only the emptied temporary folder");
    assert_merge_events(&dav, &original, &double, &saved_double).await;
}

/// Two merges, each `file.deleted`, `version.created` and `file.renamed`.
async fn assert_merge_events(dav: &Dav, original: &Node, double: &Node, saved_double: &Node) {
    let deleted = dav.world.uow.events_of(EventKind::FileDeleted).await;
    assert_eq!(deleted.len(), 2);
    assert!(
        deleted
            .iter()
            .all(|e| e.payload["reason"] == SAFE_SAVE_REASON)
    );
    let created = dav.world.uow.events_of(EventKind::VersionCreated).await;
    let merged = created.last().unwrap();
    assert_eq!(merged.node, Some(double.id));
    assert_eq!(merged.payload["merged_from"], saved_double.id.to_string());
    let renamed = dav.world.uow.events_of(EventKind::FileRenamed).await;
    let back = &renamed[renamed.len() - 2];
    assert_eq!(back.node, Some(original.id));
    assert_eq!(back.payload["name"]["old"], BACKUP);
    assert_eq!(back.payload["name"]["new"], NAME);
}

/// Who sends which part of a safe save.
struct Actors<'a> {
    /// Renames the original to the backup name.
    renamer: &'a str,
    /// Writes the new file in a temporary folder and moves it into place.
    saver: &'a str,
}

/// A safe save of `dir/SomeFile.md` up to the DELETE of the backup. Returns the saved file.
async fn save(dav: &Dav, dir: &str, actors: &Actors<'_>) -> Node {
    let temp = format!("{dir}/{TEMP}");
    let saver = actors.saver;
    send(dav, empty("MKCOL", &temp, saver), StatusCode::CREATED).await;
    put_ok(dav, &format!("{temp}/{NAME}"), saver, NEW_CONTENT).await;
    let original = format!("{dir}/{NAME}");
    rename(dav, &original, &format!("{dir}/{BACKUP}"), actors.renamer).await;
    rename(dav, &format!("{temp}/{NAME}"), &original, saver).await;
    send(dav, empty("DELETE", &temp, saver), StatusCode::NO_CONTENT).await;
    let files = dav.nodes(NAME).await;
    assert_eq!(files.len(), 1);
    files.into_iter().next().unwrap()
}

/// The DELETE of the backup trashed it, as without the merge: the saved file stays a node of
/// its own and the original is in the trash under the backup name.
async fn assert_not_merged(dav: &Dav, original: &Node, saved: &Node) {
    let file = dav.nodes(NAME).await;
    assert_eq!(file.len(), 1);
    assert_eq!(file[0].id, saved.id);
    let backup = dav.get_node(original.id).await;
    assert!(backup.is_trashed(), "the original is in the trash");
    assert_eq!(backup.name.as_str(), BACKUP);
    let deleted = dav.world.uow.events_of(EventKind::FileDeleted).await;
    assert!(deleted.is_empty(), "nothing is deleted for good");
}

async fn alone(dav: &Dav) -> (String, Node) {
    let alice = dav.login("alice", ALL);
    let (_, _, original) = acme(dav, &alice).await;
    (alice, original)
}

async fn delete_backup(dav: &Dav, dir: &str, auth: &str) {
    let backup = format!("{dir}/{BACKUP}");
    send(dav, empty("DELETE", &backup, auth), StatusCode::NO_CONTENT).await;
}

#[tokio::test]
async fn the_same_save_by_alice_alone_merges() {
    let dav = Dav::new().await;
    let (alice, original) = alone(&dav).await;
    let dir = "/dav/personal/Acme";
    let actors = Actors {
        renamer: &alice,
        saver: &alice,
    };
    save(&dav, dir, &actors).await;
    delete_backup(&dav, dir, &alice).await;
    assert_eq!(dav.node(NAME).await.id, original.id);
}

#[tokio::test]
async fn steps_by_another_user_are_no_safe_save() {
    for (renamer, saver, deleter) in [("alice", "bob", "alice"), ("alice", "alice", "bob")] {
        let dav = Dav::new().await;
        let (drive, _) = dav.world.shared_drive("Team Docs", "alice").await;
        dav.world
            .add_member(drive.id, "bob", DriveRole::Member)
            .await;
        let alice = dav.login("alice", ALL);
        let bob = dav.login("bob", ALL);
        let auth = |who: &str| if who == "alice" { &alice } else { &bob };
        let dir = "/dav/team-docs";
        put_ok(&dav, &format!("{dir}/{NAME}"), &alice, b"original").await;
        let original = dav.node(NAME).await;
        let actors = Actors {
            renamer: auth(renamer),
            saver: auth(saver),
        };
        let saved = save(&dav, dir, &actors).await;
        delete_backup(&dav, dir, auth(deleter)).await;
        assert_not_merged(&dav, &original, &saved).await;
    }
}

#[tokio::test]
async fn a_backup_deleted_after_the_window_is_trashed() {
    let dav = Dav::new().await;
    let (alice, original) = alone(&dav).await;
    let dir = "/dav/personal/Acme";
    let actors = Actors {
        renamer: &alice,
        saver: &alice,
    };
    let saved = save(&dav, dir, &actors).await;
    dav.world.clock.advance(Duration::from_secs(31));
    delete_backup(&dav, dir, &alice).await;
    assert_not_merged(&dav, &original, &saved).await;
}

#[tokio::test]
async fn a_zero_window_never_merges() {
    let dav = Dav::with_window(FakeWorld::new(), |_| {}, 0).await;
    let (alice, original) = alone(&dav).await;
    let dir = "/dav/personal/Acme";
    let actors = Actors {
        renamer: &alice,
        saver: &alice,
    };
    let saved = save(&dav, dir, &actors).await;
    delete_backup(&dav, dir, &alice).await;
    assert_not_merged(&dav, &original, &saved).await;
}

#[tokio::test]
async fn a_file_that_was_there_before_the_rename_is_not_merged() {
    // An older file of the same name, trashed before the original was created, comes back
    // from the trash after the rename: it did not arrive by a create, move or rename.
    let dav = Dav::new().await;
    let alice = dav.login("alice", ALL);
    dav.world.personal_drive("alice").await;
    let dir = "/dav/personal";
    let path = format!("{dir}/{NAME}");
    put_ok(&dav, &path, &alice, b"older file").await;
    let older = dav.node(NAME).await;
    send(&dav, empty("DELETE", &path, &alice), StatusCode::NO_CONTENT).await;
    put_ok(&dav, &path, &alice, b"original").await;
    let original = dav.node(NAME).await;
    rename(&dav, &path, &format!("{dir}/{BACKUP}"), &alice).await;
    let ctx = dav.world.ctx("alice");
    tree::restore_node(&dav.world.services, &ctx, older.id)
        .await
        .unwrap();
    assert_eq!(dav.node(NAME).await.id, older.id);

    delete_backup(&dav, dir, &alice).await;
    assert_not_merged(&dav, &original, &older).await;
}

#[tokio::test]
async fn a_saved_file_with_something_attached_is_not_merged() {
    let dav = Dav::new().await;
    let (alice, original) = alone(&dav).await;
    let dir = "/dav/personal/Acme";
    let temp = format!("{dir}/{TEMP}");
    send(&dav, empty("MKCOL", &temp, &alice), StatusCode::CREATED).await;
    put_ok(&dav, &format!("{temp}/{NAME}"), &alice, NEW_CONTENT).await;
    let saved = child(&dav, dav.node(TEMP).await.id, NAME).await.unwrap();
    let comment = NewComment {
        node: saved.id,
        body: "on the new file".into(),
        anchor: None,
        parent: None,
    };
    let ctx = dav.world.ctx("alice");
    create_comment(&dav.world.services, &ctx, comment)
        .await
        .unwrap();
    rename(
        &dav,
        &format!("{dir}/{NAME}"),
        &format!("{dir}/{BACKUP}"),
        &alice,
    )
    .await;
    rename(
        &dav,
        &format!("{temp}/{NAME}"),
        &format!("{dir}/{NAME}"),
        &alice,
    )
    .await;

    delete_backup(&dav, dir, &alice).await;
    assert_not_merged(&dav, &original, &saved).await;
}

#[tokio::test]
async fn folders_are_never_merged() {
    let dav = Dav::new().await;
    let alice = dav.login("alice", ALL);
    dav.world.personal_drive("alice").await;
    let (dir, backup) = ("/dav/personal/Dir", "/dav/personal/Dir.sb-2f95bee3-QiC7kN");
    send(&dav, empty("MKCOL", dir, &alice), StatusCode::CREATED).await;
    let original = dav.node("Dir").await;
    rename(&dav, dir, backup, &alice).await;
    send(&dav, empty("MKCOL", dir, &alice), StatusCode::CREATED).await;
    let new = dav.node("Dir").await;

    send(
        &dav,
        empty("DELETE", backup, &alice),
        StatusCode::NO_CONTENT,
    )
    .await;
    assert_eq!(dav.node("Dir").await.id, new.id);
    assert!(dav.get_node(original.id).await.is_trashed());
}

/// Places a legal hold on `on`.
async fn hold(dav: &Dav, on: HoldOn) {
    let hold = PlaceHold {
        name: "Case 7".into(),
        reason: "litigation".into(),
        targets: vec![on],
    };
    let counsel = dav.world.admin_ctx("counsel");
    place_hold(&dav.world.services, &counsel, hold)
        .await
        .unwrap();
}

/// Retention R8: the merge deletes the saved file for good, so nothing is merged when a hold
/// covers the original, the saved file or their author. The client sees the save succeed.
#[tokio::test]
async fn a_safe_save_of_a_held_file_is_not_merged() {
    for case in ["original", "saved", "folder", "author"] {
        let dav = Dav::new().await;
        let (alice, original) = alone(&dav).await;
        dav.world.join("alice").await;
        let dir = "/dav/personal/Acme";
        let actors = Actors {
            renamer: &alice,
            saver: &alice,
        };
        let saved = save(&dav, dir, &actors).await;
        let on = match case {
            "original" => HoldOn::Node(original.id),
            "saved" => HoldOn::Node(saved.id),
            "folder" => HoldOn::Node(original.parent.unwrap()),
            _ => HoldOn::User(SubjectId::new("alice")),
        };
        hold(&dav, on).await;

        delete_backup(&dav, dir, &alice).await;
        assert_not_merged(&dav, &original, &saved).await;
        assert_eq!(dav.version_count(original.id).await, 2, "{case}");
        assert_eq!(dav.version_count(saved.id).await, 1, "{case}");
    }
}
