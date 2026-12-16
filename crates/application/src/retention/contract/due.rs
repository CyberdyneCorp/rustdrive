//! The contract every [`RetentionDue`](crate::ports::RetentionDue) passes (retention group 3), on
//! the [`World`] of the repositories' contract: what the policies make due, what the listings
//! leave out, and what a preview counts.

use rustdrive_domain::retention::TrashPeriod::{Days, Forever};
use rustdrive_domain::retention::{PolicyRules, PolicyScope, TrashPeriod};
use rustdrive_domain::{
    HoldTarget, NodeId, PolicyId, SubjectId, Timestamp, Trash, Version, VersionId,
};
use time::Duration;

use super::{AT, World, blob_id, id, trash_days, user};
use crate::ports::{DueContent, ExpiredTrash, TrashRule};

/// Expands into one `#[tokio::test]` per case; see
/// [`retention_contract_tests!`](crate::retention_contract_tests).
#[macro_export]
macro_rules! retention_due_contract_tests {
    ($database:expr) => {
        $crate::retention_due_contract_tests!(@cases $database;
            without_a_policy_trash_expires_after_the_installations_period,
            trash_follows_the_policies_of_its_place,
            an_item_waits_for_the_folders_inside_it,
            a_waiting_cancelled_or_removed_policy_does_not_count,
            preserved_items_are_not_listed,
            items_left_purging_are_listed_whatever_their_age,
            a_version_is_due_past_every_rule,
            current_kept_trashed_and_quarantined_versions_are_never_due,
            preserved_versions_are_not_due,
            files_with_due_versions_are_paged,
            tenants_are_listed_once_a_version_rule_is_in_force,
            a_scopes_due_content_is_counted,
            a_folders_way_up_ends_at_its_drive);
    };
    (@cases $database:expr; $($case:ident),+) => {
        $(
            #[tokio::test]
            async fn $case() {
                let Some((uow, _guard)) = $database.await else { return };
                let world = $crate::retention::contract::World::seed(uow).await;
                $crate::retention::contract::due::$case(&world).await;
            }
        )+
    };
}

const NONE: Duration = Duration::ZERO;

fn day(n: i64) -> Timestamp {
    AT + Duration::days(n)
}

/// Judged `n` days after the seed, with an installation that keeps trash for 30 days.
fn after(n: i64) -> TrashRule {
    TrashRule {
        at: day(n),
        installation: std::time::Duration::from_hours(30 * 24),
    }
}

fn keep(last: Option<u32>, days: Option<u32>) -> PolicyRules {
    PolicyRules {
        version_keep_last: last,
        version_keep_days: days,
        ..PolicyRules::default()
    }
}

fn trash(period: TrashPeriod) -> PolicyRules {
    PolicyRules {
        trash: Some(period),
        ..PolicyRules::default()
    }
}

impl World {
    async fn trash(&self, node: NodeId, at: Timestamp) {
        let trash = Trash {
            at,
            by: user("dave"),
            root: node,
        };
        let mut tx = self.begin().await;
        let trashed = tx.tree().trash_subtree(self.tenant, node, &trash).await;
        trashed.expect("trash");
        tx.commit().await.expect("commit the trash");
    }

    /// The expired items, read one per page.
    async fn expired(&self, rule: TrashRule) -> Vec<NodeId> {
        let mut tx = self.begin().await;
        let (mut items, mut last): (Vec<NodeId>, Option<ExpiredTrash>) = (Vec::new(), None);
        loop {
            let page = tx.retention_due().expired_trash(rule, last, 1).await;
            let page = page.expect("expired_trash");
            assert!(page.len() <= 1);
            let Some(item) = page.first() else {
                break;
            };
            assert_eq!(item.tenant, self.tenant);
            items.push(item.node);
            last = Some(*item);
        }
        items
    }

    async fn is_expired(&self, node: NodeId, rule: TrashRule) -> bool {
        let mut tx = self.begin().await;
        let expired = tx.retention_due().trash_expired(self.tenant, node, rule);
        expired.await.expect("trash_expired")
    }

    /// Puts a policy in force from the seed on.
    async fn policy_from_the_start(&self, n: u128, scope: PolicyScope, rules: PolicyRules) {
        self.set_policy(n, scope, rules, AT, NONE).await;
    }

