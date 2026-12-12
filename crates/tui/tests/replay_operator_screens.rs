//! Replay tests of the Operator section (tasks D.1 to D.7) on a headless Termite session and
//! the fake remote's demo install: every screen and modal at 160×48 and 80×24, a failed shard
//! shown as unavailable, stale data after a 503, polling only while visible, paging and filters,
//! the detail modals, and the section hidden from a tenant admin and on a server whose operator
//! API is off. Snapshots in `tests/snapshots/operator_screens/`.
//!
//! Set `RUSTDRIVE_TUI_SHOTS=<dir>` to also write each snapshot's frame there as SVG.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_tui::caps::ADMIN_SCOPE;
use rustdrive_tui::keys::Key;
use rustdrive_tui::nav::Section;
use rustdrive_tui::remote::fake::{Call, FakeRemote};
use rustdrive_tui::remote::operator::fake::{Install, OperatorCall, demo_overview};
use rustdrive_tui::remote::{DriveRemote, Remote, RemoteError};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::operator::Screen;
use rustdrive_tui::theme::Theme;
use rustdrive_tui::{Msg, StartAt, app};
use termite::testing::Snapshots;
use termite::{Session, Size};

const SETTLE: Duration = Duration::from_secs(10);

fn tokio() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

/// The demo install with every grant, as `rustdrive tui --demo` serves it.
fn operator() -> Arc<FakeRemote> {
    let fake = FakeRemote::demo();
    fake.grant_everything();
    Arc::new(fake)
}

fn wide() -> Size {
    Size::new(160, 48)
}

fn narrow() -> Size {
    Size::new(80, 24)
}

fn start(fake: &Arc<FakeRemote>, tokio: &tokio::runtime::Runtime, size: Size) -> Runtime {
    let session = Session::headless(size, termite::Theme::default()).unwrap();
    let (mut state, start) = app::signed_in(StartAt::Home);
    state.display.theme = Theme::Dark;
    state.display.reduced_motion = true;
    let remote = Arc::clone(fake) as Arc<dyn Remote>;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    settle(&mut runtime);
    runtime
}

/// Lets the clock tick past the next refreshes and every answer land.
fn settle(runtime: &mut Runtime) {
    runtime.settle(SETTLE).unwrap();
    runtime.advance(Duration::from_millis(300)).unwrap();
    runtime.settle(SETTLE).unwrap();
}

fn press(runtime: &mut Runtime, keys: &[Key]) {
    for key in keys {
        runtime.press(*key).unwrap();
    }
    settle(runtime);
}

fn chars(text: &str) -> Vec<Key> {
    text.chars().map(Key::Char).collect()
}

/// `5`, then `]` until `screen` shows.
fn open(runtime: &mut Runtime, screen: Screen) {
    press(runtime, &[Key::Char('5')]);
    for _ in 0..6 {
        if runtime.state().page() == ScreenId::Operator(screen) {
            return;
        }
        press(runtime, &[Key::Char(']')]);
    }
    panic!("{screen:?} never showed: {:?}", runtime.state().page());
}

fn snapshot(runtime: &mut Runtime, name: &str) {
    let mut frame = runtime.draw().unwrap();
    if let Ok(dir) = std::env::var("RUSTDRIVE_TUI_SHOTS") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(format!("{dir}/operator-{name}.svg"), frame.snapshot_svg()).unwrap();
    }
    let snapshots = Snapshots::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/snapshots/operator_screens"
    ));
    snapshots.assert(&mut frame, name);
}

fn frame_text(runtime: &mut Runtime) -> String {
    runtime.screen_text().unwrap()
}

fn calls(fake: &FakeRemote, call: &OperatorCall) -> usize {
    let call = Call::Operator(call.clone());
    fake.calls().iter().filter(|c| **c == call).count()
}

fn operator_calls(fake: &FakeRemote) -> usize {
    let calls = fake.calls();
    calls
        .iter()
        .filter(|c| matches!(c, Call::Operator(_)))
        .count()
}

