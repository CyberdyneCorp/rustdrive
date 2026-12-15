//! The watch hub over the fake world: wake-ups, resume, filters, read-time authorization,
//! keep-alives, the per-principal cap, the stream lifetime and shutdown.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use rustdrive_domain::{
    EventKind, EventSeq, NewEvent, Node, NodeId, ObjectRef, Relationship, RelationshipBatch,
    RelationshipOp, ScopedSubject, ShareRole, Subject, SubjectId,
};

use super::*;
use crate::error::ErrorCode;
use crate::fakes::{FakeEventBus, FakeWorld, TestAuthz};
use crate::ports::{Clock, EventBus, RebacPort, ShareEntry};
use crate::uow::UnitOfWork;

/// Longer than any wait a test expects to end, shorter than the poll fallback.
const SOON: Duration = Duration::from_secs(2);

struct Setup {
    world: FakeWorld,
    bus: Arc<FakeEventBus>,
    hub: WatchHub,
}

fn setup_with(world: FakeWorld, settings: WatchSettings) -> Setup {
    let bus = Arc::new(FakeEventBus::default());
    let hub = WatchHub::new(bus.clone(), settings);
    Setup { world, bus, hub }
}

fn setup() -> Setup {
    setup_with(FakeWorld::new(), WatchSettings::default())
}

impl Setup {
    async fn open(&self, who: &str, request: WatchRequest) -> Result<WatchStream, AppError> {
        let services = Arc::new(self.world.services.clone());
        self.hub.open(services, self.world.ctx(who), request).await
    }

    async fn watch(&self, who: &str, after: Option<EventSeq>) -> WatchStream {
        let request = WatchRequest {
            after,
            ..WatchRequest::default()
        };
        self.open(who, request).await.unwrap()
    }

    /// Appends `event` and wakes the bus, as a commit does.
    async fn commit(&self, event: NewEvent) -> EventSeq {
        let mut tx = self.world.uow.begin().await.unwrap();
        let seq = tx.events().append(&event).await.unwrap();
        tx.commit().await.unwrap();
        self.bus.publish(seq).await.unwrap();
        seq
    }

    async fn rename(&self, node: &Node, to: &str) -> EventSeq {
        let event = NewEvent::new(
            self.world.tenant(),
            EventKind::FileRenamed,
            Some(SubjectId::new("alice")),
        )
        .node(node)
        .change("name", "old", to);
        self.commit(event).await
    }

    async fn trash(&self, node: &Node) -> EventSeq {
        let actor = Some(SubjectId::new("alice"));
        let event = NewEvent::new(self.world.tenant(), EventKind::FileTrashed, actor).node(node);
        self.commit(event).await
    }
}

/// The next change's `seq`, failing on a keep-alive, an error or the end.
async fn next_change(stream: &mut WatchStream) -> EventSeq {
    match tokio::time::timeout(SOON, stream.next()).await {
        Ok(Some(Ok(WatchItem::Change(event)))) => event.seq,
        other => panic!("expected a change, got {other:?}"),
    }
}

/// Nothing arrives for a while.
async fn quiet(stream: &mut WatchStream) {
    let item = tokio::time::timeout(Duration::from_millis(600), stream.next()).await;
    assert!(item.is_err(), "expected nothing, got {item:?}");
}

