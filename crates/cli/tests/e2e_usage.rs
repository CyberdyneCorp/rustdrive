//! `rustdrive usage` and the quota refusal's exit code 7 (quotas tasks 5.1 and 5.2), against
//! the real `/v1` router over the fakes, whose usage counters the tests seed.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod cli_support;

use cli_support::{Cli, MEMBER, Stack};
use rustdrive_application::ports::Clock as _;
use rustdrive_cli::Exit;
use rustdrive_domain::SubjectId;

const MIB: u64 = 1 << 20;

/// Limits the organization to `limit` bytes (reconciled, so enforced) and caps the member at
/// `cap`.
async fn seed(stack: &Stack, limit: u64, cap: Option<u64>) {
    let world = stack.world().expect("the fake stack");
    let (tenant, now) = (world.tenant(), world.clock.now());
    let state = world.uow.shared_state();
    let mut state = state.lock().await;
    state.usage.limit_tenant(tenant, Some(limit), now);
    let user = (tenant, SubjectId::new(MEMBER));
    state.usage.users.entry(user).or_default().cap = cap;
}

#[tokio::test(flavor = "multi_thread")]
async fn usage_prints_the_callers_and_the_organizations_figures() {
    let stack = Stack::fake().await;
    seed(&stack, 100 * MIB, Some(10 * MIB)).await;
    let cli = stack.member();

    let plain = cli.run(&["usage"]).await;
    plain.assert_ok();
    assert!(
        plain
            .out
            .starts_with("you:          0 B of 10.0 MiB (0 %)\n"),
        "{}",
        plain.out
    );
    assert!(
        plain.out.contains("organization: 0 B of 100.0 MiB (0 %)\n"),
        "{}",
        plain.out
    );

    let json = cli.run(&["usage", "--json"]).await;
    let usage = json.assert_ok().json();
    assert_eq!(usage["caller"]["capBytes"], 10 * MIB);
    assert_eq!(usage["caller"]["usedBytes"], 0);
    assert_eq!(usage["tenant"]["limitBytes"], 100 * MIB);
    assert_eq!(usage["enforced"], true);

    let styled = cli.run(&["usage", "--color", "always"]).await;
    assert!(
        styled.assert_ok().out.contains("storage usage"),
        "{}",
        styled.out
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn usage_without_a_session_exits_3() {
    let stack = Stack::fake().await;
    let mut cli = Cli::new();
    cli.server = Some(stack.base().to_owned());
    let outcome = cli.run(&["usage"]).await;
    assert_eq!(outcome.exit, Exit::Unauthenticated, "{}", outcome.err);
    assert_eq!(outcome.exit.code(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_past_the_cap_exits_7_naming_the_scope_and_the_free_space() {
    let stack = Stack::fake().await;
    seed(&stack, 100 * MIB, Some(MIB)).await;
    let cli = stack.member();
    let local = tempfile::tempdir().unwrap();
    let path = local.path().join("big.bin");
    std::fs::write(&path, vec![7_u8; 2 << 20]).unwrap();

    let refused = cli.run(&["cp", path.to_str().unwrap(), "drive:/"]).await;
    assert_eq!(refused.exit, Exit::QuotaExceeded, "{}", refused.err);
    assert_eq!(
        refused.err,
        "rustdrive: storage quota exceeded: your storage cap is reached: 1.0 MiB free of 1.0 MiB, \
         2.0 MiB needed\n"
    );

    let json = cli
        .run(&["cp", path.to_str().unwrap(), "drive:/", "--json"])
        .await;
    assert_eq!(json.exit.code(), 7);
    let problem: serde_json::Value = serde_json::from_str(&json.err).unwrap();
    assert_eq!(problem["code"], "quota_exceeded");
    assert_eq!(problem["scope"], "user");
    assert_eq!(problem["exitCode"], 7);
}

/// The server refuses before it reads the body and closes the connection, so some of these
/// sends break before the refusal is read. Every one must still end as a quota refusal.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_that_breaks_the_send_is_still_a_quota_refusal() {
    let stack = Stack::fake().await;
    seed(&stack, 100 * MIB, Some(MIB)).await;
    let cli = stack.member();
    let local = tempfile::tempdir().unwrap();
    let path = local.path().join("big.bin");
    std::fs::write(&path, vec![7_u8; 4 << 20]).unwrap();
    for attempt in 0..30 {
        let refused = cli.run(&["cp", path.to_str().unwrap(), "drive:/"]).await;
        assert_eq!(
            refused.exit,
            Exit::QuotaExceeded,
            "{attempt}: {}",
            refused.err
        );
    }
}