#[test]
fn the_demo_shows_every_operator_screen() {
    let tokio = tokio();
    let fake = operator();
    let mut runtime = start(&fake, &tokio, wide());
    let expected = [
        (Screen::Overview, "Install overview"),
        (Screen::Shards, "draining · no new tenants"),
        (Screen::Tenants, "org-001"),
        (Screen::Moves, "catching_up"),
        (Screen::Usage, "Largest tenants"),
        (Screen::Jobs, "ipfs.pin"),
    ];
    for (screen, shown) in expected {
        open(&mut runtime, screen);
        let text = frame_text(&mut runtime);
        assert!(text.contains(shown), "{screen:?}: {shown}: {text}");
    }
}

#[test]
fn the_overview_shows_the_failed_shard_and_what_it_leaves_out() {
    let tokio = tokio();
    let fake = operator();
    for (size, name) in [(wide(), "overview_160x48"), (narrow(), "overview_80x24")] {
        let mut runtime = start(&fake, &tokio, size);
        open(&mut runtime, Screen::Overview);
        let text = frame_text(&mut runtime);
        assert!(text.contains("s3 did not answer (timeout)"), "{text}");
        assert!(text.contains("excl. s3"), "{text}");
        snapshot(&mut runtime, name);
    }
}

#[test]
fn a_503_keeps_the_last_overview_marked_stale() {
    let tokio = tokio();
    let fake = operator();
    let mut runtime = start(&fake, &tokio, wide());
    open(&mut runtime, Screen::Overview);
    fake.fail(
        Call::Operator(OperatorCall::Overview),
        RemoteError::Unavailable { retry_after: None },
    );
    runtime.advance(Duration::from_secs(6)).unwrap();
    settle(&mut runtime);
    let text = frame_text(&mut runtime);
    assert!(text.contains("STALE"), "{text}");
    assert!(text.contains("service unavailable"), "{text}");
    assert!(text.contains("40 tenants"), "the last answer stays: {text}");
    snapshot(&mut runtime, "overview_stale");
}

#[test]
fn the_shard_grid_shows_the_unready_shard_and_refreshes_only_while_visible() {
    let tokio = tokio();
    let fake = operator();
    let mut runtime = start(&fake, &tokio, wide());
    open(&mut runtime, Screen::Shards);
    let text = frame_text(&mut runtime);
    assert!(text.contains("unready · probe_timeout"), "{text}");
    snapshot(&mut runtime, "shards_unready");
    let before = calls(&fake, &OperatorCall::Shards);
    runtime.advance(Duration::from_secs(5)).unwrap();
    settle(&mut runtime);
    assert_eq!(
        calls(&fake, &OperatorCall::Shards),
        before + 1,
        "5 s refresh"
    );
    press(&mut runtime, &[Key::Char('2')]);
    let hidden = calls(&fake, &OperatorCall::Shards);
    for _ in 0..4 {
        runtime.advance(Duration::from_secs(5)).unwrap();
        settle(&mut runtime);
    }
    assert_eq!(
        calls(&fake, &OperatorCall::Shards),
        hidden,
        "none while hidden"
    );
}

#[test]
fn an_unsharded_node_says_why_shards_and_tenants_are_empty() {
    let tokio = tokio();
    let fake = FakeRemote::demo();
    fake.grant_everything();
    // A node without `database.shards.*`: the overview answers, the catalog's lists are empty.
    fake.operator_on(Install {
        overview: Some(demo_overview()),
        ..Install::default()
    });
    let fake = Arc::new(fake);
    let mut runtime = start(&fake, &tokio, wide());
    open(&mut runtime, Screen::Shards);
    let text = frame_text(&mut runtime);
    assert!(
        text.contains(
            "No shards configured: this node runs unsharded (database.shards.* is not set)."
        ),
        "{text}"
    );
    snapshot(&mut runtime, "shards_unsharded");
    press(&mut runtime, &[Key::Char(']')]);
    assert_eq!(runtime.state().page(), ScreenId::Operator(Screen::Tenants));
    let text = frame_text(&mut runtime);
    assert!(
        text.contains("No tenants placed: this node runs unsharded"),
        "{text}"
    );
    assert!(!text.contains("No tenant matches."), "{text}");
    snapshot(&mut runtime, "tenants_unsharded");
}

