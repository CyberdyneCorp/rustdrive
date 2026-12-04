use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use rustdrive_domain::rebac::{MAX_HOPS, MAX_LOOKUP_PAGE};
use rustdrive_domain::{
    Access, BulkCheck, Check, Lookup, ObjectRef, ObjectType, OrgId, RelSubject, Relation,
    Relationship, RelationshipBatch, RelationshipOp, SubjectId,
};

use crate::ports::{Decision, LookupPage, RebacError, RebacPort, ResourcePage};

/// Work units one check may spend, as in Pyloros (`src/profile/rebac/check.rs`): one per rule
/// evaluated and one per relationship row followed.
const MAX_WORK: u32 = 1024;
/// Objects a lookup's walk may reach before Pyloros answers 503 (`lookup.rs`, `MAX_FOUND`).
pub const LOOKUP_MAX_REACHED: usize = 10_000;
/// Relationship rows a lookup's walk may read before Pyloros answers 503 (`MAX_EDGES`).
pub const LOOKUP_MAX_EDGES: usize = 20_000;

/// An in-memory evaluator of the design D-2.2 model (task 2.2).
///
/// It stores relationships and organization memberships and answers checks the way Pyloros
/// does: a permission holds through a direct relation or `via` another object's permission;
/// an organization's only permission is `member`, resolved on the object that names it;
/// following a `via` to another object costs one hop, and a check
/// that would need more than [`MAX_HOPS`] hops (or 1,024 work units, charged per rule and per
/// relationship row followed) is [`Decision::Undetermined`], never a denial. Only an explicit
/// allow grants access.
///
/// Lookups walk like Pyloros too: backwards from the objects the user holds a relation on, over
/// every object relationship (a drive reaches all its nodes through their `parent` tuples). A
/// walk past [`LOOKUP_MAX_REACHED`] objects, [`LOOKUP_MAX_EDGES`] rows or [`MAX_HOPS`] hops is
/// [`RebacError::Unavailable`], never a partial list.
#[derive(Debug, Default)]
pub struct FakeRebac {
    graph: Mutex<Graph>,
    calls: AtomicUsize,
    unavailable: AtomicBool,
}

#[derive(Debug, Default)]
struct Graph {
    relationships: BTreeSet<Relationship>,
    org_members: BTreeSet<(OrgId, SubjectId)>,
}

/// A permission of the model: one of the four access levels, or `member` (groups and
/// organizations).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Perm {
    Level(Access),
    Member,
}

/// One entry of a permission's definition.
#[derive(Debug, Clone, Copy)]
enum Rule {
    Relation(Relation),
    Via(Relation, Perm),
}

impl FakeRebac {
    /// Makes `user` a member of organization `org` (Pyloros knows memberships itself).
    pub fn add_org_member(&self, org: &OrgId, user: &SubjectId) {
        self.graph().org_members.insert((org.clone(), user.clone()));
    }

    /// Writes relationships directly, without counting a call (test setup).
    pub fn seed(&self, relationships: impl IntoIterator<Item = Relationship>) {
        self.graph().relationships.extend(relationships);
    }

    pub fn contains(&self, relationship: &Relationship) -> bool {
        self.graph().relationships.contains(relationship)
    }

    /// Every stored relationship.
    pub fn relationships(&self) -> Vec<Relationship> {
        self.graph().relationships.iter().cloned().collect()
    }

    /// Port calls so far (check, bulk check, lookup and write each count one).
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// While set, every call fails with [`RebacError::Unavailable`], as when Pyloros is down.
    pub fn set_unavailable(&self, down: bool) {
        self.unavailable.store(down, Ordering::SeqCst);
    }

    fn graph(&self) -> std::sync::MutexGuard<'_, Graph> {
        self.graph
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn enter(&self) -> Result<(), RebacError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.unavailable.load(Ordering::SeqCst) {
            Err(RebacError::Unavailable("fake Pyloros is down".into()))
        } else {
            Ok(())
        }
    }

    fn decide(&self, check: &Check) -> Decision {
        let graph = self.graph();
        let mut eval = Eval {
            graph: &graph,
            user: check.user(),
            work: 0,
        };
        eval.permission(check.object(), Perm::Level(check.permission()), 0)
            .into()
    }
}

/// The result of evaluating one permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Allow,
    Deny,
    /// A path hit the hop or work limit and nothing allowed.
    Limit,
}

