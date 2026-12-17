//! The operator's reads over the fakes (task 4.5): the recheck of a database restored to before
//! holds were placed, extended and lifted; the status; the list of holds.

use std::sync::Arc;

use rustdrive_domain::{Event, EventSeq, HoldId, Node};
use time::Duration as Span;

use super::*;
use crate::audit::{AuditWriter, CheckpointPolicy, WriterSettings};
use crate::error::ErrorCode;
use crate::fakes::{FakeSingletonLock, FakeWorld};
use crate::ports::kms::KmsKeyId;
use crate::ports::{Clock, HoldSummary};
use crate::retention::operator::{holds, status};
use crate::retention::testing::{set_database_ahead, switch};
use crate::retention::{RetentionSettings, Stopped};
use crate::usecases::legal_holds::{
    HoldOn, LiftHold, PlaceHold, add_targets, lift_hold, place_hold,
};
use crate::usecases::tree::testing::folder;
use crate::usecases::tree::{UpdateNode, update_node};

/// An organization whose audit log is chained, with a drive of alice's.
struct Env {
    world: FakeWorld,
    org: OrgId,
    root: Node,
}

impl Env {
    async fn new() -> Self {
        let world = FakeWorld::new();
        world.join("alice").await;
        let (_, root) = world.personal_drive("alice").await;
        let org = {
            let state = world.uow.state().await;
            state.tenants.tenants[&world.tenant()].org.clone()
        };
        Self { world, org, root }
    }

    async fn folder(&self, name: &str) -> Node {
        folder(&self.world, "alice", self.root.id, name).await
    }

    async fn place(&self, name: &str, targets: Vec<HoldOn>) -> HoldId {
        let counsel = self.world.admin_ctx("counsel");
        let cmd = PlaceHold {
            name: name.into(),
            reason: "litigation".into(),
            targets,
        };
        let placed = place_hold(&self.world.services, &counsel, cmd).await;
        placed.unwrap().hold.hold.id
    }

    async fn add(&self, hold: HoldId, on: HoldOn) {
        let counsel = self.world.admin_ctx("counsel");
        add_targets(&self.world.services, &counsel, hold, vec![on])
            .await
            .unwrap();
    }

    async fn lift(&self, id: HoldId, name: &str) -> HoldSummary {
        let counsel = self.world.admin_ctx("counsel");
        let cmd = LiftHold {
            id,
            reason: "settled".into(),
            confirm_name: name.into(),
        };
        lift_hold(&self.world.services, &counsel, cmd)
            .await
            .unwrap()
    }

    async fn move_into(&self, node: &Node, parent: &Node) {
        let cmd = UpdateNode {
            id: node.id,
            name: None,
            parent: Some(parent.id),
            description: None,
            confidential: None,
            starred: None,
        };
        let alice = self.world.ctx("alice");
        update_node(&self.world.services, &alice, cmd, |_| Ok(()))
            .await
            .unwrap();
    }

    /// Chains the events so far and returns the tenant's whole log, as an export has it.
    async fn export(&self) -> Vec<ExportedEntry> {
        let log = &self.world.audit;
        let chained = log.head(self.world.tenant()).await.unwrap();
        let known = chained.map_or(0, |_| log.entries().last().unwrap().event_seq.0);
        let events: Vec<Event> = self.world.uow.state().await.events.events.clone();
        for event in events.into_iter().filter(|e| e.seq > EventSeq(known)) {
            log.push_event(event);
        }
        let settings = WriterSettings {
            batch: 500,
            checkpoints: CheckpointPolicy::default(),
            signing_key: KmsKeyId("audit".into()),
        };
        let lock = Arc::new(FakeSingletonLock::default());
        let (kms, clock) = (self.world.kms.clone(), self.world.clock.clone());
        let writer = AuditWriter::new(log.clone(), lock, kms, clock, settings);
        writer.tick().await.unwrap();
        log.entries().iter().map(exported).collect()
    }

    async fn recheck(&self, export: &[ExportedEntry]) -> Result<Recheck, AppError> {
        let s = &self.world.services;
        recheck(&*s.uow, &*s.audit, &self.org, export).await
    }

    /// The database as it is now, to go back to.
    async fn restore_point(&self) -> crate::fakes::FakeState {
        self.world.uow.state().await
    }

    async fn restore(&self, point: crate::fakes::FakeState) {
        *self.world.uow.shared_state().lock().await = point;
    }
}

