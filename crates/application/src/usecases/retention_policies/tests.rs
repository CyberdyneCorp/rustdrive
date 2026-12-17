//! The policy use cases over the fakes.

use std::time::Duration;

use rustdrive_domain::retention::TrashPeriod::{Days, Forever};
use rustdrive_domain::retention::{PolicyRules, PolicyScope, RuleSource};
use rustdrive_domain::{DriveRole, EventKind, HoldTarget, NodeId, Scope, SubjectId};

use super::*;
use crate::confirmations::Confirmations;
use crate::error::ErrorCode;
use crate::fakes::FakeWorld;
use crate::jobs::SingletonTask;
use crate::ports::{Clock, DueContent};
use crate::retention::testing::{Held, place_hold, put_policy, rules};
use crate::usecases::tree::{
    CreateFolder, TrashPurge, UpdateNode, create_folder, trash_node, update_node,
};
use crate::usecases::upload::target_from;
use crate::usecases::upload::testing::{provision_keys, upload_bytes, upload_to};

const DAY: Duration = Duration::from_hours(24);
const HOUR: Duration = Duration::from_hours(1);

fn trash(period: TrashPeriod) -> PolicyRules {
    rules(Some(period), None, None)
}

struct Env {
    world: FakeWorld,
    admin: RequestContext,
    root: NodeId,
}

async fn env() -> Env {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    world.join("alice").await;
    let (_, root) = world.personal_drive("alice").await;
    let admin = world.admin_ctx("root");
    Env {
        world,
        admin,
        root: root.id,
    }
}

impl Env {
    async fn folder(&self, parent: NodeId, name: &str) -> NodeId {
        let cmd = CreateFolder {
            parent,
            name: name.into(),
        };
        let ctx = self.world.ctx("alice");
        let created = create_folder(&self.world.services, &ctx, cmd).await;
        created.unwrap().id
    }

    async fn trash(&self, node: NodeId) {
        let ctx = self.world.ctx("alice");
        trash_node(&self.world.services, &ctx, node).await.unwrap();
    }

    async fn exists(&self, node: NodeId) -> bool {
        self.world.uow.state().await.tree.nodes.contains_key(&node)
    }

    async fn preview(&self, scope: PolicyScope, rules: PolicyRules) -> PolicyPreview {
        let confirmations = Confirmations::default();
        let services = &self.world.services;
        let preview = preview_policy(services, &confirmations, &self.admin, scope, rules).await;
        preview.unwrap()
    }

    async fn token(&self, scope: PolicyScope, rules: PolicyRules) -> String {
        self.preview(scope, rules).await.token.unwrap().token
    }

    async fn set(
        &self,
        scope: PolicyScope,
        rules: PolicyRules,
        confirmation: Option<&str>,
    ) -> Result<PolicyView, AppError> {
        let change = SetPolicy {
            scope,
            rules,
            confirmation,
        };
        set_policy(&self.world.services, &self.admin, change).await
    }

    /// Previews and confirms a shortening.
    async fn confirm(&self, scope: PolicyScope, rules: PolicyRules) -> PolicyView {
        let token = self.token(scope, rules).await;
        self.set(scope, rules, Some(&token)).await.unwrap()
    }

    async fn get(&self, scope: PolicyScope) -> PolicyView {
        get_policy(&self.world.services, &self.admin, scope)
            .await
            .unwrap()
    }

    async fn purge(&self) {
        let (uow, clock) = (self.world.uow.clone(), self.world.clock.clone());
        let purge = TrashPurge::new(uow, clock, self.world.services.settings.trash_retention);
        purge.tick(&mut Held::always()).await.unwrap();
    }

    async fn changes(&self) -> Vec<rustdrive_domain::Event> {
        let kind = EventKind::RetentionPolicyChanged;
        self.world.uow.events_of(kind).await
    }
}

fn code<T>(result: Result<T, AppError>) -> ErrorCode {
    result.err().expect("an error").code()
}

