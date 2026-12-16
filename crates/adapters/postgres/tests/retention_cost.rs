//! What the deletion gate and its triggers cost (retention task 2.6): 100,000 nodes deleted 500
//! at a time, with the statements of a permanent delete (`usecases/tree/parts.rs`), on the
//! schema before the triggers without the gate, and on today's with it. Two trees: files with a
//! version each, and folders only, whose deletion costs least and so shows the gate most.
//!
//! Deleting a version makes the foreign key `nodes_current_version_fk` look for nodes that name
//! it, which without an index reads every node of the tenant, seconds per part at this size. That
//! is the same with and without the gate and would hide it, so every variant gets an index here.
//!
//! The variants take turns part by part, the order turning by one each time, so whatever else the
//! machine does slows them alike; a run's overhead compares sums over the same 200 turns.
//!
//! Ignored: it takes minutes and its figures mean something only on a quiet machine. Run it as
//! docs/ops/reference-runs/README.md says ("Deletion gate overhead").
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod holds_support;
mod moves_support;
mod usage_support;

use std::time::{Duration, Instant};

use rustdrive_application::content::release_versions;
use rustdrive_application::outbox::enqueue;
use rustdrive_application::outbox::tuples::parent_of;
use rustdrive_application::ports::DeletionScope;
use rustdrive_application::quota::Meter;
use rustdrive_application::retention::lock_deletions;
use rustdrive_domain::{
    Deletion, EventKind, LevelPolicy, NewEvent, NodeId, RelationshipOp, SubjectId,
};
use rustdrive_postgres::MIGRATOR;
use serde_json::{Value, json};
use sqlx::migrate::Migrator;

use holds_support::{Stack, stack_on};
use moves_support::{empty_db, shard_db};

const PART: u16 = 500;
const RUNS: usize = 5;

/// One installation under test.
struct Variant {
    name: &'static str,
    /// Today's code asks the gate before each part.
    gated: bool,
    /// The most it may cost over the first variant, in percent; `None`: only reported.
    limit: Option<f64>,
    stack: Stack,
    runs: Vec<Duration>,
    /// The last run's time by step of a part ([`STEPS`]).
    steps: [Duration; STEPS.len()],
}

const STEPS: [&str; 5] = ["gate", "choose", "delete", "account", "commit"];

/// Adds the time since the last mark to each step in turn.
struct Laps<'a> {
    steps: &'a mut [Duration; STEPS.len()],
    last: Instant,
}

impl Laps<'_> {
    fn mark(&mut self, step: usize) {
        let now = Instant::now();
        self.steps[step] += now - self.last;
        self.last = now;
    }
}

/// One part as `Deleter::commit_part` deletes it; whether it was the last.
async fn delete_part(s: &Stack, top: NodeId, gated: bool, laps: &mut Laps<'_>) -> bool {
    let (tenant, now) = (s.tenant(), s.services.clock.now());
    let mut tx = s.services.uow.begin().await.unwrap();
    if gated {
        let lock = lock_deletions(tx.as_mut(), tenant).await.unwrap();
        let scope = DeletionScope::Subtree(top);
        lock.ensure_deletable(tx.as_mut(), scope, Deletion::Requested)
            .await
            .unwrap();
    }
    laps.mark(0);
    let node = tx.tree().get_for_update(tenant, top).await.unwrap();
    let node = node.unwrap();
    tx.tree().is_purging(tenant, top).await.unwrap();
    let doomed = tx.tree().next_delete_part(tenant, top, PART).await.unwrap();
    let ids: Vec<NodeId> = doomed.iter().map(|n| n.id).collect();
    laps.mark(1);
    let deleted = tx.tree().delete_nodes(tenant, &ids).await.unwrap();
    laps.mark(2);
    let versions: Vec<_> = deleted.iter().flat_map(|d| d.versions.clone()).collect();
    let (levels, alice) = (LevelPolicy::default(), SubjectId::new("alice"));
    let meter = Meter::new(&levels, Some(&alice), now);
    release_versions(tx.as_mut(), meter, tenant, &versions)
        .await
        .unwrap();
    let parents = doomed.iter().map(|n| parent_of(n).unwrap());
    let parents = parents.map(RelationshipOp::Delete).collect();
    enqueue(tx.as_mut(), parents).await.unwrap();
    let event = NewEvent::new(tenant, EventKind::FileDeleted, Some(alice.clone()))
        .node(&node)
        .field("nodes", deleted.len());
    tx.events().append(&event).await.unwrap();
    laps.mark(3);
    tx.commit().await.unwrap();
    laps.mark(4);
    ids.contains(&top)
}

/// What the deleted tree is made of.
#[derive(Clone, Copy)]
enum Tree {
    Files,
    Folders,
}

async fn seed(s: &Stack, tree: Tree, round: usize) -> NodeId {
    let name = format!("big {round}");
    let (top, total) = match tree {
        Tree::Files => s.big_folder(&name, 1000, 99).await,
        Tree::Folders => s.big_tree(&name, 1000, 99).await,
    };
    assert_eq!(total, 100_001);
    top
}

/// Deletes the next part of the variant's tree and adds its time to the run's.
async fn turn(variant: &mut Variant, top: NodeId) -> bool {
    let started = Instant::now();
    let mut laps = Laps {
        steps: &mut variant.steps,
        last: started,
    };
    let done = delete_part(&variant.stack, top, variant.gated, &mut laps).await;
    *variant.runs.last_mut().unwrap() += started.elapsed();
    done
}

