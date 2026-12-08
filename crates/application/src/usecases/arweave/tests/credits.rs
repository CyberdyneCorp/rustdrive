//! The credits ledger through the `CreditsRepo` contract (task 3.1), operator grants and the
//! tenant admin's view (task 3.8). The concurrent reservation runs against PostgreSQL in
//! `rustdrive-postgres`'s `credits` suite.

use rustdrive_domain::{
    CreditRef, CreditRefKind, EventKind, LedgerKind, OrgId, SubjectId, Winston,
};
use uuid::Uuid;

use crate::error::ErrorCode;
use crate::fakes::FakeWorld;
use crate::ports::Clock;
use crate::ports::page::PageRequest;
use crate::usecases::credits::{grant, view};

fn org_of(world: &FakeWorld) -> OrgId {
    OrgId::new(format!("org-{}", world.tenant()))
}

fn archive_ref(n: u128) -> CreditRef {
    CreditRef {
        kind: CreditRefKind::Archive,
        id: Uuid::from_u128(n),
    }
}

#[tokio::test]
async fn reserve_settle_and_refund_move_the_balance_once() {
    let world = FakeWorld::new();
    let s = &world.services;
    let tenant = world.tenant();
    let operator = SubjectId::new("operator:cli");
    let org = org_of(&world);
    let balance = grant(&*s.uow, &*s.clock, &org, Winston::new(100), &operator).await;
    assert_eq!(balance.unwrap().balance, Winston::new(100));
    let now = world.clock.now();
    let mut tx = s.uow.begin().await.unwrap();
    let credits = tx.credits();
    let left = credits.reserve(tenant, Winston::new(30), archive_ref(1), None, now);
    assert_eq!(left.await.unwrap(), Winston::new(70));
    let left = credits.reserve(tenant, Winston::new(50), archive_ref(2), None, now);
    assert_eq!(left.await.unwrap(), Winston::new(20));
    let over = credits.reserve(tenant, Winston::new(21), archive_ref(3), None, now);
    assert_eq!(
        over.await.unwrap_err().code(),
        ErrorCode::InsufficientCredits
    );

    assert!(credits.settle(tenant, archive_ref(1), now).await.unwrap());
    assert!(!credits.settle(tenant, archive_ref(1), now).await.unwrap());
    assert!(!credits.refund(tenant, archive_ref(1), now).await.unwrap());
    assert!(credits.refund(tenant, archive_ref(2), now).await.unwrap());
    assert!(!credits.settle(tenant, archive_ref(2), now).await.unwrap());
    assert_eq!(credits.balance(tenant).await.unwrap(), Winston::new(70));
    let ledger = credits
        .ledger(tenant, &PageRequest::first(10))
        .await
        .unwrap();
    let kinds: Vec<LedgerKind> = ledger.items.iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        [
            LedgerKind::Refund,
            LedgerKind::Settle,
            LedgerKind::Reserve,
            LedgerKind::Reserve,
            LedgerKind::Grant
        ],
        "newest first"
    );
}

/// The same answers as the Postgres adapter's `a_reference_holds_one_reservation`.
#[tokio::test]
async fn the_fake_ledger_checks_in_the_postgres_order_and_bounds() {
    let world = FakeWorld::new();
    let s = &world.services;
    let tenant = world.tenant();
    let operator = SubjectId::new("operator:cli");
    grant(
        &*s.uow,
        &*s.clock,
        &org_of(&world),
        Winston::new(100),
        &operator,
    )
    .await
    .unwrap();
    let now = world.clock.now();
    let mut tx = s.uow.begin().await.unwrap();
    let credits = tx.credits();
    let first = credits.reserve(tenant, Winston::new(1), archive_ref(1), None, now);
    first.await.unwrap();
    let again = credits.reserve(tenant, Winston::new(1), archive_ref(1), None, now);
    assert_eq!(again.await.unwrap_err().code(), ErrorCode::Conflict);
    let short = credits.reserve(tenant, Winston::new(1000), archive_ref(1), None, now);
    assert_eq!(
        short.await.unwrap_err().code(),
        ErrorCode::InsufficientCredits
    );
    let max = Winston::new(u64::try_from(i64::MAX).unwrap());
    let overflow = credits.grant(tenant, max, &operator, now).await;
    assert_eq!(overflow.unwrap_err().code(), ErrorCode::InvalidRequest);
    let huge = credits.reserve(tenant, Winston::new(u64::MAX), archive_ref(2), None, now);
    assert_eq!(huge.await.unwrap_err().code(), ErrorCode::InvalidRequest);
}

#[tokio::test]
async fn a_grant_is_audited_and_hidden_from_the_feed() {
    let world = FakeWorld::new();
    let s = &world.services;
    let operator = SubjectId::new("operator:cli");
    let org = org_of(&world);
    grant(&*s.uow, &*s.clock, &org, Winston::new(5), &operator)
        .await
        .unwrap();
    let granted = grant(&*s.uow, &*s.clock, &org, Winston::new(7), &operator);
    let granted = granted.await.unwrap();
    assert_eq!(
        (granted.tenant, granted.balance),
        (world.tenant(), Winston::new(12))
    );
    let events = world.uow.events_of(EventKind::CreditsGranted).await;
    assert_eq!(events.len(), 2);
    let event = &events[1];
    assert!(event.audited);
    assert_eq!(event.actor.as_ref(), Some(&operator));
    assert_eq!(event.payload["amount"], "7");
    assert_eq!(event.payload["balance"], "12");
    assert_eq!(event.node, None);

    let zero = grant(&*s.uow, &*s.clock, &org, Winston::ZERO, &operator);
    assert_eq!(zero.await.unwrap_err().code(), ErrorCode::InvalidRequest);
    let missing = OrgId::new("org-missing");
    let other = grant(&*s.uow, &*s.clock, &missing, Winston::new(1), &operator);
    assert_eq!(other.await.unwrap_err().code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn tenant_admins_see_the_balance_and_ledger_and_members_do_not() {
    let world = FakeWorld::new();
    let s = &world.services;
    let operator = SubjectId::new("operator:cli");
    let org = org_of(&world);
    for amount in [1, 2, 3] {
        grant(&*s.uow, &*s.clock, &org, Winston::new(amount), &operator)
            .await
            .unwrap();
    }
    let admin = world.admin_ctx("root");
    let page = view(s, &admin, &PageRequest::first(2)).await.unwrap();
    assert_eq!(page.balance, Winston::new(6));
    assert_eq!(page.ledger.items.len(), 2);
    assert_eq!(page.ledger.items[0].amount, Winston::new(3));
    assert!(page.ledger.next.is_some());

    let mut member = world.ctx("bob");
    member.scopes.insert(rustdrive_domain::Scope::Admin);
    let err = view(s, &member, &PageRequest::first(2)).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let denials = world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.last().unwrap().payload["operation"], "credits.get");
}