/// Spec "Shorter trash period": 30 to 7 days purges nothing before the delay of 72 hours.
#[tokio::test]
async fn a_shortening_purges_nothing_before_its_delay() {
    let env = env().await;
    let (old, young) = (
        env.folder(env.root, "old").await,
        env.folder(env.root, "young").await,
    );
    env.set(PolicyScope::Tenant, trash(Days(30)), None)
        .await
        .unwrap();
    env.trash(old).await;
    env.world.clock.advance(10 * DAY);
    env.trash(young).await;

    let view = env.confirm(PolicyScope::Tenant, trash(Days(7))).await;

    let pending = view.policy.pending.unwrap();
    assert_eq!(pending.effective_at, env.world.clock.now() + 72 * HOUR);
    assert_eq!(view.effective.trash.value, Days(30), "the old rules");
    env.purge().await;
    env.world
        .clock
        .advance(71 * HOUR + Duration::from_secs(3599));
    env.purge().await;
    assert!(env.exists(old).await, "13 days old, before the delay ends");

    env.world.clock.advance(Duration::from_secs(1));
    env.purge().await;
    assert!(!env.exists(old).await, "the new rules apply");
    assert!(env.exists(young).await, "3 days old");
    let view = env.get(PolicyScope::Tenant).await;
    assert_eq!(view.effective.trash.value, Days(7));
    assert_eq!(view.policy.pending, None);
}

#[tokio::test]
async fn a_shortening_needs_the_token_of_its_own_preview() {
    let env = env().await;
    let folder = PolicyScope::Folder(env.folder(env.root, "f").await);
    let (tenant, week) = (PolicyScope::Tenant, trash(Days(7)));
    assert_eq!(
        code(env.set(tenant, week, None).await),
        ErrorCode::ConfirmationInvalid
    );
    let token = env.token(tenant, week).await;
    let other_rules = trash(Days(8));
    let other_scope = env.token(folder, week).await;
    for (scope, rules, token) in [
        (tenant, other_rules, token.as_str()),
        (folder, week, token.as_str()),
        (tenant, week, other_scope.as_str()),
        (tenant, week, "nonsense"),
    ] {
        let refused = env.set(scope, rules, Some(token)).await;
        assert_eq!(code(refused), ErrorCode::ConfirmationInvalid);
    }
    let mut eve = env.world.admin_ctx("eve");
    let change = SetPolicy {
        scope: tenant,
        rules: week,
        confirmation: Some(&token),
    };
    let refused = set_policy(&env.world.services, &eve, change).await;
    assert_eq!(code(refused), ErrorCode::ConfirmationInvalid, "not hers");
    eve.tenant = env.world.other_tenant();
    let refused = set_policy(&env.world.services, &eve, change).await;
    assert_eq!(code(refused), ErrorCode::ConfirmationInvalid);
    assert_eq!(env.changes().await.len(), 0, "nothing was stored");
    assert_eq!(env.get(tenant).await.policy.pending, None);

    env.set(tenant, week, Some(&token)).await.unwrap();
    let again = env.set(tenant, week, Some(&token)).await;
    assert_eq!(code(again), ErrorCode::ConfirmationInvalid, "used");
}

/// The figures are of the state they were counted in: another policy's change, or a waiting
/// change coming into force, makes the token void.
#[tokio::test]
async fn a_token_is_void_once_a_policy_changed() {
    let env = env().await;
    let folder = PolicyScope::Folder(env.folder(env.root, "f").await);
    let (tenant, week) = (PolicyScope::Tenant, trash(Days(7)));
    let stale = env.token(tenant, week).await;
    env.set(folder, trash(Days(90)), None).await.unwrap();
    let refused = env.set(tenant, week, Some(&stale)).await;
    assert_eq!(code(refused), ErrorCode::ConfirmationInvalid);

    env.confirm(folder, trash(Days(60))).await;
    env.world.clock.advance(71 * HOUR + Duration::from_mins(59));
    let stale = env.token(tenant, week).await;
    env.world.clock.advance(Duration::from_mins(1));
    let refused = env.set(tenant, week, Some(&stale)).await;
    assert_eq!(code(refused), ErrorCode::ConfirmationInvalid);

    let expired = env.token(tenant, week).await;
    env.world.clock.advance(Confirmations::DEFAULT_TTL);
    let refused = env.set(tenant, week, Some(&expired)).await;
    assert_eq!(code(refused), ErrorCode::ConfirmationInvalid);
}