#[test]
fn the_narrow_layouts_keep_what_each_screen_must_say() {
    let tokio = tokio();
    let fake = operator();
    let mut runtime = start(&fake, &tokio, narrow());
    let screens = [
        (Screen::Shards, "shards_80x24", "probe_timeout"),
        (Screen::Tenants, "tenants_80x24", "unavailable"),
        (Screen::Jobs, "jobs_80x24", "excl. s3"),
    ];
    for (screen, name, shown) in screens {
        open(&mut runtime, screen);
        let text = frame_text(&mut runtime);
        assert!(text.contains(shown), "{screen:?}: {shown}: {text}");
        snapshot(&mut runtime, name);
    }
    open(&mut runtime, Screen::Tenants);
    press(&mut runtime, &chars("jj"));
    press(&mut runtime, &[Key::Enter]);
    let text = frame_text(&mut runtime);
    assert!(text.contains("org-003"), "{text}");
    assert!(text.contains("unavailable"), "{text}");
    snapshot(&mut runtime, "tenant_80x24");
    press(&mut runtime, &[Key::Esc]);
    open(&mut runtime, Screen::Moves);
    press(&mut runtime, &[Key::Enter]);
    let text = frame_text(&mut runtime);
    assert!(text.contains("catching_up"), "{text}");
    snapshot(&mut runtime, "move_80x24");
}

#[test]
fn tenants_page_three_times_and_filter_back_to_all() {
    let tokio = tokio();
    let fake = operator();
    fake.cap_operator_pages(15);
    let mut runtime = start(&fake, &tokio, wide());
    open(&mut runtime, Screen::Tenants);
    snapshot(&mut runtime, "tenants_first_page");
    for _ in 0..40 {
        press(&mut runtime, &[Key::Char('j')]);
    }
    let rows = &runtime.state().operator.tenants.list.rows;
    assert_eq!(rows.len(), 40, "three pages: 15, 15 and 10");
    let pages = fake
        .calls()
        .iter()
        .filter(|c| matches!(c, Call::Operator(OperatorCall::Tenants(_))))
        .count();
    assert_eq!(pages, 3);
    // The shard filter goes through every shard, then back to all.
    for shard in ["s1", "s2", "s3"] {
        press(&mut runtime, &[Key::Char('f')]);
        let rows = &runtime.state().operator.tenants.list.rows;
        assert!(rows.iter().all(|t| t.shard == shard), "{shard}");
    }
    press(&mut runtime, &[Key::Char('f')]);
    assert_eq!(runtime.state().operator.tenants.shard, None);
    assert_eq!(runtime.state().operator.tenants.list.rows.len(), 15);
}

#[test]
fn a_tenant_on_the_failed_shard_shows_its_size_as_unavailable() {
    let tokio = tokio();
    let fake = operator();
    let mut runtime = start(&fake, &tokio, wide());
    open(&mut runtime, Screen::Tenants);
    // org-003 is on s3, the shard the reports cannot reach.
    press(&mut runtime, &chars("jj"));
    let text = frame_text(&mut runtime);
    assert!(text.contains("unavailable"), "{text}");
    press(&mut runtime, &[Key::Enter]);
    assert_eq!(
        runtime.state().modal,
        Some(ScreenId::Operator(Screen::Tenant))
    );
    assert_eq!(calls(&fake, &OperatorCall::Tenant("org-003".into())), 1);
    let text = frame_text(&mut runtime);
    assert!(
        text.contains("size unavailable: shard s3 did not answer (timeout)"),
        "{text}"
    );
    assert!(text.contains("audit state unavailable"), "{text}");
    snapshot(&mut runtime, "tenant_on_failed_shard");
    press(&mut runtime, &[Key::Esc]);
    assert_eq!(runtime.state().modal, None);
    assert_eq!(runtime.state().page(), ScreenId::Operator(Screen::Tenants));
}

#[test]
fn moves_show_each_sequence_with_the_current_step() {
    let tokio = tokio();
    let fake = operator();
    for (size, name) in [(wide(), "moves_160x48"), (narrow(), "moves_80x24")] {
        let mut runtime = start(&fake, &tokio, size);
        open(&mut runtime, Screen::Moves);
        let text = frame_text(&mut runtime);
        assert!(text.contains("catching_up 4/13"), "online: {text}");
        assert!(text.contains("✕ aborted"), "aborted: {text}");
        assert!(text.contains("abort requested"), "{text}");
        assert!(text.contains("✓ done"), "fenced: {text}");
        snapshot(&mut runtime, name);
    }
}

