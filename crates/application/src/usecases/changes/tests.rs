use std::time::Duration;

use rustdrive_domain::{DriveRole, EventKind, NewEvent, Node, SubjectId};

use super::purge::{EventPurge, GRACE};
use super::*;
use crate::error::ErrorCode;
use crate::fakes::{FakeSingletonLock, FakeWorld};
use crate::jobs::SingletonTask;
use crate::ports::{Clock, SingletonLock};
use crate::uow::UnitOfWork;

async fn append(world: &FakeWorld, event: NewEvent) -> EventSeq {
    let mut tx = world.uow.begin().await.unwrap();
    let seq = tx.events().append(&event).await.unwrap();
    tx.commit().await.unwrap();
    seq
}

/// A `file.renamed` event by `actor` on `node`.
async fn rename(world: &FakeWorld, node: &Node, actor: &str, to: &str) -> EventSeq {
    let event = NewEvent::new(
        world.tenant(),
        EventKind::FileRenamed,
        Some(SubjectId::new(actor)),
    )
    .node(node)
    .change("name", "old", to);
    append(world, event).await
}

async fn list(world: &FakeWorld, who: &str, after: EventSeq) -> ChangePage {
    let cmd = ListChanges {
        after,
        drive: None,
        limit: DEFAULT_PAGE_SIZE,
        kinds: None,
    };
    list_changes(&world.services, &world.ctx(who), &cmd)
        .await
        .unwrap()
}

fn seqs(page: &ChangePage) -> Vec<EventSeq> {
    page.events.iter().map(|e| e.seq).collect()
}

#[tokio::test]
async fn resume_after_disconnect_returns_the_changes_in_commit_order() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    rename(&world, &root, "alice", "before").await;
    let start = start_cursor(&world.services, &world.ctx("alice"))
        .await
        .unwrap();

    let mut written = Vec::new();
    for n in 0..5 {
        written.push(rename(&world, &root, "alice", &format!("n{n}")).await);
    }
    let page = list(&world, "alice", start.seq).await;

    assert_eq!(seqs(&page), written);
    assert_eq!(page.next.seq, written[4]);
    assert_eq!(page.events[4].payload["name"]["new"], "n4");
    let again = list(&world, "alice", start.seq).await;
    assert_eq!(again, page, "the same cursor returns the same events");
    let caught_up = list(&world, "alice", page.next.seq).await;
    assert_eq!(caught_up.events, []);
    assert_eq!(caught_up.next, page.next);
}

#[tokio::test]
async fn a_kinds_filter_skips_other_kinds_and_still_advances() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let renamed = rename(&world, &root, "alice", "a").await;
    let trashed = NewEvent::new(
        world.tenant(),
        EventKind::FileTrashed,
        Some(SubjectId::new("alice")),
    )
    .node(&root);
    let last = append(&world, trashed).await;
    let cmd = ListChanges {
        after: EventSeq(0),
        drive: None,
        limit: DEFAULT_PAGE_SIZE,
        kinds: Some(BTreeSet::from([EventKind::FileRenamed])),
    };

    let page = list_changes(&world.services, &world.ctx("alice"), &cmd)
        .await
        .unwrap();

    assert_eq!(seqs(&page), [renamed]);
    assert_eq!(page.next.seq, last, "the skipped kind is passed over");
    assert!(page.up_to_date);
}

#[tokio::test]
async fn events_of_drives_the_caller_cannot_read_are_not_returned() {
    let world = FakeWorld::new();
    let (_, mine) = world.personal_drive("alice").await;
    let (_, theirs) = world.personal_drive("bob").await;
    let (team, team_root) = world.shared_drive("Team", "olga").await;

    let visible = rename(&world, &mine, "alice", "a").await;
    rename(&world, &theirs, "bob", "b").await;
    rename(&world, &team_root, "olga", "c").await;
    let mut foreign = NewEvent::new(world.other_tenant(), EventKind::FileRenamed, None);
    foreign.drive = Some(mine.drive);
    append(&world, foreign).await;

    assert_eq!(seqs(&list(&world, "alice", EventSeq(0)).await), [visible]);

    world.add_member(team.id, "alice", DriveRole::Member).await;
    assert_eq!(list(&world, "alice", EventSeq(0)).await.events.len(), 2);
}