impl Outcome {
    /// An allow on any path wins; otherwise a limit hit makes the answer undetermined.
    fn or(self, other: Outcome) -> Outcome {
        match (self, other) {
            (Outcome::Allow, _) | (_, Outcome::Allow) => Outcome::Allow,
            (Outcome::Limit, _) | (_, Outcome::Limit) => Outcome::Limit,
            _ => Outcome::Deny,
        }
    }
}

impl From<Outcome> for Decision {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Allow => Decision::Allowed,
            Outcome::Deny => Decision::Denied,
            Outcome::Limit => Decision::Undetermined,
        }
    }
}

struct Eval<'a> {
    graph: &'a Graph,
    user: &'a SubjectId,
    work: u32,
}

impl Eval<'_> {
    /// Charges one work unit; `false` once the budget is spent.
    fn spend(&mut self) -> bool {
        self.work += 1;
        self.work <= MAX_WORK
    }

    fn permission(&mut self, object: ObjectRef, perm: Perm, hops: u32) -> Outcome {
        let mut outcome = Outcome::Deny;
        for rule in rules(object.ty(), perm) {
            if !self.spend() {
                return outcome.or(Outcome::Limit);
            }
            outcome = outcome.or(self.rule(object, *rule, hops));
            if outcome == Outcome::Allow {
                break;
            }
        }
        outcome
    }

    fn rule(&mut self, object: ObjectRef, rule: Rule, hops: u32) -> Outcome {
        match rule {
            Rule::Relation(relation) => {
                let user = RelSubject::User(self.user.clone());
                let held = self.subjects(object, relation).any(|s| *s == user);
                if held { Outcome::Allow } else { Outcome::Deny }
            }
            Rule::Via(relation, perm) => self.via(object, relation, perm, hops),
        }
    }

    /// Follows `relation` to other objects, one hop and one work unit per row. Organization
    /// membership is resolved on `object` itself, as Pyloros does: no hop, no row charged.
    fn via(&mut self, object: ObjectRef, relation: Relation, perm: Perm, hops: u32) -> Outcome {
        let targets: Vec<RelSubject> = self.subjects(object, relation).cloned().collect();
        let mut outcome = Outcome::Deny;
        for target in targets {
            let step = match &target {
                RelSubject::Org(org) => self.org_member(org, perm),
                RelSubject::User(_) => Outcome::Deny,
                RelSubject::Object(_) if hops >= MAX_HOPS || !self.spend() => {
                    return outcome.or(Outcome::Limit);
                }
                RelSubject::Object(next) => self.permission(*next, perm, hops + 1),
            };
            outcome = outcome.or(step);
            if outcome == Outcome::Allow {
                break;
            }
        }
        outcome
    }

    fn org_member(&self, org: &OrgId, perm: Perm) -> Outcome {
        let member = perm == Perm::Member
            && self
                .graph
                .org_members
                .contains(&(org.clone(), self.user.clone()));
        if member {
            Outcome::Allow
        } else {
            Outcome::Deny
        }
    }

    fn subjects(&self, object: ObjectRef, relation: Relation) -> impl Iterator<Item = &RelSubject> {
        self.graph
            .relationships
            .iter()
            .filter(move |r| r.object() == object && r.relation() == relation)
            .map(Relationship::subject)
    }
}

/// The model's permission definitions (design D-2.2, `deploy/pyloros/rebac-model.json`).
fn rules(ty: ObjectType, perm: Perm) -> &'static [Rule] {
    use Relation as R;
    use Rule::{Relation as Rel, Via};
    const GROUP_MEMBER: &[Rule] = &[Rel(R::Member)];
    const DRIVE_ORGANIZER: &[Rule] = &[Rel(R::Organizer)];
    const DRIVE_READ: &[Rule] = &[
        Rel(R::Organizer),
        Rel(R::Member),
        Via(R::MemberGroup, Perm::Member),
        Via(R::Org, Perm::Member),
    ];
    const NODE_MANAGE: &[Rule] = &[Rel(R::Owner), Via(R::Parent, Perm::Level(Access::Manage))];
    const NODE_WRITE: &[Rule] = &[
        Rel(R::Owner),
        Rel(R::Editor),
        Via(R::EditorGroup, Perm::Member),
        Via(R::Parent, Perm::Level(Access::Write)),
    ];
    const NODE_COMMENT: &[Rule] = &[
        Rel(R::Owner),
        Rel(R::Editor),
        Rel(R::Commenter),
        Via(R::EditorGroup, Perm::Member),
        Via(R::Parent, Perm::Level(Access::Comment)),
    ];
    const NODE_READ: &[Rule] = &[
        Rel(R::Owner),
        Rel(R::Editor),
        Rel(R::Commenter),
        Rel(R::Viewer),
        Via(R::EditorGroup, Perm::Member),
        Via(R::ViewerGroup, Perm::Member),
        Via(R::ViewerOrg, Perm::Member),
        Via(R::Parent, Perm::Level(Access::Read)),
    ];
    match (ty, perm) {
        (ObjectType::Group, Perm::Member) => GROUP_MEMBER,
        (ObjectType::Drive, Perm::Level(Access::Read)) => DRIVE_READ,
        (ObjectType::Drive, Perm::Level(_)) => DRIVE_ORGANIZER,
        (ObjectType::Folder | ObjectType::File, Perm::Level(level)) => match level {
            Access::Manage => NODE_MANAGE,
            Access::Write => NODE_WRITE,
            Access::Comment => NODE_COMMENT,
            Access::Read => NODE_READ,
        },
        _ => &[],
    }
}

