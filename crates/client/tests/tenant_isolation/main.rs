//! The cross-tenant sweep of design.md ("an integration test runs every endpoint as tenant B
//! against tenant A's IDs"), through the client crate against the real `/v1` router.
//!
//! Tenant A gets a personal drive, a shared drive, a folder, a file with three versions, a
//! trashed file, an open tus session, a change cursor, a key rotation, a dead job and a
//! chained audit log. Then two callers who must see none of it call every operation of
//! `openapi/rustdrive.json` with A's IDs: an admin of tenant B whose subject is also `alice`,
//! and `mallory`, a member of tenant A with no access to Alice's drives. Every answer must be
//! 404 (decision A15: neither can read the target), a success that carries nothing of A's,
//! or, for the inputs that are A's opaque tokens, a 400 refusal. The operations come from the
//! OpenAPI document, so a new endpoint without a sweep case fails the test. Afterwards A's
//! state must be exactly what it was.
//!
//! Two stacks run the sweep: the in-memory fakes (always), and the PostgreSQL repositories and
//! authorization with the fake blob store and KMS when `RUSTDRIVE_TEST_DATABASE_URL` is set
//! (a role allowed to create databases; skipped otherwise).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod fakes;
mod postgres;
mod seed;
#[path = "../support/mod.rs"]
mod support;
mod sweep;
mod tenant_a;

use std::collections::BTreeSet;

use rustdrive_client::Client;
use uuid::Uuid;

use crate::support::documented_operations;
use crate::sweep::Attacker;
use crate::tenant_a::TenantA;

/// Alice, member of tenant A: owns the personal drive and organizes the shared one.
const ALICE_A: &str = "alice-a-token";
/// An admin of tenant A, for the admin-side setup and the after-sweep snapshot.
const ADMIN_A: &str = "admin-a-token";
/// Mallory, member of tenant A with no access to Alice's drives.
const MALLORY_A: &str = "mallory-a-token";
/// An admin of tenant B whose subject is also `alice`.
const ALICE_B: &str = "alice-b-token";

/// A served `/v1` router over one stack, with the four callers registered.
pub(crate) trait Stack {
    fn base(&self) -> &str;

    fn tenant_a(&self) -> Uuid;

    /// Gives tenant A a dead job and chains its events into its audit log; returns the job.
    async fn seed_admin_data(&self) -> Uuid;
}

fn client(stack: &impl Stack, token: &str) -> Client {
    Client::new(stack.base()).unwrap().with_token(token)
}

/// Seeds tenant A, sweeps every operation as both outsiders, and checks A is untouched.
async fn run_sweep(stack: &impl Stack) {
    let alice = client(stack, ALICE_A);
    let admin = client(stack, ADMIN_A);
    let a = TenantA::seed(stack, &alice, &admin).await;
    let before = a.snapshot(&alice, &admin).await;

    let mut violations = Vec::new();
    let outsiders = [
        ("tenant B admin", ALICE_B, "alice", true),
        ("mallory", MALLORY_A, "mallory", false),
    ];
    for (name, token, subject, admin_scope) in outsiders {
        let attacker = Attacker::new(client(stack, token), subject).await;
        let cases = attacker.sweep(&a).await;
        let swept: BTreeSet<String> = cases.iter().map(|c| c.operation.to_owned()).collect();
        assert_eq!(
            swept,
            documented_operations(),
            "{name}: the sweep must cover exactly the documented operations"
        );
        violations.extend(
            cases
                .iter()
                .filter_map(|c| c.violation(admin_scope, &a.markers))
                .map(|v| format!("{name}: {v}")),
        );
    }

    assert!(
        violations.is_empty(),
        "isolation violated:\n{}",
        violations.join("\n")
    );
    assert_eq!(
        a.snapshot(&alice, &admin).await,
        before,
        "the sweep changed tenant A"
    );
}

#[tokio::test]
async fn every_operation_is_isolated_on_the_fakes() {
    run_sweep(&fakes::FakeStack::new().await).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_operation_is_isolated_on_postgres() {
    let Some(stack) = postgres::PgStack::new().await else {
        return;
    };
    run_sweep(&stack).await;
}
