use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{
    Access, Comment, CommentId, DriveId, Event, EventKind, Node, NodeId, SubjectId,
};
use serde_json::json;
use uuid::Uuid;

use super::*;
use crate::context::RequestContext;
use crate::error::{ErrorCode, ProblemExtra};
use crate::fakes::FakeWorld;
use crate::ports::page::{PageCursor, PageRequest};
use crate::ports::{AuthzPort, Clock};
use crate::usecases::download::testing::seed_file;
use crate::usecases::tree::{CreateFolder, create_folder, trash_node};

/// Alice's drive with `report.pdf` and folder `F`. Bob may comment, Vic may only read, Mo
/// manages; all four signed in to the tenant, and so did Nina, who has no access.
struct Setup {
    world: FakeWorld,
    file: Node,
    folder: Node,
}

async fn setup() -> Setup {
    let world = FakeWorld::new();
    let (drive, root) = world.personal_drive("alice").await;
    for (who, level) in [
        ("bob", Access::Comment),
        ("vic", Access::Read),
        ("mo", Access::Manage),
    ] {
        world.authz.grant_drive(who, drive.id, level);
    }
    for who in ["alice", "bob", "vic", "mo", "nina"] {
        world.join(who).await;
    }
    let file = seed_file(&world, &root, "report.pdf", &[b"numbers"], 1024)
        .await
        .node;
    let cmd = CreateFolder {
        parent: root.id,
        name: "F".into(),
    };
    let folder = create_folder(&world.services, &world.ctx("alice"), cmd)
        .await
        .unwrap();
    Setup {
        world,
        file,
        folder,
    }
}

fn new(node: NodeId, body: &str) -> NewComment {
    NewComment {
        node,
        body: body.into(),
        anchor: None,
        parent: None,
    }
}

fn reply(node: NodeId, parent: CommentId, body: &str) -> NewComment {
    NewComment {
        parent: Some(parent),
        ..new(node, body)
    }
}

fn body_change(body: &str) -> CommentChange {
    CommentChange {
        body: Some(body.into()),
        resolved: None,
    }
}

fn resolution(resolved: bool) -> CommentChange {
    CommentChange {
        body: None,
        resolved: Some(resolved),
    }
}

impl Setup {
    async fn create(&self, who: &str, cmd: NewComment) -> Result<Comment, AppError> {
        create_comment(&self.world.services, &self.world.ctx(who), cmd).await
    }

    async fn post(&self, who: &str, body: &str) -> Comment {
        self.create(who, new(self.file.id, body)).await.unwrap()
    }

    async fn reply(&self, who: &str, parent: CommentId, body: &str) -> Comment {
        self.create(who, reply(self.file.id, parent, body))
            .await
            .unwrap()
    }

    async fn update(
        &self,
        who: &str,
        id: CommentId,
        change: CommentChange,
    ) -> Result<Comment, AppError> {
        let ctx = self.world.ctx(who);
        update_comment(&self.world.services, &ctx, self.file.id, id, change).await
    }

    async fn delete(&self, who: &str, id: CommentId) -> Result<(), AppError> {
        let ctx = self.world.ctx(who);
        delete_comment(&self.world.services, &ctx, self.file.id, id).await
    }

    async fn get(&self, id: CommentId) -> Result<Comment, AppError> {
        let ctx = self.world.ctx("vic");
        get_comment(&self.world.services, &ctx, self.file.id, id).await
    }

    /// Every thread as `(root, replies)` IDs, newest root first.
    async fn shape(&self, resolved: Option<bool>) -> Vec<(CommentId, Vec<CommentId>)> {
        let ctx = self.world.ctx("vic");
        let page = PageRequest::first(100);
        let threads = list_comments(&self.world.services, &ctx, self.file.id, resolved, &page)
            .await
            .unwrap();
        threads
            .items
            .iter()
            .map(|t| (t.root.id, t.replies.iter().map(|r| r.id).collect()))
            .collect()
    }