    /// Gives `file` versions `from..=to`, the n-th created n days after the seed by Bob; the
    /// last one is current.
    async fn add_versions(&self, file: NodeId, from: u32, to: u32) {
        let mut tx = self.begin().await;
        for number in from..=to {
            let version = Version {
                id: version_id(file, number),
                tenant: self.tenant,
                node: file,
                number,
                blob: blob_id(1),
                size: 10,
                mime_type: "text/plain".into(),
                label: Some("draft".into()),
                keep_forever: false,
                created_by: user("bob"),
                created_at: day(number.into()),
            };
            tx.versions().insert(&version).await.expect("insert");
        }
        let node = tx.tree().get(self.tenant, file).await.expect("get");
        let mut node = node.expect("the file");
        node.current_version = Some(version_id(file, to));
        tx.tree().update(&node).await.expect("update");
        tx.commit().await.expect("commit the versions");
    }

    /// The numbers of `file`'s due versions.
    async fn due(&self, file: NodeId, at: Timestamp) -> Vec<u32> {
        let mut tx = self.begin().await;
        let due = tx.retention_due().due_versions(self.tenant, file, at, 100);
        let due = due.await.expect("due_versions");
        due.iter().map(|v| v.number).collect()
    }

    /// The files with a due version, looked at one per page.
    async fn prunable(&self, at: Timestamp) -> Vec<NodeId> {
        let mut tx = self.begin().await;
        let (mut due, mut last) = (Vec::new(), None);
        loop {
            let page = tx.retention_due().prunable_files(self.tenant, at, last, 1);
            let page = page.await.expect("prunable_files");
            due.extend(page.due);
            last = page.next;
            if last.is_none() {
                return due;
            }
        }
    }

    async fn expect_expired(&self, rule: TrashRule, expected: &[NodeId], why: &str) {
        assert_eq!(self.expired(rule).await, expected, "{why}");
    }

    async fn expect_prunable(&self, at: Timestamp, expected: &[NodeId], why: &str) {
        assert_eq!(self.prunable(at).await, expected, "{why}");
    }

    async fn expect_due(&self, file: NodeId, at: Timestamp, expected: &[u32], why: &str) {
        assert_eq!(self.due(file, at).await, expected, "{why}");
    }

    async fn expect_active_holds(&self, expected: u64) {
        let mut tx = self.begin().await;
        let holds = tx.retention_due().active_holds().await;
        assert_eq!(holds.expect("active_holds"), expected);
    }

    async fn content(&self, scope: PolicyScope, rule: TrashRule) -> DueContent {
        let mut tx = self.begin().await;
        let due = tx.retention_due().due_content(self.tenant, scope, rule);
        due.await.expect("due_content")
    }
}

fn version_id(file: NodeId, number: u32) -> VersionId {
    VersionId::from_uuid(id((file.as_uuid().as_u128() << 8) + u128::from(number)))
}

pub async fn without_a_policy_trash_expires_after_the_installations_period(w: &World) {
    w.trash(w.a, day(0)).await;
    w.trash(w.sub, day(1)).await;
    w.trash(w.c, day(40)).await;
    w.expect_expired(after(30), &[], "exactly 30 days").await;
    w.expect_expired(after(31), &[w.a], "31 days").await;
    w.expect_expired(after(32), &[w.a, w.sub], "oldest first")
        .await;
    assert!(w.is_expired(w.sub, after(32)).await);
    assert!(!w.is_expired(w.b, after(32)).await, "trashed with sub");
    assert!(!w.is_expired(w.docs, after(32)).await, "not in the trash");
}