#[tokio::test]
async fn access_is_checked_when_reading_not_when_writing() {
    let world = FakeWorld::new();
    let (team, root) = world.shared_drive("Team", "olga").await;
    world.add_member(team.id, "bob", DriveRole::Member).await;
    rename(&world, &root, "olga", "x").await;
    assert_eq!(list(&world, "bob", EventSeq(0)).await.events.len(), 1);

    let removed = (team.id, SubjectId::new("bob"));
    world
        .uow
        .shared_state()
        .lock()
        .await
        .drives
        .members
        .remove(&removed);

    let page = list(&world, "bob", EventSeq(0)).await;
    assert_eq!(page.events, [], "removed members see none of it");
    assert!(page.next.seq > EventSeq(0), "the cursor still advances");
}

#[tokio::test]
async fn denials_and_admin_events_are_hidden_and_stars_reach_only_their_actor() {
    let world = FakeWorld::new();
    let (team, root) = world.shared_drive("Team", "olga").await;
    world.add_member(team.id, "alice", DriveRole::Member).await;
    let tenant = world.tenant();
    let olga = Some(SubjectId::new("olga"));
    let mut denied = NewEvent::new(tenant, EventKind::AuthzDenied, olga.clone());
    denied.drive = Some(team.id);
    append(&world, denied).await;
    append(
        &world,
        NewEvent::new(tenant, EventKind::KeyRotated, None).drive(team.id),
    )
    .await;
    let star = append(
        &world,
        NewEvent::new(tenant, EventKind::FileStarred, olga).node(&root),
    )
    .await;
    let renamed = rename(&world, &root, "olga", "r").await;

    assert_eq!(
        seqs(&list(&world, "olga", EventSeq(0)).await),
        [star, renamed]
    );
    assert_eq!(seqs(&list(&world, "alice", EventSeq(0)).await), [renamed]);
}

#[tokio::test]
async fn pages_resume_where_the_previous_one_stopped() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let mut written = Vec::new();
    for n in 0..5 {
        written.push(rename(&world, &root, "alice", &format!("n{n}")).await);
    }
    let ctx = world.ctx("alice");
    let mut cmd = ListChanges {
        after: EventSeq(0),
        drive: None,
        limit: 2,
        kinds: None,
    };
    let mut seen = Vec::new();
    let mut sizes = Vec::new();
    loop {
        let page = list_changes(&world.services, &ctx, &cmd).await.unwrap();
        sizes.push(page.events.len());
        seen.extend(seqs(&page));
        if page.events.len() < 2 {
            break;
        }
        assert_eq!(
            page.next.seq,
            *seen.last().unwrap(),
            "a full page stops at its last event"
        );
        cmd.after = page.next.seq;
    }
    assert_eq!(seen, written);
    assert_eq!(sizes, [2, 2, 1]);
}

#[tokio::test]
async fn the_drive_filter_returns_one_drive_and_needs_read_access() {
    let world = FakeWorld::new();
    let (mine, my_root) = world.personal_drive("alice").await;
    let (team, team_root) = world.shared_drive("Team", "alice").await;
    let (theirs, _) = world.personal_drive("bob").await;
    rename(&world, &my_root, "alice", "a").await;
    let in_team = rename(&world, &team_root, "alice", "b").await;
    let ctx = world.ctx("alice");

    let cmd = |drive| ListChanges {
        after: EventSeq(0),
        drive: Some(drive),
        limit: 10,
        kinds: None,
    };
    let page = list_changes(&world.services, &ctx, &cmd(team.id))
        .await
        .unwrap();
    assert_eq!(seqs(&page), [in_team]);
    assert_eq!(
        list_changes(&world.services, &ctx, &cmd(mine.id))
            .await
            .unwrap()
            .events
            .len(),
        1
    );

    let err = list_changes(&world.services, &ctx, &cmd(theirs.id))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let denials = world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 1);
    let after = list(&world, "alice", EventSeq(0)).await;
    assert!(
        after
            .events
            .iter()
            .all(|e| e.kind != EventKind::AuthzDenied),
        "the denial itself never shows up in the feed"
    );
}