fn exported(entry: &AuditEntry) -> ExportedEntry {
    ExportedEntry {
        seq: entry.seq,
        prev_hash: entry.prev_hash.clone(),
        entry_hash: entry.entry_hash.clone(),
        actor: entry.actor.as_ref().map(|a| a.as_str().to_owned()),
        action: entry.action.clone(),
        payload: entry.payload.clone(),
        at: entry.at,
    }
}

#[tokio::test]
async fn what_a_restore_lost_is_reported_with_its_targets() {
    let env = Env::new().await;
    let (docs, kept) = (env.folder("docs").await, env.folder("kept").await);
    let early = env.place("early", vec![HoldOn::Node(docs.id)]).await;
    let ended = env.place("ended", vec![HoldOn::Node(docs.id)]).await;
    let same = env.place("same", vec![HoldOn::Node(docs.id)]).await;
    let point = env.restore_point().await;

    // After the restore point: a new file, a hold on it and more, a target added by a person
    // and one by a move, a hold lifted, and one both placed and lifted.
    let new = env.folder("new").await;
    let user = HoldOn::User(SubjectId::new("alice"));
    let targets = vec![HoldOn::Node(kept.id), HoldOn::Node(new.id), user];
    let lost = env.place("lost", targets).await;
    env.add(early, HoldOn::Node(kept.id)).await;
    let inner = folder(&env.world, "alice", docs.id, "inner").await;
    env.move_into(&inner, &env.root).await;
    env.lift(ended, "ended").await;
    let brief = env.place("brief", vec![HoldOn::Node(docs.id)]).await;
    env.lift(brief, "brief").await;
    let export = env.export().await;
    assert_eq!(env.recheck(&export).await.unwrap().findings, []);
    env.restore(point).await;

    let report = env.recheck(&export).await.unwrap();

    assert_eq!(report.entries, (1, export.last().unwrap().seq));
    assert_eq!(report.not_in_export, 0);
    let todo = |id: HoldId| {
        let found = report.findings.iter().find(|f| f.id == id.to_string());
        found.map(|f| f.todo.clone())
    };
    let placed = Targets {
        present: vec![
            HoldTarget::Folder(kept.id),
            HoldTarget::User(SubjectId::new("alice")),
        ],
        absent: vec![HoldTarget::Folder(new.id)],
    };
    assert_eq!(todo(lost), Some(Todo::Place(placed)));
    let added = Targets {
        present: vec![HoldTarget::Folder(kept.id)],
        absent: vec![HoldTarget::Folder(inner.id)],
    };
    assert_eq!(todo(early), Some(Todo::AddTargets(added)));
    assert!(matches!(todo(ended), Some(Todo::Lift { reason, .. }) if reason == "settled"));
    assert!(matches!(todo(brief), Some(Todo::Nothing { .. })));
    // `same` gained the node that moved out of the folder it is on.
    assert!(matches!(todo(same), Some(Todo::AddTargets(_))));
    let finding = report.findings.iter().find(|f| f.id == lost.to_string());
    let finding = finding.unwrap();
    assert_eq!(finding.name.as_deref(), Some("lost"));
    assert_eq!(finding.reason.as_deref(), Some("litigation"));
    let by = finding.placed.as_ref().and_then(|act| act.by.as_deref());
    assert_eq!(by, Some("counsel"));
}

/// A lost hold gets a new ID when it is placed again; the next recheck accepts it once it is on
/// everything that can be held.
#[tokio::test]
async fn a_hold_placed_again_is_no_longer_missing() {
    let env = Env::new().await;
    let (docs, kept) = (env.folder("docs").await, env.folder("kept").await);
    let point = env.restore_point().await;
    let targets = vec![HoldOn::Node(docs.id), HoldOn::Node(kept.id)];
    env.place("lost", targets.clone()).await;
    let export = env.export().await;
    env.restore(point).await;

    let todo = || async {
        let report = env.recheck(&export).await.unwrap();
        report.findings[0].todo.clone()
    };
    env.place("another", targets).await;
    assert!(todo().await.is_open(), "another case");
    let again = env.place("lost", vec![HoldOn::Node(docs.id)]).await;
    assert!(todo().await.is_open(), "one target short");
    env.add(again, HoldOn::Node(kept.id)).await;
    assert_eq!(todo().await, Todo::Replaced);
    env.lift(again, "lost").await;
    assert!(todo().await.is_open(), "lifted");
}