pub async fn trash_follows_the_policies_of_its_place(w: &World) {
    w.policy_from_the_start(1, PolicyScope::Tenant, trash_days(60))
        .await;
    w.policy_from_the_start(2, PolicyScope::Folder(w.docs), trash_days(365))
        .await;
    w.policy_from_the_start(3, PolicyScope::Folder(w.sub), trash(Forever))
        .await;
    w.policy_from_the_start(4, PolicyScope::Folder(w.other), trash_days(1))
        .await;
    // A folder below with other rules only does not change the trash period.
    w.policy_from_the_start(5, PolicyScope::Folder(w.alice_drive), keep(Some(3), None))
        .await;
    for item in [w.a, w.b, w.c, w.p] {
        w.trash(item, day(0)).await;
    }
    for (n, expected) in [
        (1, vec![]),
        (2, vec![w.c]),
        (60, vec![w.c]),
        (61, vec![w.c, w.p]),
        (365, vec![w.c, w.p]),
        (366, vec![w.a, w.c, w.p]),
        (9999, vec![w.a, w.c, w.p]),
    ] {
        assert_eq!(w.expired(after(n)).await, expected, "day {n}");
        assert_eq!(w.is_expired(w.a, after(n)).await, n > 365, "day {n}");
    }
}

/// An item goes with everything trashed with it, so a folder inside it that keeps its trash
/// longer keeps the item.
pub async fn an_item_waits_for_the_folders_inside_it(w: &World) {
    w.policy_from_the_start(1, PolicyScope::Folder(w.sub), trash_days(90))
        .await;
    w.policy_from_the_start(2, PolicyScope::Folder(w.other), trash_days(1))
        .await;
    w.trash(w.team, day(0)).await;
    w.expect_expired(after(2), &[], "a shorter one inside")
        .await;
    w.expect_expired(after(90), &[], "exactly 90 days").await;
    w.expect_expired(after(91), &[w.team], "91 days").await;
    w.set_policy(3, PolicyScope::Folder(w.sub), trash(Forever), day(1), NONE)
        .await;
    w.expect_expired(after(9999), &[], "a folder inside keeps it forever")
        .await;
}

pub async fn a_waiting_cancelled_or_removed_policy_does_not_count(w: &World) {
    let tenant = PolicyScope::Tenant;
    w.trash(w.a, day(0)).await;
    w.set_policy(1, tenant, trash_days(5), AT, Duration::days(10))
        .await;
    w.expect_expired(after(9), &[], "waiting").await;
    w.expect_expired(after(10), &[w.a], "its time has come")
        .await;
    assert!(w.cancel_pending(tenant, day(1)).await.is_some());
    w.expect_expired(after(30), &[], "cancelled").await;
    w.set_policy(2, tenant, trash(Forever), day(2), NONE).await;
    w.expect_expired(after(31), &[], "forever").await;
    w.set_policy(3, tenant, PolicyRules::default(), day(3), NONE)
        .await;
    w.expect_expired(after(31), &[w.a], "removed").await;
}

pub async fn preserved_items_are_not_listed(w: &World) {
    for item in [w.docs, w.c, w.p] {
        w.trash(item, day(0)).await;
    }
    let all = [w.docs, w.c, w.p];
    w.expect_expired(after(31), &all, "no hold yet").await;
    w.expect_active_holds(0).await;
    let held = w
        .hold(1, &[HoldTarget::File(w.b), HoldTarget::User(user("bob"))])
        .await;
    // b.txt is in docs/; Bob wrote p.txt.
    w.expect_expired(after(31), &[w.c], "the others are held")
        .await;
    assert!(w.is_expired(w.docs, after(31)).await, "its period is over");
    w.expect_active_holds(1).await;
    w.release(held).await.expect("lifted");
    w.expect_expired(after(31), &[w.c], "in its 7 days of grace")
        .await;
}

pub async fn items_left_purging_are_listed_whatever_their_age(w: &World) {
    let items = [w.docs, w.c, w.p];
    for item in items {
        w.trash(item, day(0)).await;
    }
    let mut tx = w.begin().await;
    for item in items {
        let marked = tx.tree().mark_purging(w.tenant, item).await;
        marked.expect("mark_purging");
    }
    tx.commit().await.expect("commit the marks");
    let list = || async {
        let mut tx = w.begin().await;
        let (mut nodes, mut last) = (Vec::new(), None);
        loop {
            let page = tx.retention_due().purging_nodes(last, 2).await;
            let page = page.expect("purging_nodes");
            nodes.extend(page.iter().map(|(_, node)| *node));
            last = page.last().copied();
            if page.len() < 2 {
                return nodes;
            }
        }
    };
    assert_eq!(list().await, items, "by ID");
    w.expect_expired(after(31), &[], "not listed twice").await;
    w.hold(1, &[HoldTarget::Folder(w.other)]).await;
    assert_eq!(list().await, [w.docs, w.p]);
}