#[tokio::test]
async fn page_sizes_are_clamped() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    rename(&world, &root, "alice", "a").await;
    rename(&world, &root, "alice", "b").await;
    let cmd = ListChanges {
        after: EventSeq(0),
        drive: None,
        limit: 0,
        kinds: None,
    };
    let page = list_changes(&world.services, &world.ctx("alice"), &cmd)
        .await
        .unwrap();
    assert_eq!(page.events.len(), 1);
}

#[tokio::test]
async fn the_purge_deletes_events_past_retention_and_grace_only() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let retention = Duration::from_hours(24 * 30);
    let old = rename(&world, &root, "alice", "old").await;
    world.clock.advance(retention);
    let edge = rename(&world, &root, "alice", "edge").await;
    world.clock.advance(GRACE + Duration::from_secs(1));
    let fresh = rename(&world, &root, "alice", "fresh").await;

    let purge = EventPurge::new(world.uow.clone(), world.clock.clone(), retention);
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(purge.name()).await.unwrap().unwrap();
    purge.tick(guard.as_mut()).await.unwrap();

    let left: Vec<_> = world
        .uow
        .state()
        .await
        .events
        .events
        .iter()
        .map(|e| e.seq)
        .collect();
    assert!(!left.contains(&old));
    assert_eq!(left, [edge, fresh]);
    assert_eq!(purge.interval(), Duration::from_mins(10));
}

/// Regression: a full page's position is as old as its last event, so its cursor cannot be
/// renewed past the purge by paging through an old backlog.
#[tokio::test]
async fn a_position_is_as_old_as_the_backlog_it_points_into() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let written_at = world.clock.now();
    rename(&world, &root, "alice", "a").await;
    rename(&world, &root, "alice", "b").await;
    world.clock.advance(Duration::from_hours(24 * 29));
    let now = world.clock.now();
    let ctx = world.ctx("alice");

    let start = start_cursor(&world.services, &ctx).await.unwrap();
    assert_eq!(start.at, now);
    let mut cmd = ListChanges {
        after: EventSeq(0),
        drive: None,
        limit: 1,
        kinds: None,
    };
    let full = list_changes(&world.services, &ctx, &cmd).await.unwrap();
    assert_eq!(
        full.next.at, written_at,
        "a full page: its last event's time"
    );

    cmd.limit = 10;
    let short = list_changes(&world.services, &ctx, &cmd).await.unwrap();
    assert_eq!(short.next.at, now, "a short page: the end of the feed, now");
    cmd.after = short.next.seq;
    let empty = list_changes(&world.services, &ctx, &cmd).await.unwrap();
    assert_eq!(
        empty.next,
        FeedPosition {
            seq: cmd.after,
            at: now
        }
    );
}

mod shared_access {
    //! Task 3.3: the feed of a caller who reads nodes through shares, not whole drives.

    use rustdrive_domain::{
        NodeId, ObjectRef, Relationship, RelationshipBatch, RelationshipOp, ScopedSubject,
        ShareRole, Subject,
    };

    use super::*;
    use crate::fakes::TestAuthz;
    use crate::ports::{RebacPort, ShareEntry};

    fn viewer(world: &FakeWorld, node: &Node, who: &str) -> Relationship {
        let user = ScopedSubject::caller(world.tenant(), SubjectId::new(who));
        Relationship::grant(ObjectRef::node(node), ShareRole::Viewer, &user).unwrap()
    }

    async fn page(world: &FakeWorld, who: &str, after: EventSeq, limit: u16) -> ChangePage {
        let cmd = ListChanges {
            after,
            drive: None,
            limit,
            kinds: None,
        };
        list_changes(&world.services, &world.ctx(who), &cmd)
            .await
            .unwrap()
    }