    async fn stored(&self) -> usize {
        self.world.uow.state().await.comments.comments.len()
    }

    async fn events(&self, kind: EventKind) -> Vec<Event> {
        self.world.uow.events_of(kind).await
    }
}

fn mentioned(event: &Event) -> Vec<&str> {
    let list = event.payload["mentions"].as_array().unwrap();
    list.iter().map(|m| m.as_str().unwrap()).collect()
}

fn refused(err: &AppError) -> Vec<&str> {
    match err.extra() {
        Some(ProblemExtra::Users(users)) => users.iter().map(SubjectId::as_str).collect(),
        other => panic!("expected the refused users, got {other:?}"),
    }
}

// Threads and replies (task 5.1).

#[tokio::test]
async fn a_thread_gathers_its_replies_and_a_reply_to_a_reply_joins_the_root() {
    let s = setup().await;
    let root = s.post("alice", "Is this final?").await;
    let first = s.reply("bob", root.id, "Not yet").await;
    let nested = s.reply("alice", first.id, "When?").await;

    assert!(root.is_root() && root.thread == root.id);
    assert_eq!((first.thread, first.parent), (root.id, Some(root.id)));
    assert_eq!((nested.thread, nested.parent), (root.id, Some(root.id)));
    assert_eq!(s.shape(None).await, [(root.id, vec![first.id, nested.id])]);
    assert_eq!(s.get(nested.id).await.unwrap(), nested);

    let created = s.events(EventKind::CommentCreated).await;
    assert_eq!(created.len(), 3);
    let e = &created[2];
    assert_eq!(e.node, Some(s.file.id));
    assert_eq!(e.actor.as_ref().unwrap().as_str(), "alice");
    assert_eq!(e.payload["thread_id"], root.id.to_string());
    assert_eq!(e.payload["comment_id"], nested.id.to_string());
    assert!(!e.audited);
}

#[tokio::test]
async fn threads_list_newest_first_by_page_and_by_resolution() {
    let s = setup().await;
    let mut roots = Vec::new();
    for i in 0..3 {
        roots.push(s.post("alice", &format!("thread {i}")).await);
        s.world.clock.advance(Duration::from_secs(1));
    }
    s.update("bob", roots[1].id, resolution(true))
        .await
        .unwrap();

    let ids = |shape: Vec<(CommentId, Vec<CommentId>)>| -> Vec<CommentId> {
        shape.into_iter().map(|(root, _)| root).collect()
    };
    assert_eq!(
        ids(s.shape(None).await),
        [roots[2].id, roots[1].id, roots[0].id]
    );
    assert_eq!(ids(s.shape(Some(false)).await), [roots[2].id, roots[0].id]);
    assert_eq!(ids(s.shape(Some(true)).await), [roots[1].id]);

    let ctx = s.world.ctx("vic");
    let first = list_comments(
        &s.world.services,
        &ctx,
        s.file.id,
        None,
        &PageRequest::first(2),
    )
    .await
    .unwrap();
    assert_eq!(first.items.len(), 2);
    let next = PageRequest::after(first.next.clone().unwrap(), 2);
    let rest = list_comments(&s.world.services, &ctx, s.file.id, None, &next)
        .await
        .unwrap();
    assert_eq!(rest.items[0].root.id, roots[0].id);
    assert_eq!(rest.next, None::<PageCursor>);
}

#[tokio::test]
async fn commenting_needs_comment_access_and_reading_needs_read() {
    let s = setup().await;
    let root = s.post("alice", "hello").await;

    let viewer = s.create("vic", new(s.file.id, "hi")).await.unwrap_err();
    assert_eq!(viewer.code(), ErrorCode::Forbidden);
    let stranger = s.create("nina", new(s.file.id, "hi")).await.unwrap_err();
    assert_eq!(stranger.code(), ErrorCode::NotFound);
    let ctx = s.world.ctx("nina");
    let all = PageRequest::first(10);
    let listed = list_comments(&s.world.services, &ctx, s.file.id, None, &all).await;
    assert_eq!(listed.unwrap_err().code(), ErrorCode::NotFound);
    let read = get_comment(&s.world.services, &ctx, s.file.id, root.id).await;
    assert_eq!(read.unwrap_err().code(), ErrorCode::NotFound);
    assert_eq!(s.stored().await, 1);
    assert_eq!(s.events(EventKind::AuthzDenied).await.len(), 4);
}