#[tokio::test]
async fn a_lengthening_applies_at_once_and_replaces_a_waiting_change() {
    let env = env().await;
    let item = env.folder(env.root, "item").await;
    env.trash(item).await;
    env.confirm(PolicyScope::Tenant, trash(Days(7))).await;
    let view = env
        .set(PolicyScope::Tenant, trash(Forever), None)
        .await
        .unwrap();
    assert_eq!(view.policy.pending, None, "replaced");
    assert_eq!(view.effective.trash.value, Forever);
    env.world.clock.advance(1000 * DAY);
    env.purge().await;
    assert!(env.exists(item).await);
    let changes = env.changes().await;
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[1].payload["replaced"], 1);
    assert_eq!(changes[1].payload["revision"], 2);
}

#[tokio::test]
async fn a_waiting_change_can_be_cancelled() {
    let env = env().await;
    let tenant = PolicyScope::Tenant;
    let cancel = || cancel_policy(&env.world.services, &env.admin, tenant);
    assert_eq!(code(cancel().await), ErrorCode::NotFound);
    env.confirm(tenant, trash(Days(7))).await;
    let cancelled = cancel().await.unwrap();
    assert_eq!(cancelled.rules, trash(Days(7)));
    assert_eq!(code(cancel().await), ErrorCode::NotFound, "once");
    env.world.clock.advance(100 * DAY);
    let view = env.get(tenant).await;
    assert_eq!(view.effective.trash.value, Days(30));
    assert_eq!(view.effective.trash.source, RuleSource::Installation);
    let changes = env.changes().await;
    assert_eq!(changes[1].payload["change"], "cancelled");
    assert_eq!(changes[1].payload["rules"]["old"]["trashDays"], 7);
}

#[tokio::test]
async fn every_change_is_audited_with_the_old_and_new_rules() {
    let env = env().await;
    let folder = env.folder(env.root, "f").await;
    let scope = PolicyScope::Folder(folder);
    env.set(scope, trash(Days(60)), None).await.unwrap();
    env.set(scope, trash(Days(60)), None).await.unwrap();
    env.confirm(scope, rules(None, Some(5), None)).await;
    let changes = env.changes().await;
    assert_eq!(changes.len(), 2, "the same rules again change nothing");
    for event in &changes {
        assert!(event.audited);
        assert_eq!(event.actor, Some(SubjectId::new("root")));
        assert_eq!(event.payload["change"], "set");
        assert_eq!(event.payload["scope"], folder.to_string());
    }
    let last = &changes[1].payload["rules"];
    assert_eq!(last["old"]["trashDays"], 60);
    assert_eq!(last["new"]["trashDays"], serde_json::Value::Null);
    assert_eq!(last["new"]["versionKeepLast"], 5);
    assert_eq!(changes[1].payload["effectiveAt"], "2026-12-07T12:00:00Z");
}

