//! Task 3.2: single use, the 10-minute expiry on an injected clock, the actor, target and
//! parameter bindings, and only the hash stored.

use std::time::Duration;

use serde_json::json;
use uuid::Uuid;

use super::*;
use crate::error::ErrorCode;
use crate::fakes::FakeWorld;
use crate::ports::Clock;

fn archive(target: Uuid, params: &serde_json::Value) -> ConfirmRequest<'_> {
    ConfirmRequest {
        action: ConfirmationAction::ArweaveArchive,
        target,
        params,
    }
}

async fn redeem_now(
    world: &FakeWorld,
    ctx: &RequestContext,
    token: &str,
    request: &ConfirmRequest<'_>,
) -> Result<(), AppError> {
    let mut tx = world.uow.begin().await?;
    let now = world.clock.now();
    Confirmations::redeem(&mut *tx, ctx, now, token, request).await?;
    tx.commit().await
}

fn assert_invalid(result: Result<(), AppError>) {
    let err = result.expect_err("the token must be refused");
    assert_eq!(err.code(), ErrorCode::ConfirmationInvalid, "{err}");
}

#[tokio::test]
async fn a_token_is_redeemed_once() {
    let world = FakeWorld::new();
    let alice = world.ctx("alice");
    let params = json!({ "mode": "full", "cost": "1100" });
    let request = archive(Uuid::from_u128(7), &params);
    let issued = Confirmations::default()
        .issue(&world.services, &alice, &request)
        .await
        .unwrap();
    redeem_now(&world, &alice, &issued.token, &request)
        .await
        .unwrap();
    assert_invalid(redeem_now(&world, &alice, &issued.token, &request).await);
}

#[tokio::test]
async fn a_token_expires_after_ten_minutes() {
    let world = FakeWorld::new();
    let alice = world.ctx("alice");
    let params = json!({ "slug": "blog", "fileCount": 3, "totalBytes": 42 });
    let request = ConfirmRequest {
        action: ConfirmationAction::SitePublish,
        target: Uuid::from_u128(9),
        params: &params,
    };
    let confirmations = Confirmations::default();
    let issued = confirmations
        .issue(&world.services, &alice, &request)
        .await
        .unwrap();
    assert_eq!(
        issued.expires_at,
        world.clock.now() + time::Duration::minutes(10)
    );
    world.clock.advance(Duration::from_secs(600));
    assert_invalid(redeem_now(&world, &alice, &issued.token, &request).await);

    let fresh = confirmations
        .issue(&world.services, &alice, &request)
        .await
        .unwrap();
    world.clock.advance(Duration::from_secs(599));
    redeem_now(&world, &alice, &fresh.token, &request)
        .await
        .unwrap();
}

#[tokio::test]
async fn another_actor_target_action_or_parameters_is_refused() {
    let world = FakeWorld::new();
    let alice = world.ctx("alice");
    let params = json!({ "mode": "full", "cost": "1100" });
    let target = Uuid::from_u128(7);
    let request = archive(target, &params);
    let issued = Confirmations::default()
        .issue(&world.services, &alice, &request)
        .await
        .unwrap();

    let bob = world.ctx("bob");
    assert_invalid(redeem_now(&world, &bob, &issued.token, &request).await);
    let elsewhere = archive(Uuid::from_u128(8), &params);
    assert_invalid(redeem_now(&world, &alice, &issued.token, &elsewhere).await);
    let cheaper = json!({ "mode": "full", "cost": "1000" });
    assert_invalid(redeem_now(&world, &alice, &issued.token, &archive(target, &cheaper)).await);
    let publish = ConfirmRequest {
        action: ConfirmationAction::SitePublish,
        ..request
    };
    assert_invalid(redeem_now(&world, &alice, &issued.token, &publish).await);
    let other_tenant = RequestContext {
        tenant: world.other_tenant(),
        ..alice.clone()
    };
    assert_invalid(redeem_now(&world, &other_tenant, &issued.token, &request).await);

    // None of the refusals used the token up.
    redeem_now(&world, &alice, &issued.token, &request)
        .await
        .unwrap();
}

