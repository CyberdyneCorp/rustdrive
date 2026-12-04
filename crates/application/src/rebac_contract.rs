//! The contract every [`RebacPort`] adapter passes (tasks 2.3, 2.4).
//!
//! One list of cases, expanded by [`rebac_contract_tests!`](crate::rebac_contract_tests) into
//! one test per case, runs on the in-memory evaluator ([`FakeRebac`], always, in this crate's
//! tests) and on the Pyloros adapter (`crates/adapters/auth-pyloros/tests/rebac_contract.rs`,
//! when a Pyloros is configured). The two must pass the identical list.
//!
//! Every case writes to fresh object ids, so cases run in parallel and against a shared graph.
//! The [`Harness`] records every relationship a case writes and deletes them afterwards, also
//! when the case fails. Grants need real accounts in Pyloros, so the harness carries four
//! users and one organization whose only member is `users[0]`.
//!
//! A check the graph cannot decide may surface as [`Decision::Undetermined`] or as
//! [`RebacError::Unavailable`] (Pyloros answers a single check's limit with 503); both become
//! 503 `unavailable`, and the cases accept either, never a denial. Which `Unavailable` counts
//! as "past a limit" is the harness's [`LimitError`]: any for the fake, Pyloros' 503 for the
//! adapter, so a timeout or a lost connection cannot pass a limit case.

use std::future::Future;
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use futures::FutureExt as _;
use rustdrive_domain::rebac::{MAX_BULK_CHECKS, MAX_LOOKUP_PAGE, MAX_WRITE_OPS};
use rustdrive_domain::{
    Access, BulkCheck, Check, DriveId, DriveRole, GroupId, Lookup, NodeId, ObjectRef, ObjectType,
    OrgId, Relationship, RelationshipBatch, RelationshipOp, ScopedSubject, ShareRole, Subject,
    SubjectId, SubjectRecord, TenantId,
};
use uuid::Uuid;

use crate::fakes::FakeRebac;
use crate::ports::{Decision, LookupPage, RebacError, RebacPort, ResourcePage};

/// The accounts a run may grant to. Pyloros refuses grants to unknown accounts and
/// organizations, so these exist there.
#[derive(Debug, Clone)]
pub struct Accounts {
    /// Four distinct users; `users[0]` is the only member of `org`.
    pub users: [SubjectId; 4],
    pub org: OrgId,
}

/// Whether an error is the backend's answer to a check past its hop or work limit.
pub type LimitError = fn(&RebacError) -> bool;

/// The port under test, wrapped so every write is recorded for cleanup.
#[derive(Debug)]
pub struct Harness {
    rebac: Recorder,
    tenant: TenantId,
    accounts: Accounts,
    limit_error: LimitError,
}

impl Harness {
    pub fn new(rebac: Arc<dyn RebacPort>, accounts: Accounts) -> Self {
        Self {
            rebac: Recorder {
                inner: rebac,
                written: Mutex::default(),
            },
            tenant: TenantId::from_uuid(Uuid::now_v7()),
            accounts,
            limit_error: |e| matches!(e, RebacError::Unavailable(_)),
        }
    }

    /// Narrows which errors the limit cases accept as "past a limit".
    #[must_use]
    pub fn with_limit_error(mut self, limit_error: LimitError) -> Self {
        self.limit_error = limit_error;
        self
    }

    /// Undetermined, or the backend's limit error: never a decision.
    fn undecided(&self, answer: &Result<Decision, RebacError>) -> bool {
        match answer {
            Ok(decision) => *decision == Decision::Undetermined,
            Err(e) => (self.limit_error)(e),
        }
    }

    /// The in-memory evaluator with the same accounts as a Pyloros run.
    pub fn fake() -> Self {
        let (fake, accounts) = fake_parts();
        Self::new(fake, accounts)
    }

    /// Deletes every relationship the case wrote. Failures are reported, not raised: the
    /// objects are unique to the case, so a leftover changes no other case.
    pub async fn cleanup(&self) {
        let written: Vec<Relationship> = std::mem::take(&mut *self.rebac.written());
        for chunk in written.chunks(MAX_WRITE_OPS) {
            let ops = chunk.iter().cloned().map(RelationshipOp::Delete).collect();
            let result = match RelationshipBatch::new(ops) {
                Ok(batch) => self.rebac.inner.write(&batch).await,
                Err(e) => Err(RebacError::Rejected(e.to_string())),
            };
            if let Err(e) = result {
                eprintln!("contract cleanup left relationships behind: {e}");
            }
        }
    }

