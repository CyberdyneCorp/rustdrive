//! Consent and withdrawal (task 3.1).

use rustdrive_domain::{ConsentState, LAPSED_CONSENT_GRACE, NoticeHash, Scope};

use super::*;

#[tokio::test]
async fn an_admin_consents_to_what_they_were_shown_and_it_is_audited() {
    let env = unconsented().await;
    let admin = env.world.admin_ctx("admin");
    let before = status(env.s(), &admin).await.unwrap();
    assert_eq!((before.consent, before.state), (None, None));
    assert_eq!(before.notice, testing::NOTICE);
    assert!(before.encrypted_transport);
    let shown = before.provider.expect("the feature is on");
    let after = give_consent(env.s(), &admin, &shown).await.unwrap();
    assert_eq!(after.state, Some(ConsentState::InForce));
    let consent = after.consent.unwrap();
    assert_eq!(consent.given_by, SubjectId::new("admin"));
    assert_eq!(consent.provider, shown);
    let events = env.events(EventKind::AiConsentChanged).await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
    assert_eq!(events[0].payload["state"], "in_force");
    assert_eq!(events[0].payload["provider"], "test-gateway");
    assert_eq!(events[0].payload["notice_sha256"], shown.notice.to_string());

    env.advance(Duration::from_hours(1));
    let again = give_consent(env.s(), &admin, &shown).await.unwrap();
    assert_eq!(again.consent, Some(consent), "in force already");
    assert_eq!(env.events(EventKind::AiConsentChanged).await.len(), 1);
}

#[tokio::test]
async fn nobody_but_an_admin_sees_or_changes_the_consent() {
    let env = unconsented().await;
    let shown = testing::provider();
    let member = env.world.ctx("alice");
    let mut without_scope = env.world.admin_ctx("admin");
    without_scope.scopes.retain(|scope| *scope != Scope::Admin);
    let mut without_permission = env.world.admin_ctx("admin");
    without_permission.permissions.clear();
    let cases = [
        (&member, ErrorCode::InsufficientScope),
        (&without_scope, ErrorCode::InsufficientScope),
        (&without_permission, ErrorCode::Forbidden),
    ];
    for (ctx, refused) in cases {
        assert_eq!(code(status(env.s(), ctx).await), refused);
        let given = give_consent(env.s(), ctx, &shown).await;
        assert_eq!(code(given), refused);
        let withdrawn = withdraw_consent(env.s(), ctx).await;
        assert_eq!(code(withdrawn), refused);
    }
    let denials = env.events(EventKind::AuthzDenied).await;
    let mut operations: Vec<_> = denials.iter().map(|e| &e.payload["operation"]).collect();
    operations.dedup();
    let expected = ["ai.status", "ai.give_consent", "ai.withdraw_consent"];
    assert!(expected.iter().all(|o| operations.contains(&&(*o).into())));
    assert_eq!(env.world.uow.state().await.ai_consent.len(), 0);
}

#[tokio::test]
async fn a_consent_to_something_else_than_what_is_configured_is_refused() {
    let mut env = unconsented().await;
    let admin = env.world.admin_ctx("admin");
    let mut shown = testing::provider();
    shown.notice = NoticeHash::of("What the notice said yesterday.");
    let given = give_consent(env.s(), &admin, &shown).await;
    assert_eq!(code(given), ErrorCode::Conflict);
    env.world.services.settings.ai.enabled = false;
    let given = give_consent(env.s(), &admin, &testing::provider()).await;
    assert_eq!(code(given), ErrorCode::AiOff);
    let off = status(env.s(), &admin).await.unwrap();
    assert_eq!((off.provider, off.state), (None, None));
}

/// Changes the notice or the provider, as an operator would.
fn reconfigure(env: &mut Env, id: &str, notice: &str) {
    let provider = rustdrive_domain::AiProvider {
        id: rustdrive_domain::AiProviderId::parse(id).unwrap(),
        notice: NoticeHash::of(notice),
    };
    env.world.services.settings.ai.provider = Some(provider.clone());
    env.job.provider = provider;
}

