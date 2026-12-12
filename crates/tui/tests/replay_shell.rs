//! Replay tests of the console shell (tasks B.2, B.4 and B.5) on a headless Termite session and
//! the fake remote: the frame at 80×24 and 160×48, mouse clicks on the section tabs, the
//! sidebar and the sub-tabs, the help overlay, `Ctrl+b`, `Ctrl+t` and its toast, motion and
//! reduced motion, and an idle console that redraws nothing. Snapshots in
//! `tests/snapshots/shell/`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rustdrive_tui::keys::Key;
use rustdrive_tui::remote::fake::FakeRemote;
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::theme::Theme;
use rustdrive_tui::{StartAt, app};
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

struct Options {
    size: Size,
    reduced_motion: bool,
    animations: bool,
    settings: Option<PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            size: Size::new(160, 48),
            reduced_motion: true,
            animations: false,
            settings: None,
        }
    }
}

fn start(tokio: &tokio::runtime::Runtime, options: Options) -> Runtime {
    let session = Session::headless(options.size, termite::Theme::default()).unwrap();
    let (mut state, start) = app::signed_in(StartAt::Files);
    state.display.reduced_motion = options.reduced_motion;
    let remote = Arc::new(FakeRemote::demo()) as Arc<dyn rustdrive_tui::remote::Remote>;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone())
        .unwrap()
        .with_settings(options.settings)
        .with_animations(options.animations)
        .unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    runtime
}

fn snapshot(runtime: &mut Runtime, name: &str) {
    let snapshots = Snapshots::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/snapshots/shell"
    ));
    snapshots.assert(&mut runtime.draw().unwrap(), name);
}

/// The cell of the first `needle` on a row below `from`, as (column, row).
fn find(runtime: &mut Runtime, needle: &str, from: usize) -> (u16, u16) {
    let text = runtime.screen_text().unwrap();
    for (row, line) in text.lines().enumerate().skip(from) {
        if let Some(byte) = line.find(needle) {
            let column = line[..byte].chars().count();
            return (u16::try_from(column).unwrap(), u16::try_from(row).unwrap());
        }
    }
    panic!("{needle:?} is not on the screen:\n{text}");
}

#[test]
fn the_shell_at_80_and_160_columns() {
    let tokio = tokio();
    let mut wide = start(&tokio, Options::default());
    let text = wide.screen_text().unwrap();
    assert!(text.contains("◆ rustdrive"), "{text}");
    assert!(
        text.contains("SECTIONS"),
        "the sidebar shows from 100 columns:\n{text}"
    );
    snapshot(&mut wide, "files_160x48");

    let mut narrow = start(
        &tokio,
        Options {
            size: Size::new(80, 24),
            ..Options::default()
        },
    );
    let text = narrow.screen_text().unwrap();
    assert!(
        !text.contains("SECTIONS"),
        "no sidebar under 100 columns:\n{text}"
    );
    assert!(text.contains("2 Files"), "{text}");
    snapshot(&mut narrow, "files_80x24");
}

#[test]
fn clicks_open_sections_sub_tabs_and_sidebar_entries() {
    let tokio = tokio();
    let mut runtime = start(&tokio, Options::default());
    let (column, row) = find(&mut runtime, "3 Activity", 0);
    assert_eq!(row, 1, "the section tabs sit under the top bar");
    runtime.click(column + 2, row).unwrap();
    runtime.settle(SETTLE).unwrap();
    assert_eq!(runtime.state().page(), ScreenId::Activity);

    let (column, row) = find(&mut runtime, "2 Files", 3);
    runtime.click(column + 2, row).unwrap();
    runtime.settle(SETTLE).unwrap();
    assert_eq!(runtime.state().page(), ScreenId::Browser, "a sidebar entry");

    let (column, row) = find(&mut runtime, "Transfers", 3);
    runtime.click(column + 1, row).unwrap();
    runtime.settle(SETTLE).unwrap();
    assert_eq!(runtime.state().page(), ScreenId::Queue, "a sub-tab");
}