    fn user(&self, index: usize) -> SubjectId {
        self.accounts.users[index].clone()
    }

    fn scoped_user(&self, index: usize) -> ScopedSubject {
        ScopedSubject::caller(self.tenant, self.user(index))
    }

    fn scoped(&self, subject: Subject) -> ScopedSubject {
        let record = SubjectRecord {
            tenant: self.tenant,
            subject,
        };
        ScopedSubject::resolve(self.tenant, Some(record)).expect("same tenant")
    }

    fn org(&self) -> ScopedSubject {
        self.scoped(Subject::Org(self.accounts.org.clone()))
    }

    fn drive(&self) -> ObjectRef {
        ObjectRef::drive(self.tenant, DriveId::from_uuid(Uuid::now_v7()))
    }

    fn folder(&self) -> ObjectRef {
        ObjectRef::folder(self.tenant, NodeId::from_uuid(Uuid::now_v7()))
    }

    fn file(&self) -> ObjectRef {
        ObjectRef::file(self.tenant, NodeId::from_uuid(Uuid::now_v7()))
    }

    fn group(&self) -> (ObjectRef, ScopedSubject) {
        let id = GroupId::from_uuid(Uuid::now_v7());
        (
            ObjectRef::group(self.tenant, id),
            self.scoped(Subject::Group(id)),
        )
    }

    /// Writes `relationships` in batches of at most 100 operations.
    async fn write(&self, relationships: Vec<Relationship>) {
        for chunk in relationships.chunks(MAX_WRITE_OPS) {
            let ops = chunk.iter().cloned().map(RelationshipOp::Write).collect();
            self.apply(ops).await;
        }
    }

    async fn delete(&self, relationships: Vec<Relationship>) {
        self.apply(
            relationships
                .into_iter()
                .map(RelationshipOp::Delete)
                .collect(),
        )
        .await;
    }

    async fn apply(&self, ops: Vec<RelationshipOp>) {
        let batch = RelationshipBatch::new(ops).expect("a valid batch");
        self.rebac.write(&batch).await.expect("the batch applies");
    }

    async fn decide(&self, user: &SubjectId, level: Access, object: ObjectRef) -> Decision {
        let check = Check::new(self.tenant, user.clone(), level, object).expect("same tenant");
        self.rebac
            .check(&check)
            .await
            .expect("the check is answered")
    }

    /// The levels `user` holds on `object`, weakest first.
    async fn levels(&self, user: &SubjectId, object: ObjectRef) -> Vec<Access> {
        let mut held = Vec::new();
        for level in Access::ALL {
            if self.decide(user, level, object).await == Decision::Allowed {
                held.push(level);
            }
        }
        held
    }

    /// The raw answer to "may `user` read `object`?", errors included.
    async fn read(&self, user: &SubjectId, object: ObjectRef) -> Result<Decision, RebacError> {
        let check = Check::new(self.tenant, user.clone(), Access::Read, object).expect("tenant");
        self.rebac.check(&check).await
    }

    /// Whether `users[0]` reads a file `levels` folders below a new drive that `member` (a
    /// group or the organization) is a member of.
    async fn deep_read(
        &self,
        member: &ScopedSubject,
        levels: usize,
    ) -> Result<Decision, RebacError> {
        let file = self.deep_file(member, levels).await;
        self.read(&self.user(0), file).await
    }

    /// A file `levels` folders below a new drive that `member` is a member of.
    async fn deep_file(&self, member: &ScopedSubject, levels: usize) -> ObjectRef {
        let drive = self.drive();
        self.write(vec![
            Relationship::drive_role(drive, DriveRole::Member, member).expect("a drive member"),
        ])
        .await;
        self.chain(drive, levels).await.1
    }

    /// A file shared with 1,025 groups nobody is in: one past the per-check work limit.
    async fn crowded_file(&self) -> ObjectRef {
        let file = self.file();
        let grants = (0..=1024)
            .map(|_| {
                Relationship::grant(file, ShareRole::Viewer, &self.group().1).expect("a grant")
            })
            .collect();
        self.write(grants).await;
        file
    }