    /// A folder of alice's personal drive shared with bob, a file in it, and a private file.
    async fn shared_folder(world: &FakeWorld) -> (Node, Node, Node) {
        let (_, root) = world.personal_drive("alice").await;
        let new = |name: &str| rustdrive_domain::NewNode {
            id: NodeId::from_uuid(crate::ports::IdGen::next(&*world.ids)),
            kind: rustdrive_domain::NodeKind::Folder,
            name: rustdrive_domain::NodeName::parse(name).unwrap(),
            created_by: SubjectId::new("alice"),
            at: world.clock.now(),
        };
        let max = world.services.settings.max_depth;
        let shared = Node::child_of(&root, new("shared"), max).unwrap();
        let inside = Node::child_of(&shared, new("inside"), max).unwrap();
        let private = Node::child_of(&root, new("private"), max).unwrap();
        let mut tx = world.uow.begin().await.unwrap();
        for node in [&shared, &inside, &private] {
            tx.tree().insert(node).await.unwrap();
        }
        // As the sharing use cases do: the relationship and the share-index row.
        let entry = ShareEntry {
            tenant: world.tenant(),
            subject: Subject::User(SubjectId::new("bob")),
            node: shared.id,
            role: ShareRole::Viewer,
            shared_by: SubjectId::new("alice"),
            shared_at: world.clock.now(),
        };
        tx.share_index().upsert(&entry).await.unwrap();
        tx.commit().await.unwrap();
        world.graph.seed([viewer(world, &shared, "bob")]);
        (shared, inside, private)
    }

    async fn quarantine(world: &FakeWorld, node: &Node) {
        let mut tx = world.uow.begin().await.unwrap();
        tx.tree().quarantine(world.tenant(), node.id).await.unwrap();
        tx.commit().await.unwrap();
    }

    /// `count` hidden events on `node`, in one transaction.
    async fn backlog(world: &FakeWorld, node: &Node, count: usize) {
        let mut tx = world.uow.begin().await.unwrap();
        for _ in 0..count {
            let event = NewEvent::new(world.tenant(), EventKind::FileRenamed, None).node(node);
            tx.events().append(&event).await.unwrap();
        }
        tx.commit().await.unwrap();
    }

    #[tokio::test]
    async fn events_of_shared_nodes_reach_the_grantee_and_only_those() {
        let world = FakeWorld::with_authz(TestAuthz::Rebac);
        let (shared, inside, private) = shared_folder(&world).await;
        let a = rename(&world, &shared, "alice", "a").await;
        rename(&world, &private, "alice", "p").await;
        let b = rename(&world, &inside, "alice", "b").await;
        let tenant_wide = NewEvent::new(world.tenant(), EventKind::FileRenamed, None);
        append(&world, tenant_wide).await;

        let listed = page(&world, "bob", EventSeq(0), 100).await;
        assert_eq!(seqs(&listed), [a, b]);
        let alice = page(&world, "alice", EventSeq(0), 100).await;
        assert_eq!(alice.events.len(), 3, "the owner reads the drive whole");
    }

    /// Access-control spec, "Access revoked before read".
    #[tokio::test]
    async fn access_revoked_before_read_hides_the_events_and_the_cursor_moves_past_them() {
        let world = FakeWorld::with_authz(TestAuthz::Rebac);
        let (shared, inside, _) = shared_folder(&world).await;
        let start = start_cursor(&world.services, &world.ctx("bob"))
            .await
            .unwrap();
        rename(&world, &inside, "alice", "one").await;
        let last = rename(&world, &inside, "alice", "two").await;
        assert_eq!(page(&world, "bob", start.seq, 100).await.events.len(), 2);

        let revoke = RelationshipOp::Delete(viewer(&world, &shared, "bob"));
        world
            .graph
            .write(&RelationshipBatch::new(vec![revoke]).unwrap())
            .await
            .unwrap();

        let listed = page(&world, "bob", start.seq, 100).await;
        assert_eq!(listed.events, []);
        assert_eq!(listed.next.seq, last, "next points past the hidden events");
    }

