//! The estimate and the confirmed archive (task 3.3) and their audit entries (task 3.6).

use rustdrive_domain::{
    Access, ArchiveMode, ArchiveState, CreditRefKind, EventKind, LedgerKind, Permission, Winston,
};

use super::{CONTENT, Env};
use crate::error::ErrorCode;
use crate::ports::Clock;
use crate::publishing::Publishing;
use crate::usecases::arweave::anchor_file::AnchorProof;
use crate::usecases::arweave::archive::{ANCHOR_NOTICE, ArchiveOutcome, FULL_NOTICE};
use crate::usecases::arweave::upload;
use crate::usecases::keys::{KeyManager, ShredTarget, operator};

#[tokio::test]
async fn the_estimate_prices_the_ciphertext_issues_a_token_and_sends_nothing() {
    let env = Env::new().await;
    let estimate = env.estimate(ArchiveMode::Full).await;

    let blob_size = env
        .world
        .blobs
        .keys()
        .iter()
        .map(|k| env.world.blobs.object(k).unwrap().len())
        .max();
    assert_eq!(
        usize::try_from(estimate.size).ok(),
        blob_size,
        "the stored ciphertext's size"
    );
    assert!(estimate.size > CONTENT.len() as u64);
    assert_eq!(estimate.cost, Winston::new(estimate.size).with_margin(10));
    assert_eq!(estimate.balance, Winston::new(1_000_000));
    assert_eq!(estimate.notice, FULL_NOTICE);
    assert_ne!(estimate.token.token.len(), 0);
    assert_eq!(env.world.arweave.items().len(), 0, "nothing is uploaded");
    assert_eq!(env.queued(upload::KIND).await.len(), 0);
    assert_eq!(
        env.balance().await,
        Winston::new(1_000_000),
        "nothing is reserved"
    );
    assert_eq!(
        env.events(EventKind::ArweaveArchiveRequested).await.len(),
        0
    );
}

#[tokio::test]
async fn the_anchor_estimate_prices_the_proof_and_states_what_it_reveals() {
    let env = Env::new().await;
    let estimate = env.estimate(ArchiveMode::Anchor).await;
    let proof = AnchorProof::encoded_len(CONTENT.len() as u64, "text/plain").unwrap();
    assert_eq!(estimate.size, proof);
    assert_eq!(estimate.cost, Winston::new(proof).with_margin(10));
    assert_eq!(estimate.notice, ANCHOR_NOTICE);
    assert!(estimate.notice.contains("same file"));
}

#[tokio::test]
async fn the_confirmed_archive_reserves_queues_the_upload_and_is_audited() {
    let env = Env::new().await;
    let estimate = env.estimate(ArchiveMode::Full).await;
    let token = estimate.token.token.clone();
    let outcome = env
        .call(&env.alice, ArchiveMode::Full, Some(token.clone()))
        .await;
    let ArchiveOutcome::Started(archive) = outcome.unwrap() else {
        panic!("expected an archive");
    };

    assert_eq!(archive.state, ArchiveState::Pending);
    assert_eq!(archive.cost, estimate.cost);
    assert_eq!(archive.version, env.file.version.id);
    assert_eq!(archive.requested_by.as_str(), "alice");
    let left = Winston::new(1_000_000).checked_sub(estimate.cost).unwrap();
    assert_eq!(env.balance().await, left);
    let ledger = env.world.uow.state().await.credits.ledger;
    let reserve = ledger.last().unwrap();
    assert_eq!(reserve.kind, LedgerKind::Reserve);
    assert_eq!(reserve.reference.unwrap().kind, CreditRefKind::Archive);
    assert_eq!(reserve.reference.unwrap().id, archive.id.as_uuid());
    assert_eq!(env.queued(upload::KIND).await.len(), 1);
    assert_eq!(
        env.world.arweave.items().len(),
        0,
        "the job uploads, not the request"
    );

    let events = env.events(EventKind::ArweaveArchiveRequested).await;
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert!(event.audited);
    assert_eq!(event.actor.as_ref().unwrap().as_str(), "alice");
    assert_eq!(event.node, Some(env.file.node.id));
    assert_eq!(event.payload["mode"], "full");
    assert_eq!(event.payload["cost"], estimate.cost.to_string());
    assert_eq!(event.payload["archiveId"], archive.id.to_string());

    let again = env.call(&env.alice, ArchiveMode::Full, Some(token)).await;
    assert_eq!(again.unwrap_err().code(), ErrorCode::ConfirmationInvalid);
    assert_eq!(
        env.queued(upload::KIND).await.len(),
        1,
        "a reused token does nothing"
    );
}

#[tokio::test]
async fn short_credits_are_402_and_leave_the_token_usable() {
    let env = Env::new().await;
    let tenant_balance = env.balance().await;
    let mut tx = env.world.services.uow.begin().await.unwrap();
    let reference = rustdrive_domain::CreditRef {
        kind: CreditRefKind::Archive,
        id: uuid::Uuid::from_u128(77),
    };
    let now = env.world.clock.now();
    tx.credits()
        .reserve(env.world.tenant(), tenant_balance, reference, None, now)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let estimate = env.estimate(ArchiveMode::Full).await;
    let token = estimate.token.token.clone();
    let err = env
        .call(&env.alice, ArchiveMode::Full, Some(token.clone()))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientCredits);
    let extra = format!("{:?}", err.extra());
    assert!(extra.contains(&estimate.cost.to_string()), "{extra}");
    assert_eq!(env.queued(upload::KIND).await.len(), 0, "nothing is queued");
    assert_eq!(
        env.world.uow.state().await.arweave_archives.archives.len(),
        0
    );
    assert_eq!(
        env.events(EventKind::ArweaveArchiveRequested).await.len(),
        0
    );

    env.grant(estimate.cost.get()).await;
    let outcome = env.call(&env.alice, ArchiveMode::Full, Some(token)).await;
    assert!(matches!(outcome.unwrap(), ArchiveOutcome::Started(_)));
}