    async fn bulk(&self, user: &SubjectId, items: Vec<(ObjectRef, Access)>) -> Vec<Decision> {
        self.bulk_answer(user, items).await.expect("the bulk check")
    }

    /// The raw answer to a bulk check, errors included.
    async fn bulk_answer(
        &self,
        user: &SubjectId,
        items: Vec<(ObjectRef, Access)>,
    ) -> Result<Vec<Decision>, RebacError> {
        let bulk = BulkCheck::new(self.tenant, user.clone(), items).expect("a valid bulk check");
        self.rebac.check_bulk(&bulk).await
    }

    async fn lookup(&self, lookup: &Lookup, page: &LookupPage) -> ResourcePage {
        self.rebac
            .lookup_resources(lookup, page)
            .await
            .expect("the lookup is answered")
    }

    /// `drive` ← `levels` nested folders ← a file; the parent tuples are written. Returns the
    /// folders (outermost first) and the file.
    async fn chain(&self, top: ObjectRef, levels: usize) -> (Vec<ObjectRef>, ObjectRef) {
        let folders: Vec<ObjectRef> = (0..levels).map(|_| self.folder()).collect();
        let file = self.file();
        let mut parent = top;
        let mut tuples = Vec::new();
        for child in folders.iter().copied().chain([file]) {
            tuples.push(Relationship::parent(child, parent).expect("a parent"));
            parent = child;
        }
        self.write(tuples).await;
        (folders, file)
    }
}

/// A fresh evaluator and accounts like a Pyloros run's, `users[0]` in the organization.
fn fake_parts() -> (Arc<FakeRebac>, Accounts) {
    let users = [(); 4].map(|()| SubjectId::new(Uuid::now_v7().to_string()));
    let org = OrgId::new(Uuid::now_v7().to_string());
    let fake = Arc::new(FakeRebac::default());
    fake.add_org_member(&org, &users[0]);
    (fake, Accounts { users, org })
}

/// Runs one case, then deletes what it wrote, also when it panicked.
pub async fn run<F: Future<Output = ()>>(harness: &Harness, case: F) {
    let outcome = AssertUnwindSafe(case).catch_unwind().await;
    harness.cleanup().await;
    if let Err(panic) = outcome {
        resume_unwind(panic);
    }
}

/// Expands into one `#[tokio::test]` per contract case. `$harness` is an async expression
/// returning `Option<Harness>`; `None` skips the case (no backend configured).
#[macro_export]
macro_rules! rebac_contract_tests {
    ($harness:expr) => {
        $crate::rebac_contract_tests!(@cases $harness;
            a_folder_grant_reaches_nested_nodes,
            each_role_grants_its_level_and_every_weaker_one,
            a_sibling_folder_stays_private,
            an_unknown_user_holds_nothing,
            drive_organizers_manage_and_members_read,
            a_member_with_a_root_editor_grant_writes_until_it_is_removed,
            group_grants_reach_group_members,
            organization_grants_reach_its_members,
            bulk_checks_answer_in_input_order,
            a_bulk_check_of_a_hundred_items_is_answered,
            lookups_page_through_readable_objects_in_id_order,
            a_lookup_page_outside_one_to_a_thousand_is_rejected,
            writes_are_idempotent_and_deletes_revoke,
            a_batch_of_a_hundred_operations_is_applied,
            a_move_rewrites_the_parent_in_one_batch,
            the_hop_limit_is_undecided_not_a_denial,
            the_work_limit_is_undecided_not_a_denial,
            a_bulk_check_leaves_only_the_items_past_a_limit_undecided);
    };
    (@cases $harness:expr; $($case:ident),+) => {
        $(
            #[tokio::test]
            async fn $case() {
                let Some(harness) = $harness.await else { return };
                $crate::rebac_contract::run(
                    &harness,
                    $crate::rebac_contract::cases::$case(&harness),
                )
                .await;
            }
        )+
    };
}

/// The cases, in the order of [`rebac_contract_tests!`](crate::rebac_contract_tests).
pub mod cases {
    use super::*;