    /// Hidden events between visible ones neither shorten a page nor hold back its position.
    #[tokio::test]
    async fn hidden_events_are_skipped_across_batches() {
        let world = FakeWorld::with_authz(TestAuthz::Rebac);
        let (_, inside, private) = shared_folder(&world).await;
        let mut visible = Vec::new();
        for n in 0..5 {
            for _ in 0..3 {
                rename(&world, &private, "alice", "hidden").await;
            }
            visible.push(rename(&world, &inside, "alice", &format!("v{n}")).await);
        }

        let first = page(&world, "bob", EventSeq(0), 2).await;
        assert_eq!(seqs(&first), visible[..2]);
        assert_eq!(
            first.next.seq, visible[1],
            "a full page stops at its last event"
        );
        let second = page(&world, "bob", first.next.seq, 2).await;
        assert_eq!(seqs(&second), visible[2..4]);
        let third = page(&world, "bob", second.next.seq, 2).await;
        assert_eq!(seqs(&third), visible[4..]);
        assert_eq!(third.next.seq, visible[4], "up to date: the watermark");
    }

    /// One call reads at most `SCAN_BUDGET` events; a short page then still moves the cursor
    /// forward, so the next call continues instead of reading them again.
    #[tokio::test]
    async fn a_long_hidden_backlog_is_read_in_bounded_steps() {
        let world = FakeWorld::with_authz(TestAuthz::Rebac);
        let (_, inside, private) = shared_folder(&world).await;
        backlog(&world, &private, SCAN_BUDGET + 5).await;
        let shown = rename(&world, &inside, "alice", "late").await;

        let first = page(&world, "bob", EventSeq(0), 1000).await;
        assert_eq!(first.events, []);
        assert!(first.next.seq < shown, "stopped inside the backlog");
        assert!(
            !first.up_to_date,
            "an empty page inside the backlog says so"
        );
        let second = page(&world, "bob", first.next.seq, 1000).await;
        assert_eq!(seqs(&second), [shown]);
        assert!(second.up_to_date);
    }

    /// Reviewer finding: a small page over a hidden backlog reads it in batches of
    /// `FEED_BATCH`, with one bulk check per batch, not one round per event.
    #[tokio::test]
    async fn a_small_page_reads_a_hidden_backlog_in_large_batches() {
        let world = FakeWorld::with_authz(TestAuthz::Rebac);
        let (_, inside, private) = shared_folder(&world).await;
        backlog(&world, &private, 2_500).await;
        let shown = rename(&world, &inside, "alice", "late").await;
        let before = world.graph.calls();

        let listed = page(&world, "bob", EventSeq(0), 1).await;

        assert_eq!(seqs(&listed), [shown]);
        let calls = world.graph.calls() - before;
        assert!(calls <= 8, "{calls} graph calls for 3 batches");
    }

    /// Reviewer finding: events of drives the caller has no possible access to are not read,
    /// so a busy foreign drive costs the caller nothing.
    #[tokio::test]
    async fn events_of_unrelated_drives_are_not_read() {
        let world = FakeWorld::with_authz(TestAuthz::Rebac);
        let (_, inside, _) = shared_folder(&world).await;
        let (_, carols) = world.personal_drive("carol").await;
        rename(&world, &inside, "alice", "x").await;
        let before = world.graph.calls();
        page(&world, "bob", EventSeq(0), 100).await;
        let quiet = world.graph.calls() - before;

        backlog(&world, &carols, 3_000).await;
        let before = world.graph.calls();
        let listed = page(&world, "bob", EventSeq(0), 100).await;

        assert_eq!(listed.events.len(), 1);
        assert!(listed.up_to_date);
        assert_eq!(
            world.graph.calls() - before,
            quiet,
            "carol's events are not checked"
        );
    }