#[tokio::test]
async fn a_commit_reaches_an_open_stream_without_waiting_for_the_poll() {
    let setup = setup();
    let (_, root) = setup.world.personal_drive("alice").await;
    setup.rename(&root, "before").await;
    let mut stream = setup.watch("alice", None).await;
    quiet(&mut stream).await;

    let started = std::time::Instant::now();
    let seq = setup.rename(&root, "after").await;
    assert_eq!(
        next_change(&mut stream).await,
        seq,
        "only changes after the start"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn a_resumed_stream_sends_the_missed_changes_in_order_then_live_ones() {
    let setup = setup();
    let (_, root) = setup.world.personal_drive("alice").await;
    let seen = setup.rename(&root, "seen").await;
    let mut missed = Vec::new();
    for n in 0..3 {
        missed.push(setup.rename(&root, &format!("missed {n}")).await);
    }
    let mut stream = setup.watch("alice", Some(seen)).await;
    for seq in &missed {
        assert_eq!(next_change(&mut stream).await, *seq);
    }
    let live = setup.rename(&root, "live").await;
    assert_eq!(next_change(&mut stream).await, live);
}

#[tokio::test]
async fn the_kinds_filter_sends_only_those_kinds() {
    let setup = setup();
    let (_, root) = setup.world.personal_drive("alice").await;
    let request = WatchRequest {
        kinds: Some(BTreeSet::from([EventKind::FileTrashed])),
        ..WatchRequest::default()
    };
    let mut stream = setup.open("alice", request).await.unwrap();
    setup.rename(&root, "skipped").await;
    let trashed = setup.trash(&root).await;
    assert_eq!(next_change(&mut stream).await, trashed);
}

#[tokio::test]
async fn an_unreadable_drive_filter_is_refused_before_the_stream_opens() {
    let setup = setup();
    let (bobs, _) = setup.world.personal_drive("bob").await;
    let request = WatchRequest {
        drive: Some(bobs.id),
        ..WatchRequest::default()
    };
    let err = setup.open("alice", request).await.err().unwrap();
    assert_eq!(err.code(), ErrorCode::NotFound);
    assert_eq!(
        setup.hub.open_streams(&setup.world.ctx("alice")),
        0,
        "a refused stream holds no place"
    );
}

mod shares {
    //! Task 1.3: per-event authorization at send time.

    use super::*;

    fn viewer(world: &FakeWorld, node: &Node, who: &str) -> Relationship {
        let user = ScopedSubject::caller(world.tenant(), SubjectId::new(who));
        Relationship::grant(ObjectRef::node(node), ShareRole::Viewer, &user).unwrap()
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

    #[tokio::test]
    async fn an_unreadable_nodes_event_is_never_sent() {
        let setup = setup_with(
            FakeWorld::with_authz(TestAuthz::Rebac),
            WatchSettings::default(),
        );
        let (_, inside, private) = shared_folder(&setup.world).await;
        let mut stream = setup.watch("bob", None).await;

        setup.rename(&private, "secret").await;
        let visible = setup.rename(&inside, "visible").await;
        assert_eq!(next_change(&mut stream).await, visible);
        quiet(&mut stream).await;
    }

    #[tokio::test]
    async fn a_revoked_share_stops_the_events_of_that_folder() {
        let setup = setup_with(
            FakeWorld::with_authz(TestAuthz::Rebac),
            WatchSettings::default(),
        );
        let (shared, inside, _) = shared_folder(&setup.world).await;
        let mut stream = setup.watch("bob", None).await;
        let before = setup.rename(&inside, "before").await;
        assert_eq!(next_change(&mut stream).await, before);

        let revoke = RelationshipOp::Delete(viewer(&setup.world, &shared, "bob"));
        let batch = RelationshipBatch::new(vec![revoke]).unwrap();
        setup.world.graph.write(&batch).await.unwrap();
        setup.rename(&inside, "after").await;
        quiet(&mut stream).await;
    }
}

#[tokio::test]
async fn a_member_removed_from_the_filtered_drive_gets_the_error_and_the_end() {
    let setup = setup();
    let (team, root) = setup.world.shared_drive("Team", "olga").await;
    setup
        .world
        .add_member(team.id, "alice", rustdrive_domain::DriveRole::Member)
        .await;
    let request = WatchRequest {
        drive: Some(team.id),
        ..WatchRequest::default()
    };
    let mut stream = setup.open("alice", request).await.unwrap();
    let seen = setup.rename(&root, "seen").await;
    assert_eq!(next_change(&mut stream).await, seen);

    let mut tx = setup.world.uow.begin().await.unwrap();
    let alice = SubjectId::new("alice");
    let removed = tx
        .drives()
        .remove_member(setup.world.tenant(), team.id, &alice);
    assert!(removed.await.unwrap());
    tx.commit().await.unwrap();
    setup.rename(&root, "hidden").await;
    let item = tokio::time::timeout(SOON, stream.next()).await.unwrap();
    assert_eq!(item.unwrap().unwrap_err().code(), ErrorCode::NotFound);
    assert!(
        stream.next().await.is_none(),
        "the stream ends after its error"
    );
}

#[tokio::test(start_paused = true)]
async fn an_idle_stream_gets_keepalives_and_stays_open() {
    let setup = setup();
    setup.world.personal_drive("alice").await;
    let mut stream = setup.watch("alice", None).await;
    let started = tokio::time::Instant::now();
    let mut keepalives = 0;
    while started.elapsed() < Duration::from_secs(60) {
        let item = stream.next().await.expect("open").expect("no error");
        assert_eq!(item, WatchItem::KeepAlive);
        keepalives += 1;
    }
    assert!(keepalives >= 2, "{keepalives} keep-alives in 60 s");
    assert_eq!(keepalives, 3, "one per 20 s");
}

#[tokio::test(start_paused = true)]
async fn a_stream_ends_after_its_lifetime() {
    let settings = WatchSettings {
        max_duration: Duration::from_secs(45),
        ..WatchSettings::default()
    };
    let setup = setup_with(FakeWorld::new(), settings);
    let mut stream = setup.watch("alice", None).await;
    let started = tokio::time::Instant::now();
    assert_eq!(setup.hub.open_streams(&setup.world.ctx("alice")), 1);
    while stream.next().await.is_some() {}
    assert_eq!(started.elapsed(), Duration::from_secs(45));
    assert_eq!(
        setup.hub.open_streams(&setup.world.ctx("alice")),
        0,
        "an ended stream gives its place back"
    );
}

#[tokio::test(start_paused = true)]
async fn a_lost_wakeup_is_covered_by_the_poll() {
    let setup = setup();
    let (_, root) = setup.world.personal_drive("alice").await;
    let mut stream = setup.watch("alice", None).await;
    let event = NewEvent::new(setup.world.tenant(), EventKind::FileRenamed, None).node(&root);
    let mut tx = setup.world.uow.begin().await.unwrap();
    let seq = tx.events().append(&event).await.unwrap();
    tx.commit().await.unwrap();

    let started = tokio::time::Instant::now();
    let item = stream.next().await.unwrap().unwrap();
    assert!(
        matches!(item, WatchItem::Change(e) if e.seq == seq),
        "read without a wake-up"
    );
    assert!(started.elapsed() <= POLL);
}

#[tokio::test]
async fn the_eleventh_stream_of_a_principal_is_refused_with_retry_after() {
    let setup = setup();
    let mut streams = Vec::new();
    for _ in 0..10 {
        streams.push(setup.watch("alice", None).await);
    }
    let err = setup.open("alice", WatchRequest::default()).await.err();
    let err = err.expect("over the cap");
    assert_eq!(err.code(), ErrorCode::RateLimited);
    assert_eq!(err.retry_after(), Some(RETRY_AFTER));
    let bob = setup.open("bob", WatchRequest::default()).await;
    assert!(bob.is_ok(), "the cap is per principal");

    streams.pop();
    assert!(setup.open("alice", WatchRequest::default()).await.is_ok());
}

#[tokio::test]
async fn shutdown_ends_open_streams_at_once_and_refuses_new_ones() {
    let setup = setup();
    let mut stream = setup.watch("alice", None).await;
    let pending = tokio::spawn(async move { stream.next().await.is_none() });
    tokio::task::yield_now().await;

    setup.hub.shutdown();
    let ended = tokio::time::timeout(SOON, pending).await;
    assert!(ended.unwrap().unwrap(), "the stream ended without an item");
    let err = setup.open("alice", WatchRequest::default()).await.err();
    assert_eq!(err.unwrap().code(), ErrorCode::Unavailable);
}

#[tokio::test]
async fn every_stream_shares_one_bus_subscription() {
    #[derive(Debug, Default)]
    struct CountingBus {
        inner: FakeEventBus,
        subscriptions: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl EventBus for CountingBus {
        async fn publish(&self, seq: EventSeq) -> Result<(), AppError> {
            self.inner.publish(seq).await
        }

        async fn subscribe(&self) -> Result<crate::ports::Wakeups, AppError> {
            self.subscriptions
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.inner.subscribe().await
        }
    }

    let world = FakeWorld::new();
    let bus = Arc::new(CountingBus::default());
    let hub = WatchHub::new(bus.clone(), WatchSettings::default());
    let services = Arc::new(world.services.clone());
    let mut streams = Vec::new();
    for who in ["alice", "bob", "alice"] {
        let opened = hub.open(services.clone(), world.ctx(who), WatchRequest::default());
        streams.push(opened.await.unwrap());
    }
    let subscriptions = bus.subscriptions.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(subscriptions, 1);
}

mod backlog {
    //! A stream catching up over changes the caller may not see.

    use super::*;
    use crate::usecases::changes::SCAN_BUDGET;

    /// Renames past [`SCAN_BUDGET`] in one commit, without a wake-up, then a trash: a stream
    /// that only shows trashes sees nothing but the last change.
    async fn hidden_backlog(setup: &Setup) -> (EventSeq, EventSeq, EventSeq) {
        let (_, root) = setup.world.personal_drive("alice").await;
        let seen = setup.rename(&root, "seen").await;
        let mut tx = setup.world.uow.begin().await.unwrap();
        let mut last = seen;
        for n in 0..SCAN_BUDGET * 2 + 500 {
            let event = NewEvent::new(setup.world.tenant(), EventKind::FileRenamed, None)
                .node(&root)
                .change("name", "old", n.to_string());
            last = tx.events().append(&event).await.unwrap();
        }
        tx.commit().await.unwrap();
        let trashed = setup.trash(&root).await;
        (seen, last, trashed)
    }

    async fn trashes_after(setup: &Setup, after: EventSeq) -> WatchStream {
        let request = WatchRequest {
            after: Some(after),
            kinds: Some(BTreeSet::from([EventKind::FileTrashed])),
            ..WatchRequest::default()
        };
        setup.open("alice", request).await.unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn checkpoints_move_the_resume_point_across_a_hidden_backlog() {
        let setup = setup();
        let (seen, last_hidden, trashed) = hidden_backlog(&setup).await;
        let mut stream = trashes_after(&setup, seen).await;
        let mut checkpoints = Vec::new();
        loop {
            match stream.next().await.unwrap().unwrap() {
                WatchItem::Checkpoint(position) => checkpoints.push(position.seq),
                WatchItem::Change(event) => {
                    assert_eq!(event.seq, trashed);
                    break;
                }
                WatchItem::KeepAlive => panic!("a backlog read sends a checkpoint"),
            }
        }
        assert!(checkpoints.len() >= 2, "{checkpoints:?}");
        assert!(
            checkpoints.is_sorted() && checkpoints[0] > seen,
            "{checkpoints:?}"
        );
        assert!(
            *checkpoints.last().unwrap() <= last_hidden,
            "never past a change to send"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_catching_up_still_ends_at_its_lifetime() {
        let settings = WatchSettings {
            max_duration: Duration::from_secs(45),
            ..WatchSettings::default()
        };
        let setup = setup_with(FakeWorld::new(), settings);
        let (seen, _, _) = hidden_backlog(&setup).await;
        let mut stream = trashes_after(&setup, seen).await;
        tokio::time::advance(Duration::from_secs(46)).await;
        assert!(stream.next().await.is_none(), "ended inside the backlog");
    }

    #[tokio::test(start_paused = true)]
    async fn a_hidden_tail_is_sent_as_a_checkpoint_instead_of_a_keepalive() {
        let setup = setup();
        let (_, root) = setup.world.personal_drive("alice").await;
        let request = WatchRequest {
            kinds: Some(BTreeSet::from([EventKind::FileTrashed])),
            ..WatchRequest::default()
        };
        let mut stream = setup.open("alice", request).await.unwrap();
        let hidden = setup.rename(&root, "hidden").await;
        let item = stream.next().await.unwrap().unwrap();
        assert!(
            matches!(item, WatchItem::Checkpoint(position) if position.seq == hidden),
            "{item:?}"
        );
        let item = stream.next().await.unwrap().unwrap();
        assert_eq!(item, WatchItem::KeepAlive, "one checkpoint per position");
    }
}

#[tokio::test]
async fn shutdown_drops_changes_read_but_not_yet_sent() {
    let setup = setup();
    let (_, root) = setup.world.personal_drive("alice").await;
    let seen = setup.rename(&root, "seen").await;
    for n in 0..3 {
        setup.rename(&root, &format!("missed {n}")).await;
    }
    let mut stream = setup.watch("alice", Some(seen)).await;
    next_change(&mut stream).await;
    setup.hub.shutdown();
    assert!(stream.next().await.is_none(), "no change after shutdown");
}

#[tokio::test]
async fn quota_admins_watch_quota_events_and_members_do_not() {
    let s = setup();
    s.world.personal_drive("root").await;
    s.world.personal_drive("bob").await;
    let services = Arc::new(s.world.services.clone());
    let mut admin = s
        .hub
        .open(services, s.world.admin_ctx("root"), WatchRequest::default())
        .await
        .unwrap();
    let mut member = s.watch("bob", None).await;
    for kind in [
        EventKind::QuotaWarning,
        EventKind::QuotaExceeded,
        EventKind::QuotaCleared,
    ] {
        let event = NewEvent::new(s.world.tenant(), kind, None)
            .field("scope", "tenant")
            .field("level", 100)
            .field("previousLevel", 95)
            .field("usedBytes", 100)
            .field("limitBytes", 100);
        let seq = s.commit(event).await;
        assert_eq!(next_change(&mut admin).await, seq, "{kind}");
    }
    quiet(&mut member).await;
}