#[async_trait]
impl RebacPort for FakeRebac {
    async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
        self.enter()?;
        Ok(self.decide(check))
    }

    async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
        self.enter()?;
        Ok(checks.checks().map(|c| self.decide(&c)).collect())
    }

    async fn lookup_resources(
        &self,
        lookup: &Lookup,
        page: &LookupPage,
    ) -> Result<ResourcePage, RebacError> {
        if !(1..=MAX_LOOKUP_PAGE).contains(&page.limit) {
            return Err(RebacError::Rejected(
                "a lookup page holds 1 to 1,000 objects".into(),
            ));
        }
        self.enter()?;
        let candidates = self.candidates(lookup, page.after.as_deref())?;
        let limit = usize::try_from(page.limit).unwrap_or(usize::MAX);
        let mut objects = Vec::new();
        let mut rest = candidates.into_iter();
        for object in rest.by_ref() {
            let check = Check::new(
                lookup.tenant(),
                lookup.user().clone(),
                lookup.permission(),
                object,
            )
            .map_err(|e| RebacError::Rejected(e.to_string()))?;
            match self.decide(&check) {
                Decision::Allowed => objects.push(object),
                Decision::Denied => {}
                Decision::Undetermined => {
                    return Err(RebacError::Unavailable("lookup undetermined".into()));
                }
            }
            if objects.len() == limit {
                break;
            }
        }
        let more = rest.next().is_some();
        let next = (more && objects.len() == limit)
            .then(|| objects.last().map(|o| o.id().to_string()))
            .flatten();
        Ok(ResourcePage { objects, next })
    }

    async fn write(&self, batch: &RelationshipBatch) -> Result<(), RebacError> {
        self.enter()?;
        let mut graph = self.graph();
        for op in batch.ops() {
            match op {
                RelationshipOp::Write(r) => {
                    graph.relationships.insert(r.clone());
                }
                RelationshipOp::Delete(r) => {
                    graph.relationships.remove(r);
                }
            }
        }
        Ok(())
    }
}

impl FakeRebac {
    /// The objects of the lookup's type and tenant the walk reaches, after `after`, in id
    /// order.
    fn candidates(
        &self,
        lookup: &Lookup,
        after: Option<&str>,
    ) -> Result<Vec<ObjectRef>, RebacError> {
        let graph = self.graph();
        let reached = graph
            .reach(lookup.user())
            .ok_or_else(|| RebacError::Unavailable("the lookup exceeds the walk budget".into()))?;
        let mut found: Vec<ObjectRef> = reached
            .into_iter()
            .filter(|o| o.ty() == lookup.ty() && o.tenant() == lookup.tenant())
            .filter(|o| after.is_none_or(|after| o.id().to_string().as_str() > after))
            .collect();
        found.sort_by_key(|o| o.id().to_string());
        Ok(found)
    }
}

impl Graph {
    /// Whether `user` holds `subject` itself: it is the user, or an organization they belong to.
    fn is_or_includes(&self, subject: &RelSubject, user: &SubjectId) -> bool {
        match subject {
            RelSubject::User(u) => u == user,
            RelSubject::Org(org) => self.org_members.contains(&(org.clone(), user.clone())),
            RelSubject::Object(_) => false,
        }
    }

