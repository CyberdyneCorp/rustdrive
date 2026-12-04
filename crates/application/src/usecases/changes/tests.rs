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