/// Removing a folder's rule lengthens the folder and shortens a policy below it, and a waiting
/// change of the tenant counts as if it had come.
#[tokio::test]
async fn a_change_that_shortens_elsewhere_or_later_needs_confirmation() {
    let env = env().await;
    let outer = env.folder(env.root, "outer").await;
    let inner = env.folder(outer, "inner").await;
    let (outer, inner) = (PolicyScope::Folder(outer), PolicyScope::Folder(inner));
    let tenant = env.world.tenant();
    put_policy(&env.world, tenant, outer, rules(None, None, Some(30))).await;
    put_policy(&env.world, tenant, inner, rules(None, Some(5), None)).await;
    let none = PolicyRules::default();
    assert!(env.preview(outer, none).await.shortens);

    let env = self::env().await;
    let folder = PolicyScope::Folder(env.folder(env.root, "f").await);
    env.set(PolicyScope::Tenant, trash(Days(30)), None)
        .await
        .unwrap();
    put_policy(&env.world, env.world.tenant(), folder, trash(Days(20))).await;
    assert!(!env.preview(folder, none).await.shortens, "20 to 30 days");
    env.confirm(PolicyScope::Tenant, trash(Days(3))).await;
    assert!(
        env.preview(folder, none).await.shortens,
        "20 days, then the tenant's 3 when they come"
    );
}

#[tokio::test]
async fn the_effective_values_name_their_source() {
    let env = env().await;
    let outer = env.folder(env.root, "outer").await;
    let inner = env.folder(outer, "inner").await;
    let (outer_scope, inner_scope) = (PolicyScope::Folder(outer), PolicyScope::Folder(inner));
    env.set(outer_scope, trash(Days(365)), None).await.unwrap();
    env.confirm(PolicyScope::Tenant, rules(None, Some(9), None))
        .await;
    env.world.clock.advance(72 * HOUR);

    let view = env.get(inner_scope).await;
    assert_eq!(view.policy.in_force, None);
    let policy = RuleSource::Policy;
    assert_eq!(
        (view.effective.trash.value, view.effective.trash.source),
        (Days(365), policy(outer_scope))
    );
    let last = view.effective.version_keep_last.unwrap();
    assert_eq!((last.value, last.source), (9, policy(PolicyScope::Tenant)));
    assert_eq!(view.effective.version_keep_days, None);

    let listed = list_policies(&env.world.services, &env.admin)
        .await
        .unwrap();
    let scopes: Vec<PolicyScope> = listed.iter().map(|v| v.policy.scope).collect();
    assert_eq!(scopes, [PolicyScope::Tenant, outer_scope]);
}

/// What the preview counts is what the jobs would delete, except that a hold does not show.
#[tokio::test]
async fn a_preview_counts_what_would_be_due_and_stores_nothing() {
    let env = env().await;
    let (world, alice) = (&env.world, env.world.ctx("alice"));
    let inside = env.folder(env.root, "inside").await;
    let doc = upload_bytes(world, &alice, inside, "doc", b"12345").await;
    let gone = upload_bytes(world, &alice, inside, "gone", b"123").await;
    upload_bytes(world, &alice, env.root, "outside", b"1").await;
    env.trash(gone.node.id).await;
    for data in [b"1234".as_slice(), b"123456"] {
        world.clock.advance(5 * DAY);
        let target = target_from(None, None, Some(doc.node.id)).unwrap();
        upload_to(world, &alice, target, data).await;
    }
    place_hold(world, &[HoldTarget::Folder(inside)]).await;

    let new = rules(Some(Days(7)), Some(1), None);
    let expected = DueContent {
        trashed_items: 1,
        trashed_bytes: 3,
        versions: 2,
        version_bytes: 9,
    };
    let scope = PolicyScope::Folder(inside);
    let preview = env.preview(scope, new).await;
    assert_eq!(preview.due, expected);
    assert_eq!(preview.effective_at, world.clock.now() + 72 * HOUR);
    assert_eq!(env.preview(PolicyScope::Tenant, new).await.due, expected);
    let elsewhere = PolicyScope::Folder(env.folder(env.root, "elsewhere").await);
    assert_eq!(env.preview(elsewhere, new).await.due, DueContent::default());

    let longer = env.preview(scope, trash(Days(90))).await;
    assert!(!longer.shortens && longer.token.is_none());
    assert_eq!(longer.effective_at, world.clock.now());
    assert_eq!(env.get(scope).await.policy.in_force, None);
    assert_eq!(env.changes().await.len(), 0);
}