    /// Pyloros' lookup walk (`reach` in `lookup.rs`): every object reachable backwards from
    /// the user's own relationships over object relationships. `None` past the hop, object or
    /// row budget. Like Pyloros, the walk is not limited to one tenant: every tenant shares the
    /// Rustdrive client's graph.
    fn reach(&self, user: &SubjectId) -> Option<BTreeSet<ObjectRef>> {
        let mut reached: BTreeSet<ObjectRef> = self
            .relationships
            .iter()
            .filter(|r| self.is_or_includes(r.subject(), user))
            .map(Relationship::object)
            .collect();
        let mut frontier = reached.clone();
        let mut edges = LOOKUP_MAX_EDGES;
        for hop in 0..=MAX_HOPS {
            if reached.len() > LOOKUP_MAX_REACHED {
                return None;
            }
            if frontier.is_empty() {
                return Some(reached);
            }
            let sources = self.sources(&frontier);
            edges = edges.checked_sub(sources.len())?;
            frontier = sources
                .into_iter()
                .filter(|o| !reached.contains(o))
                .collect();
            if hop == MAX_HOPS && !frontier.is_empty() {
                return None;
            }
            reached.extend(frontier.iter().copied());
        }
        Some(reached)
    }

    /// The objects of the relationships whose subject is in `frontier`, one per row read.
    fn sources(&self, frontier: &BTreeSet<ObjectRef>) -> Vec<ObjectRef> {
        self.relationships
            .iter()
            .filter(|r| matches!(r.subject(), RelSubject::Object(o) if frontier.contains(o)))
            .map(Relationship::object)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::{
        DriveId, DriveRole, GroupId, NodeId, ScopedSubject, ShareRole, Subject, SubjectRecord,
        TenantId,
    };
    use uuid::Uuid;

    const T: TenantId = TenantId::from_uuid(Uuid::from_u128(0xA));

    fn user(name: &str) -> ScopedSubject {
        ScopedSubject::caller(T, SubjectId::new(name))
    }

    fn scoped(subject: Subject) -> ScopedSubject {
        ScopedSubject::resolve(T, Some(SubjectRecord { tenant: T, subject })).unwrap()
    }

    fn folder(n: u128) -> ObjectRef {
        ObjectRef::folder(T, NodeId::from_uuid(Uuid::from_u128(n)))
    }

    fn file(n: u128) -> ObjectRef {
        ObjectRef::file(T, NodeId::from_uuid(Uuid::from_u128(n)))
    }

    fn drive() -> ObjectRef {
        ObjectRef::drive(T, DriveId::from_uuid(Uuid::from_u128(0xD)))
    }

    fn parent(child: ObjectRef, of: ObjectRef) -> Relationship {
        Relationship::parent(child, of).unwrap()
    }

    fn grant(object: ObjectRef, role: ShareRole, who: &ScopedSubject) -> Relationship {
        Relationship::grant(object, role, who).unwrap()
    }

    async fn decide(rebac: &FakeRebac, who: &str, level: Access, object: ObjectRef) -> Decision {
        let check = Check::new(T, SubjectId::new(who), level, object).unwrap();
        rebac.check(&check).await.unwrap()
    }

    async fn levels(rebac: &FakeRebac, who: &str, object: ObjectRef) -> Vec<Access> {
        let mut held = Vec::new();
        for level in Access::ALL {
            if decide(rebac, who, level, object).await == Decision::Allowed {
                held.push(level);
            }
        }
        held
    }

    /// Drive D: root folder 1 → folder A (2) → folder B (3) → file F (4); sibling folder C (5)
    /// with file G (6) under the root.
    fn tree() -> FakeRebac {
        let rebac = FakeRebac::default();
        rebac.seed([
            parent(folder(1), drive()),
            parent(folder(2), folder(1)),
            parent(folder(3), folder(2)),
            parent(file(4), folder(3)),
            parent(folder(5), folder(1)),
            parent(file(6), folder(5)),
        ]);
        rebac
    }

    #[tokio::test]
    async fn a_folder_grant_reaches_nested_files() {
        let rebac = tree();
        rebac.seed([grant(folder(2), ShareRole::Viewer, &user("u"))]);
        assert_eq!(levels(&rebac, "u", file(4)).await, [Access::Read]);
        assert_eq!(levels(&rebac, "u", folder(3)).await, [Access::Read]);
    }

    #[tokio::test]
    async fn each_role_grants_its_level_and_every_weaker_one() {
        let rebac = tree();
        for (who, role) in [
            ("viewer", ShareRole::Viewer),
            ("commenter", ShareRole::Commenter),
            ("editor", ShareRole::Editor),
            ("owner", ShareRole::Owner),
        ] {
            rebac.seed([grant(file(4), role, &user(who))]);
            let held = levels(&rebac, who, file(4)).await;
            let expected: Vec<Access> = Access::ALL
                .into_iter()
                .filter(|a| role.access().allows(*a))
                .collect();
            assert_eq!(held, expected, "{role}");
        }
    }

    #[tokio::test]
    async fn a_sibling_folder_stays_private() {
        let rebac = tree();
        rebac.seed([grant(folder(2), ShareRole::Editor, &user("u"))]);
        assert_eq!(
            decide(&rebac, "u", Access::Read, file(6)).await,
            Decision::Denied
        );
        assert_eq!(
            decide(&rebac, "u", Access::Read, folder(1)).await,
            Decision::Denied
        );
        assert_eq!(
            levels(&rebac, "stranger", file(4)).await,
            Vec::<Access>::new()
        );
    }

    #[tokio::test]
    async fn drive_organizers_manage_and_members_read_through_mixed_parents() {
        let rebac = tree();
        // A file directly under the drive next to the folder tree.
        rebac.seed([
            parent(file(7), drive()),
            Relationship::drive_role(drive(), DriveRole::Organizer, &user("olga")).unwrap(),
            Relationship::drive_role(drive(), DriveRole::Member, &user("mia")).unwrap(),
        ]);
        for object in [file(4), file(7), folder(5)] {
            assert_eq!(levels(&rebac, "olga", object).await, Access::ALL);
            assert_eq!(levels(&rebac, "mia", object).await, [Access::Read]);
        }
    }

    #[tokio::test]
    async fn groups_and_organizations_grant_through_membership() {
        let rebac = tree();
        let g = GroupId::from_uuid(Uuid::from_u128(0x6));
        let group = scoped(Subject::Group(g));
        let acme = OrgId::new("acme");
        let org = scoped(Subject::Org(acme.clone()));
        rebac.seed([
            Relationship::group_member(ObjectRef::group(T, g), &user("gus")).unwrap(),
            grant(folder(2), ShareRole::Editor, &group),
            grant(folder(5), ShareRole::Viewer, &org),
        ]);
        rebac.add_org_member(&acme, &SubjectId::new("oscar"));

        assert_eq!(
            levels(&rebac, "gus", file(4)).await,
            [Access::Read, Access::Comment, Access::Write]
        );
        assert_eq!(levels(&rebac, "oscar", file(6)).await, [Access::Read]);
        assert_eq!(levels(&rebac, "oscar", file(4)).await, Vec::<Access>::new());
    }

    /// Organization membership is resolved on the drive, so the organization path ends one
    /// folder deeper than a group's (docs/pyloros.md): a file below 15 folders is 16 hops from
    /// the drive and decides; one level deeper is undetermined.
    #[tokio::test]
    async fn the_hop_limit_is_undetermined_not_a_denial() {
        let rebac = FakeRebac::default();
        let acme = OrgId::new("acme");
        let org = scoped(Subject::Org(acme.clone()));
        rebac.add_org_member(&acme, &SubjectId::new("oscar"));
        rebac.seed([
            Relationship::drive_role(drive(), DriveRole::Member, &org).unwrap(),
            parent(folder(100), drive()),
        ]);
        for depth in 1..=15 {
            rebac.seed([parent(folder(100 + depth), folder(99 + depth))]);
        }
        rebac.seed([parent(file(1), folder(114)), parent(file(2), folder(115))]);

        assert_eq!(
            decide(&rebac, "oscar", Access::Read, file(1)).await,
            Decision::Allowed
        );
        assert_eq!(
            decide(&rebac, "oscar", Access::Read, file(2)).await,
            Decision::Undetermined
        );
        assert_eq!(
            decide(&rebac, "stranger", Access::Read, file(2)).await,
            Decision::Undetermined,
            "a path cut by the limit is never a denial"
        );
        // A grant within reach still allows.
        rebac.seed([grant(file(2), ShareRole::Viewer, &user("oscar"))]);
        assert_eq!(
            decide(&rebac, "oscar", Access::Read, file(2)).await,
            Decision::Allowed
        );
    }

    #[tokio::test]
    async fn bulk_checks_answer_in_input_order() {
        let rebac = tree();
        rebac.seed([grant(folder(2), ShareRole::Viewer, &user("u"))]);
        let items = vec![
            (file(4), Access::Read),
            (file(6), Access::Read),
            (file(4), Access::Write),
        ];
        let bulk = BulkCheck::new(T, SubjectId::new("u"), items).unwrap();
        assert_eq!(
            rebac.check_bulk(&bulk).await.unwrap(),
            [Decision::Allowed, Decision::Denied, Decision::Denied]
        );
    }

    #[tokio::test]
    async fn lookups_page_through_readable_objects_in_id_order() {
        let rebac = tree();
        rebac.seed([
            grant(file(4), ShareRole::Viewer, &user("u")),
            grant(file(6), ShareRole::Viewer, &user("u")),
            parent(file(8), folder(5)),
        ]);
        let lookup = Lookup::new(T, SubjectId::new("u"), ObjectType::File, Access::Read);
        let mut page = LookupPage::first(1);
        let mut found = Vec::new();
        loop {
            let got = rebac.lookup_resources(&lookup, &page).await.unwrap();
            assert!(got.objects.len() <= 1);
            found.extend(got.objects);
            match got.next {
                Some(after) => page = LookupPage::after(after, 1),
                None => break,
            }
        }
        assert_eq!(found, [file(4), file(6)]);
    }

    /// Pyloros answers 503 instead of a partial list once the walk reaches more than 10,000
    /// objects: a viewer of a folder with 10,001 files cannot list files, though each check
    /// still decides.
    #[tokio::test]
    async fn a_lookup_past_the_walk_budget_is_unavailable_not_partial() {
        let rebac = FakeRebac::default();
        let files = (0..=LOOKUP_MAX_REACHED as u128).map(|n| parent(file(1000 + n), folder(1)));
        rebac.seed(files);
        rebac.seed([grant(folder(1), ShareRole::Viewer, &user("u"))]);
        let lookup = Lookup::new(T, SubjectId::new("u"), ObjectType::File, Access::Read);
        assert!(matches!(
            rebac
                .lookup_resources(&lookup, &LookupPage::first(10))
                .await,
            Err(RebacError::Unavailable(_))
        ));
        assert_eq!(
            decide(&rebac, "u", Access::Read, file(1000)).await,
            Decision::Allowed
        );
    }

    /// Following a relationship row costs a work unit, as in Pyloros: a node shared with more
    /// groups than the budget allows is undetermined, never denied.
    #[tokio::test]
    async fn relationship_rows_count_against_the_work_budget() {
        let rebac = FakeRebac::default();
        let groups = (0..=u128::from(MAX_WORK)).map(|n| {
            let group = scoped(Subject::Group(GroupId::from_uuid(Uuid::from_u128(n))));
            grant(file(1), ShareRole::Viewer, &group)
        });
        rebac.seed(groups);
        assert_eq!(
            decide(&rebac, "stranger", Access::Read, file(1)).await,
            Decision::Undetermined
        );
    }

    /// Pyloros resolves organization membership without following rows, so organization
    /// grants cost no work units and the check still decides.
    #[tokio::test]
    async fn organization_grants_cost_no_rows() {
        let rebac = FakeRebac::default();
        let orgs = (0..=MAX_WORK).map(|n| {
            let org = scoped(Subject::Org(OrgId::new(format!("org-{n}"))));
            grant(file(1), ShareRole::Viewer, &org)
        });
        rebac.seed(orgs);
        assert_eq!(
            decide(&rebac, "stranger", Access::Read, file(1)).await,
            Decision::Denied
        );
    }

    #[tokio::test]
    async fn writes_apply_atomically_and_deletes_revoke() {
        let rebac = tree();
        let g = grant(file(4), ShareRole::Viewer, &user("u"));
        let write = RelationshipBatch::new(vec![RelationshipOp::Write(g.clone())]).unwrap();
        rebac.write(&write).await.unwrap();
        assert_eq!(
            decide(&rebac, "u", Access::Read, file(4)).await,
            Decision::Allowed
        );
        let delete = RelationshipBatch::new(vec![RelationshipOp::Delete(g)]).unwrap();
        rebac.write(&delete).await.unwrap();
        assert_eq!(
            decide(&rebac, "u", Access::Read, file(4)).await,
            Decision::Denied
        );
    }

    #[tokio::test]
    async fn a_down_service_fails_every_call() {
        let rebac = tree();
        rebac.set_unavailable(true);
        let check = Check::new(T, SubjectId::new("u"), Access::Read, file(4)).unwrap();
        assert!(matches!(
            rebac.check(&check).await,
            Err(RebacError::Unavailable(_))
        ));
        assert_eq!(rebac.calls(), 1);
    }
}