#[tokio::test]
async fn a_changed_provider_or_notice_ends_the_consent_until_it_is_given_again() {
    for (id, notice) in [("another", testing::NOTICE), ("test-gateway", "New terms.")] {
        let mut env = env().await;
        let described = env.upload("a.txt", TEXT).await;
        env.make(described.id).await;
        let other = env.upload("b.txt", b"another text").await;
        env.queue(other.id).await;
        let sent = env.gateway.requests().len();
        reconfigure(&mut env, id, notice);
        assert_eq!(code(env.read(described.id).await), ErrorCode::AiOff);
        assert_eq!(code(env.ask(other.id).await), ErrorCode::AiOff);
        assert_eq!(env.run_due().await, [Finished::Succeeded]);
        assert_eq!(env.gateway.requests().len(), sent, "nothing is sent");

        let admin = env.world.admin_ctx("admin");
        let lapsed = status(env.s(), &admin).await.unwrap();
        assert_eq!(lapsed.state, Some(ConsentState::Lapsed));
        give_consent(env.s(), &admin, &lapsed.provider.unwrap())
            .await
            .unwrap();
        assert_eq!(env.view(described.id).await.summary, "A file.", "kept");
    }
}

#[tokio::test]
async fn a_lapsed_consents_insights_are_deleted_after_thirty_days() {
    let mut env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    env.make(file.id).await;
    let document = env.document().await;
    reconfigure(&mut env, "another", testing::NOTICE);
    env.tick().await;
    let second = Duration::from_secs(1);
    env.advance(LAPSED_CONSENT_GRACE.checked_sub(second).unwrap());
    env.tick().await;
    assert!(env.is_readable(document).await, "hidden, not deleted yet");
    env.advance(Duration::from_secs(1));
    env.tick().await;
    assert_eq!(env.records().await, []);
    assert!(!env.is_readable(document).await);
    let purged = env.events(EventKind::AiPurged).await;
    assert_eq!(purged[0].payload["cause"], "lapsed");
    assert_eq!(purged[0].actor, None);
}

/// AI17: hidden at once, then deleted; a consent given again brings nothing back.
#[tokio::test]
async fn a_withdrawal_hides_at_once_and_then_deletes() {
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    env.make(file.id).await;
    let document = env.document().await;
    let admin = env.world.admin_ctx("admin");
    let after = withdraw_consent(env.s(), &admin).await.unwrap();
    assert_eq!(after.state, Some(ConsentState::Withdrawn));
    assert_eq!(code(env.read(file.id).await), ErrorCode::AiOff);
    assert_eq!(code(env.ask(file.id).await), ErrorCode::AiOff);
    let ctx = env.world.ctx("alice");
    let deleted = delete_insights(env.s(), &ctx, file.id).await;
    assert_eq!(code(deleted), ErrorCode::AiOff);
    assert!(env.is_readable(document).await, "hidden, not deleted yet");
    env.tick().await;
    assert_eq!(env.records().await, []);
    assert!(!env.is_readable(document).await);
    let purged = env.events(EventKind::AiPurged).await;
    assert_eq!(purged[0].payload["cause"], "withdrawn");
    assert_eq!(purged[0].payload["documents"], 1);

    let changes = env.events(EventKind::AiConsentChanged).await.len();
    withdraw_consent(env.s(), &admin).await.unwrap();
    let after = env.events(EventKind::AiConsentChanged).await.len();
    assert_eq!(after, changes, "withdrawn already");
}

#[tokio::test]
async fn a_consent_given_again_before_the_sweep_brings_nothing_back() {
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    env.make(file.id).await;
    let document = env.document().await;
    let admin = env.world.admin_ctx("admin");
    withdraw_consent(env.s(), &admin).await.unwrap();
    testing::consent(env.s(), &admin).await;
    assert_eq!(code(env.read(file.id).await), ErrorCode::NoInsights);
    assert!(!env.is_readable(document).await);
    assert_eq!(env.events(EventKind::AiPurged).await.len(), 1);
}

#[tokio::test]
async fn a_consent_can_be_withdrawn_while_the_operator_has_the_feature_off() {
    let mut env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    env.make(file.id).await;
    env.world.services.settings.ai.enabled = false;
    assert_eq!(code(env.read(file.id).await), ErrorCode::AiOff);
    env.tick().await;
    assert_eq!(env.records().await.len(), 1, "switching off only hides");
    let admin = env.world.admin_ctx("admin");
    withdraw_consent(env.s(), &admin).await.unwrap();
    env.tick().await;
    assert_eq!(env.records().await, [], "deleted with the feature off");
}