#[test]
fn the_move_modal_lists_every_step_and_the_verification() {
    let tokio = tokio();
    let fake = operator();
    let mut runtime = start(&fake, &tokio, wide());
    open(&mut runtime, Screen::Moves);
    press(&mut runtime, &[Key::Enter]);
    let text = frame_text(&mut runtime);
    assert!(text.contains("catching_up      for 6 min"), "{text}");
    assert!(text.contains("post_verifying"), "{text}");
    assert!(text.contains("sync restarts 1"), "{text}");
    snapshot(&mut runtime, "move_online");
    press(&mut runtime, &[Key::Esc, Key::Char('j')]);
    press(&mut runtime, &[Key::Enter]);
    let text = frame_text(&mut runtime);
    assert!(text.contains("31 tables checked"), "{text}");
    assert!(text.contains("✕ 2 differing"), "{text}");
    snapshot(&mut runtime, "move_aborted");
}

#[test]
fn usage_draws_the_failed_shard_as_unavailable_and_the_total_excludes_it() {
    let tokio = tokio();
    let fake = operator();
    for (size, name) in [(wide(), "usage_160x48"), (narrow(), "usage_80x24")] {
        let mut runtime = start(&fake, &tokio, size);
        open(&mut runtime, Screen::Usage);
        let text = frame_text(&mut runtime);
        assert!(text.contains("s3 did not answer (timeout)"), "{text}");
        assert!(text.contains("across s1, s2 · excl. s3"), "{text}");
        assert!(text.contains("s3  unavailable (timeout)"), "{text}");
        assert!(text.contains("s3 ✕"), "the bar's label: {text}");
        snapshot(&mut runtime, name);
    }
}

#[test]
fn the_job_backlog_greys_out_the_failed_shard() {
    let tokio = tokio();
    let fake = operator();
    let mut runtime = start(&fake, &tokio, wide());
    open(&mut runtime, Screen::Jobs);
    let text = frame_text(&mut runtime);
    assert!(
        text.contains("no report: did not answer (timeout)"),
        "{text}"
    );
    assert!(text.contains("excl. s3"), "{text}");
    snapshot(&mut runtime, "jobs_160x48");
}

#[test]
fn a_tenant_admin_presses_5_and_no_operator_request_is_sent() {
    let tokio = tokio();
    let fake = FakeRemote::demo();
    fake.grant_role("admin");
    fake.grant_permission("drive.admin.jobs");
    fake.grant_scope(ADMIN_SCOPE);
    let fake = Arc::new(fake);
    let mut runtime = start(&fake, &tokio, wide());
    press(&mut runtime, &[Key::Char('5')]);
    assert_eq!(runtime.state().route.section, Section::Home);
    assert_eq!(operator_calls(&fake), 0);
    let notice = runtime.state().notice.clone().unwrap();
    assert!(notice.text.contains("drive.operator.read"), "{notice:?}");
}

#[test]
fn a_server_with_the_operator_api_off_hides_the_section() {
    let tokio = tokio();
    let fake = operator();
    fake.operator_off();
    let mut runtime = start(&fake, &tokio, wide());
    press(&mut runtime, &[Key::Char('5')]);
    let state = runtime.state();
    assert_eq!(state.route.section, Section::Home);
    let notice = state.notice.clone().unwrap();
    assert_eq!(notice.text, "Operator: the server's operator API is off.");
    let sent = operator_calls(&fake);
    press(&mut runtime, &[Key::Char('5')]);
    assert_eq!(operator_calls(&fake), sent, "no request once hidden");
    let notice = runtime.state().notice.clone().unwrap();
    assert_eq!(
        notice.text, "Operator: the server's operator API is off.",
        "the server is the reason, not the caller's grants"
    );
    assert!(!frame_text(&mut runtime).contains("5 Operator"));
    // A re-read of GET /v1/me lists the permission again; the section stays hidden.
    let caller = tokio.block_on(fake.me()).unwrap();
    assert!(caller.install.contains("drive.operator.read"));
    runtime.dispatch(Msg::SignedIn(caller)).unwrap();
    settle(&mut runtime);
    press(&mut runtime, &[Key::Char('5')]);
    assert_eq!(runtime.state().route.section, Section::Home);
    assert_eq!(operator_calls(&fake), sent);
}