#[test]
fn the_help_overlay_lists_the_keys_and_any_key_closes_it() {
    let tokio = tokio();
    let mut runtime = start(&tokio, Options::default());
    runtime.press(Key::Char('?')).unwrap();
    let text = runtime.screen_text().unwrap();
    assert!(runtime.state().help);
    assert!(text.contains("Next theme"), "{text}");
    assert!(text.contains("Toggle the sidebar"), "{text}");
    // A member's help on Files names no admin action (K17).
    assert!(!text.contains("Verify the audit log"), "{text}");
    assert!(!text.contains("drive.admin"), "{text}");
    assert!(text.contains("Nothing on this screen."), "{text}");
    snapshot(&mut runtime, "help");
    runtime.press(Key::Char('j')).unwrap();
    assert!(!runtime.state().help);
    assert_eq!(
        runtime.state().browser.cursor,
        0,
        "the closing key does nothing else"
    );
}

#[test]
fn ctrl_b_toggles_the_sidebar() {
    let tokio = tokio();
    let mut runtime = start(&tokio, Options::default());
    runtime.press(Key::Ctrl('b')).unwrap();
    assert!(!runtime.screen_text().unwrap().contains("SECTIONS"));
    runtime.press(Key::Ctrl('b')).unwrap();
    assert!(runtime.screen_text().unwrap().contains("SECTIONS"));
}

#[test]
fn ctrl_t_cycles_the_theme_saves_it_and_its_toast_expires() {
    let tokio = tokio();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rustdrive/tui.toml");
    let mut runtime = start(
        &tokio,
        Options {
            settings: Some(path.clone()),
            ..Options::default()
        },
    );
    let first = runtime.state().display.theme;
    runtime.press(Key::Ctrl('t')).unwrap();
    let theme = runtime.state().display.theme;
    assert_eq!(theme, first.next());
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(
        saved.contains(&format!("theme = \"{}\"", theme.name())),
        "{saved}"
    );
    let toast = runtime
        .state()
        .toasts
        .visible()
        .last()
        .cloned()
        .expect("a toast");
    assert!(runtime.screen_text().unwrap().contains(&toast.text));
    runtime.advance(Duration::from_secs(5)).unwrap();
    assert!(
        runtime.state().toasts.visible().is_empty(),
        "info toasts last 4 s"
    );
    assert!(!runtime.screen_text().unwrap().contains(&toast.text));
    assert_ne!(Theme::HighContrast.next(), Theme::HighContrast);
}

/// The screen the frame after `]` switches from Browser to Transfers, and once settled.
fn frames_of_a_switch(reduced_motion: bool) -> (String, String) {
    let tokio = tokio();
    let mut runtime = start(
        &tokio,
        Options {
            reduced_motion,
            animations: true,
            ..Options::default()
        },
    );
    runtime.press(Key::Char(']')).unwrap();
    let first = runtime.screen_text().unwrap();
    runtime.advance(Duration::from_millis(400)).unwrap();
    (first, runtime.screen_text().unwrap())
}

#[test]
fn a_page_slides_in_unless_motion_is_reduced() {
    let (first, settled) = frames_of_a_switch(true);
    assert_eq!(first, settled, "reduced motion has no intermediate frame");
    let (first, settled) = frames_of_a_switch(false);
    assert_ne!(first, settled, "the first frame is mid-slide");
}

#[test]
fn hyperlinks_follow_no_links() {
    let tokio = tokio();
    let mut runtime = start(&tokio, Options::default());
    assert!(runtime.state().display.links);
    assert!(runtime.session_mut().hyperlinks().unwrap());

    let session = Session::headless(Size::new(80, 24), termite::Theme::default()).unwrap();
    let (mut state, _) = app::signed_in(StartAt::Files);
    state.display.links = false;
    let remote = Arc::new(FakeRemote::demo()) as Arc<dyn rustdrive_tui::remote::Remote>;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    assert!(!runtime.session_mut().hyperlinks().unwrap(), "--no-links");
}

#[test]
fn an_idle_console_redraws_nothing() {
    let tokio = tokio();
    let mut runtime = start(&tokio, Options::default());
    runtime.advance(Duration::from_millis(300)).unwrap();
    runtime.settle(SETTLE).unwrap();
    let submits = runtime.submits();
    // Long enough to cross several 5 s throughput buckets of Home's sparklines.
    runtime.advance(Duration::from_secs(12)).unwrap();
    assert_eq!(
        runtime.submits(),
        submits,
        "ticks that change nothing submit nothing"
    );
    runtime.press(Key::Char('j')).unwrap();
    assert_eq!(runtime.submits(), submits + 1);
}