    pub async fn a_folder_grant_reaches_nested_nodes(h: &Harness) {
        let (folders, file) = h.chain(h.drive(), 3).await;
        let viewer = h.user(1);
        h.write(vec![grant(
            folders[1],
            ShareRole::Viewer,
            &h.scoped_user(1),
        )])
        .await;
        assert_eq!(h.levels(&viewer, file).await, [Access::Read]);
        assert_eq!(h.levels(&viewer, folders[2]).await, [Access::Read]);
        assert_eq!(h.levels(&viewer, folders[0]).await, NONE, "not upwards");
    }

    pub async fn each_role_grants_its_level_and_every_weaker_one(h: &Harness) {
        let (_, file) = h.chain(h.drive(), 1).await;
        let roles = [
            ShareRole::Viewer,
            ShareRole::Commenter,
            ShareRole::Editor,
            ShareRole::Owner,
        ];
        let grants = roles
            .iter()
            .enumerate()
            .map(|(i, role)| grant(file, *role, &h.scoped_user(i)))
            .collect();
        h.write(grants).await;
        for (i, role) in roles.iter().enumerate() {
            let expected: Vec<Access> = Access::ALL
                .into_iter()
                .filter(|level| role.access().allows(*level))
                .collect();
            assert_eq!(h.levels(&h.user(i), file).await, expected, "{role}");
        }
    }

    pub async fn a_sibling_folder_stays_private(h: &Harness) {
        let root = h.folder();
        let (shared, sibling) = (h.folder(), h.folder());
        let (inside, beside) = (h.file(), h.file());
        h.write(vec![
            parent(root, h.drive()),
            parent(shared, root),
            parent(sibling, root),
            parent(inside, shared),
            parent(beside, sibling),
            grant(shared, ShareRole::Editor, &h.scoped_user(1)),
        ])
        .await;
        let editor = h.user(1);
        assert_eq!(h.levels(&editor, inside).await, WRITE_AND_BELOW);
        assert_eq!(h.levels(&editor, beside).await, NONE);
        assert_eq!(h.levels(&editor, root).await, NONE);
    }

    pub async fn an_unknown_user_holds_nothing(h: &Harness) {
        let (_, file) = h.chain(h.drive(), 1).await;
        h.write(vec![grant(file, ShareRole::Owner, &h.scoped_user(0))])
            .await;
        let stranger = SubjectId::new(Uuid::now_v7().to_string());
        for level in Access::ALL {
            assert_eq!(h.decide(&stranger, level, file).await, Decision::Denied);
        }
    }

    /// Files and folders may sit directly under a drive (mixed parent types, design D-2.2).
    pub async fn drive_organizers_manage_and_members_read(h: &Harness) {
        let drive = h.drive();
        let (folders, nested) = h.chain(drive, 2).await;
        let top_file = h.file();
        h.write(vec![
            parent(top_file, drive),
            drive_role(drive, DriveRole::Organizer, &h.scoped_user(0)),
            drive_role(drive, DriveRole::Member, &h.scoped_user(1)),
        ])
        .await;
        for object in [drive, folders[0], nested, top_file] {
            assert_eq!(h.levels(&h.user(0), object).await, Access::ALL);
            assert_eq!(h.levels(&h.user(1), object).await, [Access::Read]);
            assert_eq!(h.levels(&h.user(2), object).await, NONE);
        }
    }

    /// A shared-drive member is `drive#member` plus an `editor` grant on the root folder, so
    /// phase-1 members keep `write` (design D-2.2, B2); demoting removes the root grant.
    pub async fn a_member_with_a_root_editor_grant_writes_until_it_is_removed(h: &Harness) {
        let drive = h.drive();
        let (folders, file) = h.chain(drive, 2).await;
        let member = h.scoped_user(1);
        let root_grant = grant(folders[0], ShareRole::Editor, &member);
        h.write(vec![
            drive_role(drive, DriveRole::Member, &member),
            root_grant.clone(),
        ])
        .await;
        assert_eq!(h.levels(&h.user(1), file).await, WRITE_AND_BELOW);
        assert_eq!(h.levels(&h.user(1), drive).await, [Access::Read]);
        h.delete(vec![root_grant]).await;
        assert_eq!(h.levels(&h.user(1), file).await, [Access::Read]);
    }