#[tokio::test]
async fn a_token_binds_the_mode_and_the_version() {
    let env = Env::new().await;
    let full = env.estimate(ArchiveMode::Full).await.token.token;
    let err = env
        .call(&env.alice, ArchiveMode::Anchor, Some(full.clone()))
        .await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::ConfirmationInvalid);

    // A new version after the estimate: the token no longer matches what is archived.
    let cmd = crate::usecases::upload::SimpleUpload {
        target: crate::usecases::upload::target_from(None, None, Some(env.file.node.id)).unwrap(),
        mime_type: "text/plain".into(),
        body: Box::pin(futures::stream::iter([Ok(bytes::Bytes::from_static(
            b"version two",
        ))])),
    };
    let s = &env.world.services;
    crate::usecases::upload::simple_upload(s, &env.alice, cmd)
        .await
        .unwrap();
    let err = env.call(&env.alice, ArchiveMode::Full, Some(full)).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::ConfirmationInvalid);
    assert_eq!(env.queued(upload::KIND).await.len(), 0);
}

#[tokio::test]
async fn a_price_change_after_the_estimate_reserves_the_previewed_cost() {
    let env = Env::new().await;
    let estimate = env.estimate(ArchiveMode::Full).await;
    env.world.arweave.set_price_per_byte(3);

    let token = Some(estimate.token.token);
    let ArchiveOutcome::Started(archive) = env
        .call(&env.alice, ArchiveMode::Full, token)
        .await
        .unwrap()
    else {
        panic!("expected an archive");
    };
    assert_eq!(archive.cost, estimate.cost, "what the user accepted");
    let left = Winston::new(1_000_000).checked_sub(estimate.cost).unwrap();
    assert_eq!(env.balance().await, left);
    let next = env.estimate(ArchiveMode::Full).await;
    assert_eq!(next.cost, Winston::new(3 * next.size).with_margin(10));
}

#[tokio::test]
async fn the_permission_and_write_access_are_required() {
    let env = Env::new().await;
    let member = env.world.ctx("alice");
    let err = env
        .call(&member, ArchiveMode::Full, None)
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::Forbidden,
        "no drive.storage.arweave_upload"
    );

    let mut stranger = env.world.ctx("mallory");
    stranger.permissions.insert(Permission::ArweaveUpload);
    let err = env
        .call(&stranger, ArchiveMode::Full, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound, "cannot read the file");
    let denials = env.events(EventKind::AuthzDenied).await;
    assert!(
        denials
            .iter()
            .any(|e| e.payload["operation"] == "arweave.archive")
    );
}

#[tokio::test]
async fn read_only_access_is_forbidden() {
    let env = Env::new().await;
    let drive = env.file.node.drive;
    env.world.authz.grant_drive("vera", drive, Access::Read);
    let mut vera = env.world.ctx("vera");
    vera.permissions.insert(Permission::ArweaveUpload);
    let err = env.call(&vera, ArchiveMode::Full, None).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
}

#[tokio::test]
async fn arweave_off_is_unavailable_after_the_access_checks() {
    let mut env = Env::new().await;
    env.publishing = Publishing::off();
    let err = env
        .call(&env.alice, ArchiveMode::Full, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    let stranger = {
        let mut ctx = env.world.ctx("mallory");
        ctx.permissions.insert(Permission::ArweaveUpload);
        ctx
    };
    let err = env
        .call(&stranger, ArchiveMode::Full, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn an_item_over_the_limit_is_413() {
    let mut env = Env::new().await;
    env.publishing.arweave_settings.max_item_bytes = CONTENT.len() as u64;
    let err = env
        .call(&env.alice, ArchiveMode::Full, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
    // The proof is small enough.
    env.publishing.arweave_settings.max_item_bytes = 1024;
    env.estimate(ArchiveMode::Anchor).await;
}

#[tokio::test]
async fn shredded_content_cannot_be_archived() {
    let env = Env::new().await;
    let keys = KeyManager::from_services(&env.world.services);
    let target = ShredTarget::Blob {
        version: env.file.version.id,
    };
    keys.shred(env.world.tenant(), &operator(), target)
        .await
        .unwrap();
    let err = env
        .call(&env.alice, ArchiveMode::Full, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::ContentDestroyed);
}

#[tokio::test]
async fn folders_cannot_be_archived() {
    let env = Env::new().await;
    let input = crate::usecases::arweave::archive::ArchiveInput {
        mode: ArchiveMode::Full,
        confirmation_token: None,
    };
    let s = &env.world.services;
    let err = crate::usecases::arweave::archive::archive(
        s,
        &env.publishing,
        &env.alice,
        env.root.id,
        input,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
}