/// Each variant deletes a tree of its own, one part at a time in turns.
async fn run(variants: &mut [Variant], tree: Tree, round: usize) {
    let mut tops = Vec::new();
    for variant in variants.iter_mut() {
        tops.push(seed(&variant.stack, tree, round).await);
        variant.runs.push(Duration::ZERO);
        variant.steps = Default::default();
    }
    variants[0].stack.execute("CHECKPOINT".into()).await;
    // Trees of one shape take as many parts, give or take one at the end.
    let mut done = vec![false; variants.len()];
    for first in 0.. {
        for n in 0..variants.len() {
            let n = (first + n) % variants.len();
            if !done[n] {
                done[n] = turn(&mut variants[n], tops[n]).await;
            }
        }
        if done.iter().all(|d| *d) {
            break;
        }
    }
    for variant in variants.iter() {
        let ms = variant.runs[round].as_secs_f64() * 1000.0;
        let steps: Vec<_> = STEPS.iter().zip(variant.steps).collect();
        eprintln!("{round} {:<14} {ms:>7.0} ms {steps:?}", variant.name);
        // The next run starts as this one did.
        for table in [
            "nodes",
            "versions",
            "blobs",
            "relationship_outbox",
            "tenant_usage",
        ] {
            let vacuum = format!("VACUUM ANALYZE {table}");
            variant.stack.execute(vacuum).await;
        }
    }
}

const INDEX: &str = "CREATE INDEX nodes_by_current_version ON nodes
                     (tenant_id, current_version_id) WHERE current_version_id IS NOT NULL;";

/// The release before the gate and the triggers.
async fn before_retention() -> Stack {
    let db = empty_db().await.unwrap();
    let before: Vec<_> = MIGRATOR
        .iter()
        .filter(|m| m.version < 1400)
        .cloned()
        .collect();
    Migrator::with_migrations(before)
        .run(db.pool())
        .await
        .unwrap();
    let s = stack_on(db).await;
    s.execute(INDEX.into()).await;
    s.big_folder("elsewhere", 10, 100).await;
    s
}

/// A thousand files of alice's under another folder, for the hold elsewhere.
async fn elsewhere() -> (Stack, NodeId) {
    let s = stack_on(shard_db().await.unwrap()).await;
    s.execute(INDEX.into()).await;
    let (folder, _) = s.big_folder("elsewhere", 10, 100).await;
    (s, folder)
}

#[tokio::test]
#[ignore = "a benchmark of several minutes"]
async fn the_gate_adds_little_to_a_large_delete() {
    if std::env::var("RUSTDRIVE_TEST_DATABASE_URL").is_err() {
        return;
    }
    let folders = measure(Tree::Folders).await;
    let files = measure(Tree::Files).await;
    let report = json!({ "nodes": 100_001, "nodes_per_part": PART, "files": files,
                         "folders": folders });
    eprintln!("{report:#}");
    if let Ok(path) = std::env::var("RUSTDRIVE_REPORT") {
        std::fs::write(path, format!("{report:#}\n")).unwrap();
    }
    assert_eq!(report["files"]["passed"], true);
    assert_eq!(report["folders"]["passed"], true);
}

/// [`RUNS`] runs of every variant.
async fn measure(tree: Tree) -> Value {
    let (held, folder) = elsewhere().await;
    held.hold(folder).await;
    let (by_user, folder) = elsewhere().await;
    by_user
        .execute(format!(
            "UPDATE versions SET created_by = 'counsel' WHERE node_id IN
                 (SELECT n.id FROM nodes n JOIN nodes t ON n.path <@ t.path WHERE t.id = '{folder}')"
        ))
        .await;
    by_user.hold_user("counsel").await;
    let variant = |name, gated, limit, stack| Variant {
        name,
        gated,
        limit,
        stack,
        runs: Vec::new(),
        steps: Default::default(),
    };
    let mut variants = [
        variant("before", false, None, before_retention().await),
        variant("no hold", true, Some(10.0), elsewhere().await.0),
        variant("hold elsewhere", true, Some(30.0), held),
        variant("user held", true, Some(30.0), by_user),
    ];
    for round in 0..RUNS {
        run(&mut variants, tree, round).await;
    }
    report(&variants)
}

/// The variants' times and, per run, what each cost over the first variant; the limit is on the
/// median of the runs.
fn report(variants: &[Variant]) -> Value {
    let round = |x: f64| (x * 10.0).round() / 10.0;
    let mut passed = true;
    let mut rows = Vec::new();
    for variant in variants {
        let pairs = variant.runs.iter().zip(&variants[0].runs);
        let mut overheads: Vec<f64> = pairs
            .map(|(run, base)| (run.as_secs_f64() / base.as_secs_f64() - 1.0) * 100.0)
            .collect();
        overheads.sort_by(f64::total_cmp);
        let median = overheads[overheads.len() / 2];
        passed &= variant.limit.is_none_or(|limit| median <= limit);
        let ms = variant
            .runs
            .iter()
            .map(|d| (d.as_secs_f64() * 1000.0).round());
        rows.push(json!({
            "variant": variant.name,
            "runs_ms": ms.collect::<Vec<_>>(),
            "overheads_percent": overheads.iter().copied().map(round).collect::<Vec<_>>(),
            "median_overhead_percent": round(median),
            "limit_percent": variant.limit,
        }));
    }
    json!({ "passed": passed, "variants": rows })
}