    pub async fn group_grants_reach_group_members(h: &Harness) {
        let drive = h.drive();
        let (folders, file) = h.chain(drive, 2).await;
        let (editors, editors_subject) = h.group();
        let (readers, readers_subject) = h.group();
        h.write(vec![
            Relationship::group_member(editors, &h.scoped_user(2)).expect("a member"),
            Relationship::group_member(readers, &h.scoped_user(3)).expect("a member"),
            grant(folders[1], ShareRole::Editor, &editors_subject),
            drive_role(drive, DriveRole::Member, &readers_subject),
        ])
        .await;
        assert_eq!(h.levels(&h.user(2), file).await, WRITE_AND_BELOW);
        assert_eq!(h.levels(&h.user(2), folders[0]).await, NONE);
        assert_eq!(h.levels(&h.user(3), file).await, [Access::Read]);
        assert_eq!(h.levels(&h.user(1), file).await, NONE);
    }

    pub async fn organization_grants_reach_its_members(h: &Harness) {
        let (folders, file) = h.chain(h.drive(), 2).await;
        h.write(vec![grant(folders[1], ShareRole::Viewer, &h.org())])
            .await;
        assert_eq!(h.levels(&h.user(0), file).await, [Access::Read]);
        assert_eq!(h.levels(&h.user(1), file).await, NONE);
        assert_eq!(h.levels(&h.user(0), folders[0]).await, NONE);
    }

    pub async fn bulk_checks_answer_in_input_order(h: &Harness) {
        let (folders, file) = h.chain(h.drive(), 1).await;
        let other = h.file();
        h.write(vec![
            parent(other, h.drive()),
            grant(folders[0], ShareRole::Commenter, &h.scoped_user(1)),
        ])
        .await;
        let items = vec![
            (file, Access::Read),
            (other, Access::Read),
            (file, Access::Write),
            (folders[0], Access::Comment),
        ];
        assert_eq!(
            h.bulk(&h.user(1), items).await,
            [
                Decision::Allowed,
                Decision::Denied,
                Decision::Denied,
                Decision::Allowed
            ]
        );
    }

    pub async fn a_bulk_check_of_a_hundred_items_is_answered(h: &Harness) {
        let (folders, file) = h.chain(h.drive(), 1).await;
        h.write(vec![grant(
            folders[0],
            ShareRole::Viewer,
            &h.scoped_user(1),
        )])
        .await;
        let items: Vec<(ObjectRef, Access)> = (0..MAX_BULK_CHECKS)
            .map(|i| match i % 3 {
                0 => (file, Access::Read),
                1 => (file, Access::Write),
                _ => (h.file(), Access::Read),
            })
            .collect();
        let expected: Vec<Decision> = (0..MAX_BULK_CHECKS)
            .map(|i| {
                if i % 3 == 0 {
                    Decision::Allowed
                } else {
                    Decision::Denied
                }
            })
            .collect();
        assert_eq!(h.bulk(&h.user(1), items).await, expected);
    }

    /// Other cases may grant the same user at the same time, so only this case's objects are
    /// compared; the order and page size hold for the whole answer.
    pub async fn lookups_page_through_readable_objects_in_id_order(h: &Harness) {
        let (folders, nested) = h.chain(h.drive(), 1).await;
        let (direct, hidden) = (h.file(), h.file());
        h.write(vec![
            parent(direct, folders[0]),
            parent(hidden, h.drive()),
            grant(folders[0], ShareRole::Viewer, &h.scoped_user(3)),
        ])
        .await;
        let mut expected = vec![nested, direct];
        expected.sort();
        let lookup = Lookup::new(h.tenant, h.user(3), ObjectType::File, Access::Read);

        let whole = h.lookup(&lookup, &LookupPage::first(MAX_LOOKUP_PAGE)).await;
        assert_eq!(mine(&whole.objects, &expected), expected);

        let mut found = Vec::new();
        let mut page = LookupPage::first(1);
        loop {
            let got = h.lookup(&lookup, &page).await;
            assert!(got.objects.len() <= 1, "a page holds at most its limit");
            found.extend(got.objects);
            match got.next {
                Some(after) => page = LookupPage::after(after, 1),
                None => break,
            }
        }
        assert!(
            found.windows(2).all(|w| w[0].id() < w[1].id()),
            "ascending ids"
        );
        assert_eq!(mine(&found, &expected), expected);
    }

