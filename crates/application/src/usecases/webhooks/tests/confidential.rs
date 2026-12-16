//! Retention decisions never reach a webhook (retention R6, task 4.2), whoever owns the
//! subscription.

use std::collections::BTreeSet;

use rustdrive_domain::retention::{PolicyRules, PolicyScope};
use rustdrive_domain::{EventKind, Permission, Role, WebhookFilter};

use super::Env;
use crate::ports::RoleGrant;
use crate::usecases::legal_holds::{
    HoldOn, LiftHold, PlaceHold, add_targets, lift_hold, place_hold,
};
use crate::usecases::retention_policies::{SetPolicy, set_policy};
use crate::usecases::tree::{UpdateNode, delete_node, update_node};

#[tokio::test]
async fn holds_policies_and_refusals_are_delivered_to_nobody() {
    let env = Env::new().await;
    let grant = RoleGrant {
        roles: BTreeSet::from([Role::Admin]),
        permissions: Permission::ALL.into_iter().collect(),
    };
    env.roles.set_grant(env.world.tenant(), "alice", grant);
    let (sub, _) = env.subscribe("alice", WebhookFilter::default()).await;
    let folder = env.folder(&env.alice, &env.root, "held").await;
    let inner = env.folder(&env.alice, &folder, "inner").await;
    env.dispatch().await;
    let before = env.deliveries(&sub).await.len();

    let (s, counsel) = (&env.world.services, env.world.admin_ctx("counsel"));
    let place = PlaceHold {
        name: "Case 7".into(),
        reason: "litigation".into(),
        targets: vec![HoldOn::Node(folder.id)],
    };
    let hold = place_hold(s, &counsel, place).await.unwrap().hold.hold.id;
    delete_node(s, &env.alice, folder.id).await.unwrap_err();
    let root = vec![HoldOn::Node(env.root.id)];
    add_targets(s, &counsel, hold, root).await.unwrap();
    let lift = LiftHold {
        id: hold,
        reason: "settled".into(),
        confirm_name: "Case 7".into(),
    };
    let moved = UpdateNode {
        id: inner.id,
        name: None,
        parent: Some(env.root.id),
        description: None,
        confidential: None,
        starred: None,
    };
    update_node(s, &env.alice, moved, |_| Ok(())).await.unwrap();
    lift_hold(s, &counsel, lift).await.unwrap();
    let longer = SetPolicy {
        scope: PolicyScope::Tenant,
        rules: PolicyRules {
            version_keep_last: None,
            version_keep_days: None,
            trash: Some(rustdrive_domain::retention::TrashPeriod::Forever),
        },
        confirmation: None,
    };
    set_policy(s, &counsel, longer).await.unwrap();

    for kind in [
        EventKind::LegalHoldPlaced,
        EventKind::LegalHoldChanged,
        EventKind::LegalHoldReleased,
        EventKind::RetentionRefused,
        EventKind::RetentionPolicyChanged,
    ] {
        assert!(!env.world.uow.events_of(kind).await.is_empty(), "{kind}");
    }
    env.dispatch().await;
    env.run_queued().await;
    assert_eq!(env.deliveries(&sub).await.len(), before + 1, "the move");
    let sent = env.egress.requests();
    let last = String::from_utf8(sent.last().unwrap().body.to_vec()).unwrap();
    assert!(last.contains("file.moved"), "{last}");
    for request in &sent {
        let body = String::from_utf8(request.body.to_vec()).unwrap();
        for word in ["hold", "Case 7", "litigation", "retention"] {
            assert!(!body.contains(word), "{word}: {body}");
        }
    }
}