#[tokio::test]
async fn parameter_key_order_does_not_matter() {
    let world = FakeWorld::new();
    let alice = world.ctx("alice");
    let target = Uuid::from_u128(7);
    let issued_with = json!({ "mode": "anchor", "cost": "10" });
    let issued = Confirmations::default()
        .issue(&world.services, &alice, &archive(target, &issued_with))
        .await
        .unwrap();
    let reordered: serde_json::Value =
        serde_json::from_str(r#"{"cost":"10","mode":"anchor"}"#).unwrap();
    redeem_now(&world, &alice, &issued.token, &archive(target, &reordered))
        .await
        .unwrap();
}

#[tokio::test]
async fn malformed_and_unknown_tokens_are_refused() {
    let world = FakeWorld::new();
    let alice = world.ctx("alice");
    let params = json!({});
    let request = archive(Uuid::from_u128(7), &params);
    let unknown = URL_SAFE_NO_PAD.encode([9u8; TOKEN_BYTES]);
    for token in ["", "not base64!", "c2hvcnQ", unknown.as_str()] {
        assert_invalid(redeem_now(&world, &alice, token, &request).await);
    }
}

#[tokio::test]
async fn only_the_hash_is_stored() {
    let world = FakeWorld::new();
    let alice = world.ctx("alice");
    let params = json!({ "mode": "full" });
    let request = archive(Uuid::from_u128(7), &params);
    let issued = Confirmations::default()
        .issue(&world.services, &alice, &request)
        .await
        .unwrap();
    let state = world.uow.state().await;
    let stored: Vec<_> = state.confirmation_tokens.tokens.values().collect();
    assert_eq!(stored.len(), 1);
    let secret = URL_SAFE_NO_PAD.decode(&issued.token).unwrap();
    assert_ne!(stored[0].token_hash.0.as_slice(), secret.as_slice());
    assert_eq!(stored[0].token_hash, hash(&secret));
    assert_eq!(stored[0].params_hash, params_hash(&params).unwrap());
    assert!(!format!("{issued:?}").contains(&issued.token));
}

#[tokio::test]
async fn the_purge_keeps_tokens_for_a_day_past_expiry() {
    let world = FakeWorld::new();
    let alice = world.ctx("alice");
    let params = json!({});
    let request = archive(Uuid::from_u128(7), &params);
    let confirmations = Confirmations::default();
    confirmations
        .issue(&world.services, &alice, &request)
        .await
        .unwrap();
    let purge = ConfirmationPurge::new(world.uow.clone(), world.clock.clone());
    world
        .clock
        .advance(Duration::from_secs(600 + 24 * 3600 - 1));
    assert_eq!(purge.purge_batch().await.unwrap(), 0);
    world.clock.advance(Duration::from_secs(2));
    assert_eq!(purge.purge_batch().await.unwrap(), 1);
    assert_eq!(purge.name(), "confirmations.purge");
}

#[tokio::test]
async fn a_priced_token_returns_its_cost_once_and_an_unpriced_one_none() {
    let world = FakeWorld::new();
    let alice = world.ctx("alice");
    let params = json!({ "mode": "full", "size": 1000 });
    let request = archive(Uuid::from_u128(7), &params);
    let confirmations = Confirmations::default();
    let cost = Winston::new(1100);
    let priced = confirmations.issue_priced(&world.services, &alice, &request, cost);
    let priced = priced.await.unwrap();
    let plain = confirmations.issue(&world.services, &alice, &request);
    let plain = plain.await.unwrap();

    let mut tx = world.uow.begin().await.unwrap();
    let now = world.clock.now();
    let redeemed = Confirmations::redeem_priced(&mut *tx, &alice, now, &priced.token, &request);
    assert_eq!(redeemed.await.unwrap(), Some(cost));
    let redeemed = Confirmations::redeem_priced(&mut *tx, &alice, now, &plain.token, &request);
    assert_eq!(redeemed.await.unwrap(), None);
    let again = Confirmations::redeem_priced(&mut *tx, &alice, now, &priced.token, &request);
    let err = again.await.expect_err("single use");
    assert_eq!(err.code(), ErrorCode::ConfirmationInvalid);
}