#[tokio::test]
async fn comments_attach_to_files_with_a_valid_body_anchor_and_parent() {
    let s = setup().await;
    let on_folder = s.create("alice", new(s.folder.id, "hi")).await.unwrap_err();
    assert_eq!(on_folder.code(), ErrorCode::InvalidRequest);
    let empty = s.create("alice", new(s.file.id, "  ")).await.unwrap_err();
    assert_eq!(empty.code(), ErrorCode::InvalidRequest);
    let anchored = NewComment {
        anchor: Some(json!({"type": "time_range", "start_ms": 9, "end_ms": 1})),
        ..new(s.file.id, "here")
    };
    let reversed = s.create("alice", anchored).await.unwrap_err();
    assert_eq!(reversed.code(), ErrorCode::InvalidAnchor);
    let unknown_parent = reply(s.file.id, CommentId::from_uuid(Uuid::from_u128(7)), "x");
    let orphan = s.create("alice", unknown_parent).await.unwrap_err();
    assert_eq!(orphan.code(), ErrorCode::InvalidRequest);
    assert_eq!(s.stored().await, 0);

    let anchored = NewComment {
        anchor: Some(json!({"type": "text_range", "start": 3, "end": 8})),
        ..new(s.file.id, "this phrase")
    };
    let comment = s.create("alice", anchored).await.unwrap();
    assert_eq!(
        comment.anchor,
        Some(rustdrive_domain::Anchor::TextRange { start: 3, end: 8 })
    );
}

#[tokio::test]
async fn a_trashed_files_comments_are_read_only() {
    let s = setup().await;
    let root = s.post("alice", "before").await;
    trash_node(&s.world.services, &s.world.ctx("alice"), s.file.id)
        .await
        .unwrap();
    let err = s
        .create("alice", new(s.file.id, "after"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    let err = s.update("alice", root.id, body_change("x")).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Conflict);
    assert_eq!(s.shape(None).await, [(root.id, vec![])]);
}

// Edit, delete, resolve and reopen (task 5.2).

#[tokio::test]
async fn the_author_edits_and_nobody_else_does() {
    let s = setup().await;
    let comment = s.post("bob", "frist").await;
    s.world.clock.advance(Duration::from_secs(5));

    let edited = s
        .update("bob", comment.id, body_change("first"))
        .await
        .unwrap();
    assert_eq!(edited.body.as_ref().unwrap().as_str(), "first");
    assert_eq!(edited.edited_at, Some(s.world.clock.now()));
    assert_eq!(s.get(comment.id).await.unwrap(), edited);
    assert_eq!(s.events(EventKind::CommentUpdated).await.len(), 1);

    for who in ["alice", "mo"] {
        let err = s.update(who, comment.id, body_change("mine now")).await;
        assert_eq!(err.unwrap_err().code(), ErrorCode::Forbidden, "{who}");
    }
    let err = s.update("vic", comment.id, body_change("x")).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Forbidden);
    let err = s.update("bob", comment.id, CommentChange::default()).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::InvalidRequest);
    let missing = CommentId::from_uuid(Uuid::from_u128(0xDEAD));
    let err = s.update("bob", missing, body_change("x")).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
    assert_eq!(s.events(EventKind::CommentUpdated).await.len(), 1);
}