/// Spec "Policy administration": 403 and a recorded denial, also for a drive's organizer.
#[tokio::test]
async fn callers_without_the_permission_are_refused() {
    let env = env().await;
    let (drive, root) = env.world.shared_drive("Team", "bob").await;
    env.world
        .add_member(drive.id, "bob", DriveRole::Organizer)
        .await;
    let mut bob = env.world.ctx("bob");
    bob.scopes = Scope::ALL.into_iter().collect();
    let (s, scope) = (&env.world.services, PolicyScope::Folder(root.id));
    let change = SetPolicy {
        scope,
        rules: trash(Days(365)),
        confirmation: None,
    };
    let confirmations = Confirmations::default();
    for refused in [
        code(list_policies(s, &bob).await),
        code(get_policy(s, &bob, scope).await),
        code(preview_policy(s, &confirmations, &bob, scope, change.rules).await),
        code(set_policy(s, &bob, change).await),
        code(cancel_policy(s, &bob, scope).await),
    ] {
        assert_eq!(refused, ErrorCode::Forbidden);
    }
    let denials = env.world.uow.events_of(EventKind::AuthzDenied).await;
    let operations: Vec<_> = denials.iter().map(|e| &e.payload["operation"]).collect();
    assert_eq!(
        operations,
        [
            "retention.policies.list",
            "retention.policies.get",
            "retention.policies.preview",
            "retention.policies.set",
            "retention.policies.cancel"
        ]
    );
    assert_eq!(env.changes().await.len(), 0);
}

#[tokio::test]
async fn a_scope_is_a_folder_of_the_tenant_and_rules_have_bounds() {
    let env = env().await;
    let mut stranger = env.world.admin_ctx("eve");
    stranger.tenant = env.world.other_tenant();
    let change = |scope, rules| SetPolicy {
        scope,
        rules,
        confirmation: None,
    };
    let s = &env.world.services;
    let foreign = change(PolicyScope::Folder(env.root), trash(Forever));
    let refused = set_policy(s, &stranger, foreign).await;
    assert_eq!(code(refused), ErrorCode::NotFound);
    let refused = get_policy(s, &stranger, foreign.scope).await;
    assert_eq!(code(refused), ErrorCode::NotFound);

    let alice = env.world.ctx("alice");
    let file = upload_bytes(&env.world, &alice, env.root, "a", b"1").await;
    let on_file = change(PolicyScope::Folder(file.node.id), trash(Forever));
    let refused = set_policy(s, &env.admin, on_file).await;
    assert_eq!(code(refused), ErrorCode::InvalidRequest);
    let too_long = change(PolicyScope::Tenant, trash(Days(3651)));
    assert!(set_policy(s, &env.admin, too_long).await.is_err());
    assert_eq!(env.changes().await.len(), 0);
}

/// A moved folder takes its policy along; what it inherits changes with its place.
#[tokio::test]
async fn a_policy_moves_with_its_folder() {
    let env = env().await;
    let (a, b) = (
        env.folder(env.root, "a").await,
        env.folder(env.root, "b").await,
    );
    let moved = env.folder(a, "moved").await;
    let scope = PolicyScope::Folder(moved);
    let tenant = env.world.tenant();
    put_policy(&env.world, tenant, scope, rules(None, Some(3), None)).await;
    put_policy(&env.world, tenant, PolicyScope::Folder(b), trash(Forever)).await;
    let to_b = UpdateNode {
        parent: Some(b),
        ..UpdateNode::new(moved)
    };
    let alice = env.world.ctx("alice");
    update_node(&env.world.services, &alice, to_b, |_| Ok(()))
        .await
        .unwrap();
    let effective = env.get(scope).await.effective;
    assert_eq!(effective.trash.value, Forever);
    assert_eq!(effective.version_keep_last.unwrap().value, 3);
}