pub async fn a_version_is_due_past_every_rule(w: &World) {
    // Version n was created on day n, so version n was replaced on day n + 1.
    w.add_versions(w.b, 2, 10).await;
    let folder = PolicyScope::Folder(w.docs);
    w.expect_due(w.b, day(9999), &[], "no policy").await;
    for (n, (last, days, at, kept_from)) in (1..).zip([
        (Some(4), None, 10, 7),
        (Some(1), None, 10, 10),
        (Some(99), None, 10, 1),
        // Replaced more than 3 days before day 10: up to version 5 (replaced on day 6).
        (None, Some(3), 10, 6),
        (None, Some(3), 9999, 10),
        (Some(4), Some(3), 10, 6),
        (Some(4), Some(1), 10, 7),
        (Some(8), Some(3), 10, 3),
    ]) {
        w.policy_from_the_start(n, folder, keep(last, days)).await;
        let expected: Vec<u32> = (1..kept_from).collect();
        assert_eq!(w.due(w.b, day(at)).await, expected, "{last:?} {days:?}");
        let found = w.prunable(day(at)).await.contains(&w.b);
        assert_eq!(found, !expected.is_empty());
    }
    // The count from the folder, the age from the tenant.
    w.policy_from_the_start(50, folder, keep(Some(2), None))
        .await;
    w.policy_from_the_start(51, PolicyScope::Tenant, keep(Some(5), Some(3)))
        .await;
    w.expect_due(
        w.b,
        day(10),
        &[1, 2, 3, 4, 5],
        "the folder's count and the tenant's age",
    )
    .await;
    let mut tx = w.begin().await;
    let oldest = tx.retention_due().due_versions(w.tenant, w.b, day(10), 2);
    let oldest = oldest.await.expect("due_versions");
    let oldest: Vec<(u32, u64)> = oldest.iter().map(|v| (v.number, v.size)).collect();
    assert_eq!(oldest, [(1, 1), (2, 10)]);
}

pub async fn current_kept_trashed_and_quarantined_versions_are_never_due(w: &World) {
    w.add_versions(w.b, 2, 5).await;
    w.policy_from_the_start(1, PolicyScope::Tenant, keep(Some(1), None))
        .await;
    let mut tx = w.begin().await;
    let kept = tx.version_history().get(w.tenant, version_id(w.b, 3)).await;
    let mut kept = kept.expect("get").expect("version 3");
    kept.keep_forever = true;
    tx.versions().update(&kept).await.expect("keep it");
    tx.commit().await.expect("commit");
    w.expect_due(w.b, day(9), &[1, 2, 4], "a label protects none")
        .await;

    w.set_quarantined(w.b, true).await;
    w.expect_due(w.b, day(9), &[], "quarantined").await;
    w.set_quarantined(w.b, false).await;
    w.trash(w.b, day(6)).await;
    w.expect_due(w.b, day(9), &[], "in the trash").await;
    w.expect_due(w.docs, day(9), &[], "a folder").await;
}

pub async fn preserved_versions_are_not_due(w: &World) {
    // a.txt: version 1 by Alice, the others by Bob.
    w.add_versions(w.a, 3, 4).await;
    w.policy_from_the_start(1, PolicyScope::Tenant, keep(Some(1), None))
        .await;
    w.expect_due(w.a, day(9), &[1, 2, 3], "no hold yet").await;
    let hers = w.hold(1, &[HoldTarget::User(user("alice"))]).await;
    w.expect_due(w.a, day(9), &[2, 3], "hers stays").await;
    w.hold(2, &[HoldTarget::File(w.a)]).await;
    w.expect_due(w.a, day(9), &[], "the file is held").await;
    w.expect_prunable(day(9), &[], "a held file has nothing to prune")
        .await;
    w.release(hers).await.expect("lifted");
    w.expect_due(w.a, day(9), &[], "the other hold").await;
}