    pub async fn a_lookup_page_outside_one_to_a_thousand_is_rejected(h: &Harness) {
        let lookup = Lookup::new(h.tenant, h.user(0), ObjectType::File, Access::Read);
        for limit in [0, MAX_LOOKUP_PAGE + 1] {
            let page = LookupPage { after: None, limit };
            assert!(
                matches!(
                    h.rebac.lookup_resources(&lookup, &page).await,
                    Err(RebacError::Rejected(_))
                ),
                "limit {limit}"
            );
        }
    }

    pub async fn writes_are_idempotent_and_deletes_revoke(h: &Harness) {
        let (_, file) = h.chain(h.drive(), 1).await;
        let viewer = grant(file, ShareRole::Viewer, &h.scoped_user(1));
        h.write(vec![viewer.clone()]).await;
        h.write(vec![viewer.clone()]).await;
        assert_eq!(h.levels(&h.user(1), file).await, [Access::Read]);
        h.delete(vec![viewer.clone()]).await;
        assert_eq!(h.levels(&h.user(1), file).await, NONE);
        h.delete(vec![viewer]).await;
    }

    pub async fn a_batch_of_a_hundred_operations_is_applied(h: &Harness) {
        let folder = h.folder();
        let files: Vec<ObjectRef> = (1..MAX_WRITE_OPS).map(|_| h.file()).collect();
        let mut tuples: Vec<Relationship> = files.iter().map(|f| parent(*f, folder)).collect();
        tuples.push(grant(folder, ShareRole::Viewer, &h.scoped_user(1)));
        assert_eq!(tuples.len(), MAX_WRITE_OPS);
        h.write(tuples).await;
        let items = files.iter().map(|f| (*f, Access::Read)).collect();
        let decisions = h.bulk(&h.user(1), items).await;
        assert!(decisions.iter().all(|d| *d == Decision::Allowed));
    }

    /// A move deletes the old `parent` tuple and writes the new one in one write (D-2.4).
    pub async fn a_move_rewrites_the_parent_in_one_batch(h: &Harness) {
        let (shared, private) = (h.folder(), h.folder());
        let file = h.file();
        h.write(vec![
            parent(file, shared),
            grant(shared, ShareRole::Viewer, &h.scoped_user(1)),
        ])
        .await;
        assert_eq!(h.levels(&h.user(1), file).await, [Access::Read]);
        h.apply(vec![
            RelationshipOp::Delete(parent(file, shared)),
            RelationshipOp::Write(parent(file, private)),
        ])
        .await;
        assert_eq!(h.levels(&h.user(1), file).await, NONE);
    }

    /// Pyloros follows at most 16 relationship hops and answers 503 past them. A group is one
    /// object more than the organization, whose membership is resolved on the drive itself:
    /// at the 14-level nesting cap the group path is exactly 16 hops (docs/pyloros.md).
    pub async fn the_hop_limit_is_undecided_not_a_denial(h: &Harness) {
        let member = h.user(0);
        let (group, group_subject) = h.group();
        h.write(vec![
            Relationship::group_member(group, &h.scoped_user(0)).expect("a member"),
        ])
        .await;
        assert_eq!(h.deep_read(&group_subject, 14).await, Ok(Decision::Allowed));
        assert!(
            h.undecided(&h.deep_read(&group_subject, 15).await),
            "group, 15"
        );
        assert_eq!(h.deep_read(&h.org(), 15).await, Ok(Decision::Allowed));
        assert!(h.undecided(&h.deep_read(&h.org(), 16).await), "org, 16");
        let (_, file) = h.chain(h.drive(), 16).await;
        h.write(vec![grant(file, ShareRole::Viewer, &h.scoped_user(0))])
            .await;
        assert_eq!(
            h.decide(&member, Access::Read, file).await,
            Decision::Allowed,
            "a direct grant decides at any depth"
        );
    }

    /// A check spends a work unit per rule and per relationship row it follows, at most 1,024;
    /// a node shared with more groups than that is undecided for a user in none of them.
    pub async fn the_work_limit_is_undecided_not_a_denial(h: &Harness) {
        let file = h.crowded_file().await;
        assert!(h.undecided(&h.read(&h.user(1), file).await));
    }