#[tokio::test]
async fn an_export_older_than_the_database_asks_for_nothing() {
    let env = Env::new().await;
    let docs = env.folder("docs").await;
    let hold = env.place("early", vec![HoldOn::Node(docs.id)]).await;
    let export = env.export().await;
    env.lift(hold, "early").await;
    env.place("later", vec![HoldOn::Node(docs.id)]).await;

    let report = env.recheck(&export).await.unwrap();

    assert_eq!(report.findings, []);
    assert_eq!(report.not_in_export, 1);
}

#[tokio::test]
async fn an_export_that_cannot_be_trusted_is_refused() {
    let env = Env::new().await;
    let docs = env.folder("docs").await;
    for name in ["first", "second", "third"] {
        env.place(name, vec![HoldOn::Node(docs.id)]).await;
    }
    let export = env.export().await;
    let last = export.len() - 1;
    assert_eq!(last, 2);

    let gap = [export[..last - 1].to_vec(), export[last..].to_vec()].concat();
    let mut relinked = export.clone();
    relinked[last].prev_hash = vec![9; 32];
    let mut restricted = export.clone();
    restricted[last].action = RESTRICTED.into();
    let mut foreign = export.clone();
    foreign[0].entry_hash = vec![9; 32];
    foreign[1].prev_hash = vec![9; 32];
    let mut later = export[last..].to_vec();
    later[0].seq += 5;
    let mut unknown = export.clone();
    unknown[last].action = "legal_hold.split".into();
    let mut unreadable = export.clone();
    unreadable[last].payload = Map::new();
    let cases = [
        (vec![], "empty"),
        (gap, "does not follow"),
        (relinked, "does not follow"),
        (restricted, "drive.admin.legal_hold"),
        (foreign, "does not join"),
        (later, "does not join"),
        (unknown, "does not know"),
        (unreadable, "not readable"),
    ];
    for (export, why) in cases {
        let err = env.recheck(&export).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
        assert!(err.detail().contains(why), "{why}: {}", err.detail());
    }
    // A part that starts within the database's log is enough, whatever came before it.
    assert_eq!(env.recheck(&export[last..]).await.unwrap().findings, []);
    let s = &env.world.services;
    let nobody = OrgId::new("org-nobody");
    let err = recheck(&*s.uow, &*s.audit, &nobody, &export).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn the_status_says_whether_deletion_runs_and_counts_the_holds() {
    let env = Env::new().await;
    let docs = env.folder("docs").await;
    let hold = env.place("early", vec![HoldOn::Node(docs.id)]).await;
    env.place("other", vec![HoldOn::Node(docs.id)]).await;
    env.lift(hold, "early").await;
    let uow = &*env.world.services.uow;

    let running = switch(&env.world, RetentionSettings::default());
    let found = status(&running, uow).await.unwrap();
    assert_eq!((found.stopped, found.active_holds), (None, 1));
    assert_eq!(found.database_time, env.world.clock.now());

    let paused = RetentionSettings {
        paused: true,
        ..RetentionSettings::default()
    };
    let found = status(&switch(&env.world, paused), uow).await.unwrap();
    assert_eq!(found.stopped, Some(Stopped::Paused));
    set_database_ahead(&env.world, Span::days(1)).await;
    let found = status(&running, uow).await.unwrap();
    assert_eq!(found.stopped, Some(Stopped::ClockSkew));
}

#[tokio::test]
async fn an_operator_lists_the_holds_of_one_organization() {
    let env = Env::new().await;
    let docs = env.folder("docs").await;
    let hold = env.place("early", vec![HoldOn::Node(docs.id)]).await;
    env.place("other", vec![HoldOn::Node(docs.id)]).await;
    env.lift(hold, "early").await;
    let uow = &*env.world.services.uow;

    let names = |found: Vec<HoldSummary>| {
        let mut names: Vec<_> = found.into_iter().map(|h| h.hold.name).collect();
        names.sort();
        names
    };
    let active = holds(uow, &env.org, true).await.unwrap();
    assert_eq!(names(active), ["other"]);
    let all = holds(uow, &env.org, false).await.unwrap();
    assert_eq!(names(all), ["early", "other"]);
    let unknown = holds(uow, &OrgId::new("org-nobody"), true).await;
    assert_eq!(unknown.unwrap_err().code(), ErrorCode::NotFound);
}