#[tokio::test]
async fn any_commenter_resolves_and_reopens_a_thread_through_its_root() {
    let s = setup().await;
    let root = s.post("alice", "Ship it?").await;
    let answer = s.reply("alice", root.id, "Yes").await;

    let resolved = s.update("bob", root.id, resolution(true)).await.unwrap();
    let by = resolved.resolution.as_ref().unwrap();
    assert_eq!(by.by.as_str(), "bob");
    let again = s.update("alice", root.id, resolution(true)).await.unwrap();
    assert_eq!(again.resolution, resolved.resolution);
    assert_eq!(s.events(EventKind::CommentResolved).await.len(), 1);

    let reopened = s.update("bob", root.id, resolution(false)).await.unwrap();
    assert_eq!(reopened.resolution, None);
    assert_eq!(s.events(EventKind::CommentReopened).await.len(), 1);

    let on_reply = s.update("bob", answer.id, resolution(true)).await;
    assert_eq!(on_reply.unwrap_err().code(), ErrorCode::InvalidRequest);
    let viewer = s.update("vic", root.id, resolution(true)).await;
    assert_eq!(viewer.unwrap_err().code(), ErrorCode::Forbidden);
}

#[tokio::test]
async fn the_author_or_a_manager_deletes_a_comment() {
    let s = setup().await;
    let own = s.post("bob", "mine").await;
    let others = s.post("alice", "alice's").await;

    let err = s.delete("bob", others.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let err = s.delete("vic", own.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let err = s.delete("nina", own.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);

    s.delete("bob", own.id).await.unwrap();
    s.delete("mo", others.id).await.unwrap();
    assert_eq!(s.stored().await, 0);
    let err = s.delete("bob", own.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);

    let deleted = s.events(EventKind::CommentDeleted).await;
    assert_eq!(deleted.len(), 2);
    assert!(deleted.iter().all(|e| e.audited));
    assert_eq!(deleted[1].actor.as_ref().unwrap().as_str(), "mo");
}

#[tokio::test]
async fn deleting_a_root_with_replies_keeps_them_under_a_tombstone() {
    let s = setup().await;
    let root = s.post("alice", "Root @bob").await;
    let r1 = s.reply("bob", root.id, "one").await;
    let r2 = s.reply("bob", root.id, "two").await;

    s.delete("alice", root.id).await.unwrap();
    assert_eq!(s.shape(None).await, [(root.id, vec![r1.id, r2.id])]);
    let tombstone = s.get(root.id).await.unwrap();
    assert_eq!(tombstone.body, None);
    assert_eq!(tombstone.mentions, Vec::<SubjectId>::new());
    assert_eq!(tombstone.deleted_at, Some(s.world.clock.now()));
    let err = s.update("alice", root.id, body_change("back")).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Conflict);
    let err = s.delete("alice", root.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    // The thread goes on: a reply to the tombstone joins it.
    let r3 = s.reply("bob", root.id, "three").await;
    assert_eq!(r3.thread, root.id);

    let deleted = s.events(EventKind::CommentDeleted).await;
    assert_eq!(mentioned(&deleted[0]), ["bob"]);

    s.delete("bob", r1.id).await.unwrap();
    s.delete("bob", r2.id).await.unwrap();
    assert_eq!(s.shape(None).await, [(root.id, vec![r3.id])]);
    s.delete("bob", r3.id).await.unwrap();
    assert_eq!(s.shape(None).await, []);
    assert_eq!(s.stored().await, 0);
}

// Mentions (task 5.3).

#[tokio::test]
async fn mentions_of_readers_are_recorded_sorted_and_evented() {
    let s = setup().await;
    let comment = s.post("alice", "@vic and @bob, see @vic's note").await;
    let names: Vec<&str> = comment.mentions.iter().map(SubjectId::as_str).collect();
    assert_eq!(names, ["bob", "vic"]);
    assert_eq!(s.get(comment.id).await.unwrap().mentions, comment.mentions);
    let created = s.events(EventKind::CommentCreated).await;
    assert_eq!(mentioned(&created[0]), ["bob", "vic"]);

    let edited = s
        .update("alice", comment.id, body_change("only @mo"))
        .await
        .unwrap();
    assert_eq!(edited.mentions, [SubjectId::new("mo")]);
    let updated = s.events(EventKind::CommentUpdated).await;
    assert_eq!(mentioned(&updated[0]), ["mo"]);
}

#[tokio::test]
async fn a_mention_of_a_non_reader_is_refused_naming_them_and_writes_nothing() {
    let s = setup().await;
    // Nina is a member without access; Zed never signed in to the tenant.
    let err = s
        .create("alice", new(s.file.id, "@zed @bob @nina"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidMention);
    assert_eq!(refused(&err), ["zed", "nina"]);
    assert_eq!(s.stored().await, 0);
    assert_eq!(s.events(EventKind::CommentCreated).await.len(), 0);

    let comment = s.post("alice", "fine").await;
    let err = s
        .update("alice", comment.id, body_change("@nina"))
        .await
        .unwrap_err();
    assert_eq!(refused(&err), ["nina"]);
    let stored = s.get(comment.id).await.unwrap();
    assert_eq!(stored.body.as_ref().unwrap().as_str(), "fine");
    assert_eq!(s.events(EventKind::CommentUpdated).await.len(), 0);
}

#[tokio::test]
async fn more_than_twenty_mentions_are_refused() {
    let s = setup().await;
    let body: Vec<String> = (0..21).map(|i| format!("@u{i}")).collect();
    let err = s
        .create("alice", new(s.file.id, &body.join(" ")))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
    assert_eq!(s.stored().await, 0);
}

/// An `AuthzPort` whose mention check cannot be answered (Pyloros down, or a limit hit).
#[derive(Debug)]
struct MentionsUndetermined(Arc<dyn AuthzPort>);

#[async_trait]
impl AuthzPort for MentionsUndetermined {
    async fn node_access(
        &self,
        ctx: &RequestContext,
        node: NodeId,
    ) -> Result<Option<Access>, AppError> {
        self.0.node_access(ctx, node).await
    }

    async fn readers_among(
        &self,
        _: &RequestContext,
        _: NodeId,
        _: &[SubjectId],
    ) -> Result<Vec<bool>, AppError> {
        Err(AppError::unavailable(
            "the authorization graph is unavailable",
        ))
    }

    async fn drive_access(
        &self,
        ctx: &RequestContext,
        drive: DriveId,
    ) -> Result<Option<Access>, AppError> {
        self.0.drive_access(ctx, drive).await
    }

    async fn readable_drives(
        &self,
        ctx: &RequestContext,
    ) -> Result<Vec<(DriveId, Access)>, AppError> {
        self.0.readable_drives(ctx).await
    }
}

/// Never fail open nor closed: an unanswered mention check is 503 and writes nothing.
#[tokio::test]
async fn an_undetermined_mention_check_is_unavailable_not_a_refusal() {
    let mut s = setup().await;
    let authz = s.world.services.authz.clone();
    s.world.services.authz = Arc::new(MentionsUndetermined(authz));
    let err = s
        .create("alice", new(s.file.id, "@bob look"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert_eq!(s.stored().await, 0);
    s.post("alice", "no mention, no check").await;
}

// Events (task 5.4).

#[tokio::test]
async fn comment_events_carry_no_body() {
    let s = setup().await;
    let secret = "the merger closes on Friday";
    let root = s.post("alice", secret).await;
    s.update("alice", root.id, body_change(secret))
        .await
        .unwrap();
    s.update("bob", root.id, resolution(true)).await.unwrap();
    s.update("bob", root.id, resolution(false)).await.unwrap();
    s.delete("alice", root.id).await.unwrap();
    let events = s.world.uow.state().await.events.events;
    let kinds = [
        EventKind::CommentCreated,
        EventKind::CommentUpdated,
        EventKind::CommentResolved,
        EventKind::CommentReopened,
        EventKind::CommentDeleted,
    ];
    for kind in kinds {
        let e = events.iter().find(|e| e.kind == kind).unwrap();
        assert!(
            !serde_json::to_string(&e.payload)
                .unwrap()
                .contains("merger")
        );
        assert_eq!(e.payload["comment_id"], root.id.to_string());
    }
}