    /// `RebacAuthz`, listings, shared-with-me and the change feed ask through `check_bulk`
    /// (D-2.1), so the limits must hold there too: an item past a limit is undecided while its
    /// neighbours keep their decisions; a request the backend cannot answer as a whole is its
    /// limit error. Never a denial.
    pub async fn a_bulk_check_leaves_only_the_items_past_a_limit_undecided(h: &Harness) {
        let (group, group_subject) = h.group();
        h.write(vec![
            Relationship::group_member(group, &h.scoped_user(0)).expect("a member"),
        ])
        .await;
        let files = [
            h.deep_file(&group_subject, 14).await,
            h.deep_file(&group_subject, 15).await,
            h.deep_file(&h.org(), 15).await,
            h.crowded_file().await,
            h.file(),
        ];
        let items = files.iter().map(|f| (*f, Access::Read)).collect();
        match h.bulk_answer(&h.user(0), items).await {
            Ok(decisions) => assert_eq!(
                decisions,
                [
                    Decision::Allowed,
                    Decision::Undetermined,
                    Decision::Allowed,
                    Decision::Undetermined,
                    Decision::Denied,
                ]
            ),
            Err(e) => assert!((h.limit_error)(&e), "{e}"),
        }
    }

    const NONE: [Access; 0] = [];
    const WRITE_AND_BELOW: [Access; 3] = [Access::Read, Access::Comment, Access::Write];

    fn grant(object: ObjectRef, role: ShareRole, subject: &ScopedSubject) -> Relationship {
        Relationship::grant(object, role, subject).expect("a valid grant")
    }

    fn parent(child: ObjectRef, of: ObjectRef) -> Relationship {
        Relationship::parent(child, of).expect("a valid parent")
    }

    fn drive_role(drive: ObjectRef, role: DriveRole, subject: &ScopedSubject) -> Relationship {
        Relationship::drive_role(drive, role, subject).expect("a valid drive role")
    }

    /// The objects of `found` that are in `ours`, in `found`'s order.
    fn mine(found: &[ObjectRef], ours: &[ObjectRef]) -> Vec<ObjectRef> {
        found.iter().copied().filter(|o| ours.contains(o)).collect()
    }
}

/// Forwards to the port under test and remembers every relationship written.
#[derive(Debug)]
struct Recorder {
    inner: Arc<dyn RebacPort>,
    written: Mutex<Vec<Relationship>>,
}

impl Recorder {
    fn written(&self) -> std::sync::MutexGuard<'_, Vec<Relationship>> {
        self.written.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn record(&self, relationships: &[Relationship]) {
        let mut written = self.written();
        for r in relationships {
            if !written.contains(r) {
                written.push(r.clone());
            }
        }
    }
}

#[async_trait]
impl RebacPort for Recorder {
    async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
        self.inner.check(check).await
    }

    async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
        self.inner.check_bulk(checks).await
    }

    async fn lookup_resources(
        &self,
        lookup: &Lookup,
        page: &LookupPage,
    ) -> Result<ResourcePage, RebacError> {
        self.inner.lookup_resources(lookup, page).await
    }

    async fn write(&self, batch: &RelationshipBatch) -> Result<(), RebacError> {
        let written: Vec<Relationship> = batch
            .ops()
            .iter()
            .filter_map(|op| match op {
                RelationshipOp::Write(r) => Some(r.clone()),
                RelationshipOp::Delete(_) => None,
            })
            .collect();
        // Recorded first: a write whose outcome is unknown (a timeout) may still have landed.
        self.record(&written);
        self.inner.write(batch).await
    }
}

#[cfg(test)]
mod fake {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt as _;

    use super::{Harness, cases, fake_parts, run};

    crate::rebac_contract_tests!(async { Some(Harness::fake()) });

    #[tokio::test]
    async fn cleanup_deletes_what_a_case_wrote() {
        let (fake, accounts) = fake_parts();
        let harness = Harness::new(fake.clone(), accounts);
        run(
            &harness,
            cases::a_folder_grant_reaches_nested_nodes(&harness),
        )
        .await;
        assert_eq!(fake.relationships(), []);
    }

    #[tokio::test]
    async fn cleanup_runs_after_a_failed_case() {
        let (fake, accounts) = fake_parts();
        let harness = Harness::new(fake.clone(), accounts);
        let failing = async {
            harness.chain(harness.drive(), 1).await;
            panic!("the case fails after writing");
        };
        let outcome = AssertUnwindSafe(run(&harness, failing))
            .catch_unwind()
            .await;
        assert!(outcome.is_err(), "the panic is passed on");
        assert_eq!(fake.relationships(), []);
    }
}