    /// Decision B9: an event of a quarantined node is shown to nobody, neither to a grantee
    /// nor to the drive's owner, under both authorization backends, until it is released.
    #[tokio::test]
    async fn events_of_a_quarantined_node_are_hidden_from_everyone() {
        for backend in [TestAuthz::Phase1, TestAuthz::Rebac] {
            let world = FakeWorld::with_authz(backend);
            let (_, inside, _) = shared_folder(&world).await;
            let event = rename(&world, &inside, "alice", "x").await;
            quarantine(&world, &inside).await;

            assert_eq!(page(&world, "alice", EventSeq(0), 100).await.events, []);
            assert_eq!(page(&world, "bob", EventSeq(0), 100).await.events, []);

            let mut tx = world.uow.begin().await.unwrap();
            tx.tree()
                .release_quarantine(world.tenant(), inside.id)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let owner = page(&world, "alice", EventSeq(0), 100).await;
            assert_eq!(seqs(&owner), [event], "{backend:?}");
        }
    }

    /// The deletion of a node read only through a share is not in the grantee's feed: once
    /// the node is gone nothing grants read on it. Drive readers see it; grantees learn it from
    /// the node's 404 (`docs/api/changes.md`, "What a caller sees").
    #[tokio::test]
    async fn a_shared_node_deleted_for_good_is_reported_to_drive_readers_only() {
        let world = FakeWorld::with_authz(TestAuthz::Rebac);
        let (_, inside, _) = shared_folder(&world).await;
        let mut tx = world.uow.begin().await.unwrap();
        tx.tree()
            .delete_subtree(world.tenant(), inside.id)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let deleted = NewEvent::new(
            world.tenant(),
            EventKind::FileDeleted,
            Some(SubjectId::new("alice")),
        )
        .node(&inside);
        let seq = append(&world, deleted).await;

        assert_eq!(seqs(&page(&world, "alice", EventSeq(0), 100).await), [seq]);
        assert_eq!(page(&world, "bob", EventSeq(0), 100).await.events, []);
    }
}

/// A quota level event of the tenant (`subject: None`) or of one user's cap.
fn quota_event(world: &FakeWorld, kind: EventKind, subject: Option<&str>) -> NewEvent {
    let event = NewEvent::new(world.tenant(), kind, None)
        .field("level", 95)
        .field("previousLevel", 80)
        .field("usedBytes", 96)
        .field("limitBytes", 100);
    match subject {
        Some(s) => event.field("scope", "user").field("subject", s),
        None => event.field("scope", "tenant"),
    }
}

async fn list_as(world: &FakeWorld, ctx: &RequestContext, drive: Option<DriveId>) -> ChangePage {
    let cmd = ListChanges {
        after: EventSeq(0),
        drive,
        limit: DEFAULT_PAGE_SIZE,
        kinds: None,
    };
    list_changes(&world.services, ctx, &cmd).await.unwrap()
}

fn kinds(page: &ChangePage) -> Vec<(EventKind, Option<String>)> {
    page.events
        .iter()
        .map(|e| {
            let subject = e.payload.get("subject").and_then(|s| s.as_str());
            (e.kind, subject.map(str::to_owned))
        })
        .collect()
}

#[tokio::test]
async fn quota_events_reach_quota_admins_and_the_user_they_name() {
    let world = FakeWorld::new();
    let (drive, _) = world.personal_drive("root").await;
    world.personal_drive("bob").await;
    world.personal_drive("carol").await;
    let tenant_warning = quota_event(&world, EventKind::QuotaWarning, None);
    append(&world, tenant_warning).await;
    let bobs = quota_event(&world, EventKind::QuotaExceeded, Some("bob"));
    append(&world, bobs).await;

    let admin = world.admin_ctx("root");
    assert_eq!(
        kinds(&list_as(&world, &admin, None).await),
        [
            (EventKind::QuotaWarning, None),
            (EventKind::QuotaExceeded, Some("bob".to_owned()))
        ]
    );
    let bob = list_as(&world, &world.ctx("bob"), None).await;
    assert_eq!(
        kinds(&bob),
        [(EventKind::QuotaExceeded, Some("bob".to_owned()))]
    );
    let carol = list_as(&world, &world.ctx("carol"), None).await;
    assert_eq!(kinds(&carol), []);
    assert!(
        carol.next.seq >= bob.next.seq,
        "the position still advances"
    );
    // Narrowed to a drive, no quota event: they belong to none.
    let narrowed = list_as(&world, &admin, Some(drive.id)).await;
    assert_eq!(kinds(&narrowed), []);
}