pub async fn files_with_due_versions_are_paged(w: &World) {
    for file in [w.b, w.c, w.p] {
        w.add_versions(file, 2, 3).await;
    }
    w.policy_from_the_start(1, PolicyScope::Tenant, keep(Some(1), None))
        .await;
    w.policy_from_the_start(2, PolicyScope::Folder(w.other), keep(Some(9), None))
        .await;
    // c.txt is looked at and not due.
    w.expect_prunable(day(9), &[w.a, w.b, w.p], "c.txt keeps 9 versions")
        .await;
}

pub async fn tenants_are_listed_once_a_version_rule_is_in_force(w: &World) {
    let tenants = |at: Timestamp| async move {
        let mut tx = w.begin().await;
        let tenants = tx.retention_due().tenants_with_version_rules(at).await;
        tenants.expect("tenants_with_version_rules")
    };
    let (docs, other) = (PolicyScope::Folder(w.docs), PolicyScope::Folder(w.other));
    w.policy_from_the_start(1, docs, trash(Days(9))).await;
    assert!(tenants(day(1)).await.is_empty(), "a trash rule only");
    w.set_policy(2, docs, keep(None, Some(9)), AT, Duration::days(3))
        .await;
    assert!(tenants(day(2)).await.is_empty(), "waiting");
    assert_eq!(tenants(day(3)).await, [w.tenant]);
    w.policy_from_the_start(3, other, keep(Some(9), None)).await;
    assert_eq!(tenants(day(3)).await, [w.tenant], "once");
}

/// Trash counts for a scope it is in and for one inside it; holds do not show.
pub async fn a_scopes_due_content_is_counted(w: &World) {
    w.add_versions(w.a, 3, 4).await;
    w.add_versions(w.c, 2, 2).await;
    w.trash(w.sub, day(0)).await;
    w.trash(w.p, day(0)).await;
    w.policy_from_the_start(1, PolicyScope::Tenant, keep(Some(2), None))
        .await;
    w.hold(1, &[HoldTarget::Drive(w.team)]).await;
    let count = |trashed_items, versions, version_bytes| DueContent {
        trashed_items,
        // sub/ holds b.txt, of 1 byte; p.txt has 1 byte.
        trashed_bytes: trashed_items,
        versions,
        version_bytes,
    };
    for (scope, expected) in [
        (PolicyScope::Tenant, count(2, 2, 2)),
        (PolicyScope::Folder(w.docs), count(1, 2, 2)),
        (PolicyScope::Folder(w.sub), count(1, 0, 0)),
        (PolicyScope::Folder(w.other), count(0, 0, 0)),
    ] {
        assert_eq!(w.content(scope, after(31)).await, expected, "{scope:?}");
    }
    assert_eq!(
        w.content(PolicyScope::Tenant, after(1)).await,
        count(0, 2, 2)
    );
}

pub async fn a_folders_way_up_ends_at_its_drive(w: &World) {
    let mut tx = w.begin().await;
    let missing = NodeId::from_uuid(id(0xDEAD));
    let folders = [w.sub, w.team, missing];
    let ways = tx.retention().ways_up(w.tenant, &folders).await;
    let mut ways = ways.expect("ways_up");
    ways.sort_by_key(Vec::len);
    assert_eq!(ways, [vec![w.team], vec![w.sub, w.docs, w.team]]);
    let new = crate::ports::NewPolicyRevision {
        id: PolicyId::from_uuid(id(1)),
        tenant: w.tenant,
        scope: PolicyScope::Folder(w.docs),
        rules: trash_days(1),
        effective_at: AT,
        created_by: SubjectId::new("admin"),
        created_at: AT,
    };
    tx.retention().add_policy(&new).await.expect("add_policy");
    let due = tx
        .retention_due()
        .due_content(w.tenant, new.scope, after(9))
        .await;
    assert_eq!(due.expect("due_content"), DueContent::default());
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::fakes::{FakeClock, FakeUnitOfWork};
    use crate::uow::UnitOfWork;

    crate::retention_due_contract_tests!(async {
        let clock = Arc::new(FakeClock::default());
        let uow = FakeUnitOfWork::new(clock.clone());
        Some((Arc::new(uow) as Arc<dyn UnitOfWork>, clock))
    });
}
