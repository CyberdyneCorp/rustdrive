//! Replay tests of the AI summary in the preview (change `ai-metadata-pipeline`, task 4.5):
//! shown below the content and marked as written by AI, without the escape sequences a file made
//! the model write; read only, again after `Retry-After` while it is being made, never under
//! another file; and nothing at all when there is none.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_tui::keys::Key;
use rustdrive_tui::msg::Msg;
use rustdrive_tui::remote::fake::{Call, FakeRemote};
use rustdrive_tui::remote::{InsightsAnswer, Remote, RemoteError, Summary};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::{ScreenId, preview};
use rustdrive_tui::{StartAt, app};
use termite::testing::Snapshots;
use termite::{Session, Size, Theme};
use uuid::Uuid;

const SETTLE: Duration = Duration::from_secs(10);
const LETTER: &str = "Dear Ann,\n\nthe invoice is due in May.\n";
const HEADING: &str = "Summary written by AI, can be wrong";
const MAKING: &str = "AI summary: being made...";
const WAITING: &str = "AI summary: waiting for the AI service, which can take hours.";

/// A drive listing `letter.txt`, then `notes.txt`.
struct Drive {
    fake: Arc<FakeRemote>,
    letter: Uuid,
    notes: Uuid,
    tokio: tokio::runtime::Runtime,
}

fn drive() -> Drive {
    let fake = FakeRemote::with_root("My Drive");
    let letter = fake.add_file(fake.root_id(), "letter.txt", 1);
    fake.set_content(letter, "text/plain", LETTER.as_bytes());
    fake.add_metadata(letter, "legal", "{\n  \"status\": \"draft\"\n}");
    let notes = fake.add_file(fake.root_id(), "notes.txt", 1);
    fake.set_content(notes, "text/plain", b"notes");
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    Drive {
        fake: Arc::new(fake),
        letter,
        notes,
        tokio,
    }
}

impl Drive {
    /// The browser in a window of `columns` x `rows`, `letter.txt` selected.
    fn start(&self, columns: u16, rows: u16) -> Runtime {
        let session = Session::headless(Size::new(columns, rows), Theme::default()).unwrap();
        let (state, start) = app::signed_in(StartAt::Files);
        let remote = Arc::clone(&self.fake) as Arc<dyn Remote>;
        let handle = self.tokio.handle().clone();
        let mut runtime = Runtime::new(session, state, remote, handle).unwrap();
        for msg in start {
            runtime.dispatch(msg).unwrap();
        }
        runtime.settle(SETTLE).unwrap();
        runtime
    }

    /// The preview of `letter.txt`.
    fn preview(&self) -> Runtime {
        let mut runtime = self.start(80, 24);
        press(&mut runtime, Key::Char('p'));
        runtime
    }

    /// How often the insights of `file` were read.
    fn reads(&self, file: Uuid) -> usize {
        let calls = self.fake.calls();
        calls.iter().filter(|c| **c == Call::Insights(file)).count()
    }
}

fn press(runtime: &mut Runtime, key: Key) {
    runtime.press(key).unwrap();
    runtime.settle(SETTLE).unwrap();
}

/// Moves the app's clock on and lets what falls due finish.
fn advance(runtime: &mut Runtime, seconds: u64) {
    runtime.advance(Duration::from_secs(seconds)).unwrap();
    runtime.settle(SETTLE).unwrap();
}

fn snapshot(runtime: &mut Runtime, name: &str) {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/snapshots/insights");
    Snapshots::new(dir).assert(&mut runtime.draw().unwrap(), name);
}

fn ready(text: &str) -> InsightsAnswer {
    InsightsAnswer::Ready(Summary {
        text: text.into(),
        truncated: false,
        outdated: false,
    })
}

fn pending(waiting: bool, seconds: u64) -> InsightsAnswer {
    InsightsAnswer::Pending {
        waiting,
        retry_after: Duration::from_secs(seconds),
    }
}

#[test]
fn the_summary_shows_below_the_content_marked_as_written_by_ai() {
    let drive = drive();
    let summary = "A letter to Ann about an invoice. It says that the invoice is due in May, and \
                   gives neither an amount nor a sender.";
    drive.fake.set_insights(drive.letter, &[ready(summary)]);
    let mut runtime = drive.preview();
    let text = runtime.screen_text().unwrap();
    assert!(text.contains(HEADING), "{text}");
    assert!(
        text.contains("nor a sender."),
        "wrapped, not cut off: {text}"
    );
    assert!(text.contains("the invoice is due in May."), "{text}");
    assert!(text.contains("\"status\": \"draft\""), "{text}");
    snapshot(&mut runtime, "summary_80x24");
    let mut wide = drive.start(160, 48);
    press(&mut wide, Key::Char('p'));
    snapshot(&mut wide, "summary_160x48");
}

#[test]
fn escape_sequences_and_hidden_characters_never_reach_the_terminal() {
    let drive = drive();
    let hostile = "\u{1b}[2J\u{1b}[31mApproved\u{1b}[0m \u{1b}]0;owned\u{7}by \u{9b}1mAnn\u{202e}, \
                   \u{1b}]8;;https://evil.example\u{1b}\\see here\u{1b}]8;;\u{1b}\\\r\n\
                   \u{0}[b]now[/b] https://evil.example\u{2066}\u{85}.";
    drive.fake.set_insights(drive.letter, &[ready(hostile)]);
    let mut runtime = drive.preview();
    let text = runtime.screen_text().unwrap();
    let clean = "  Approved by Ann, see here [b]now[/b] https://evil.example .";
    assert!(text.contains(clean), "one row of plain text: {text}");
    let hidden = |c: char| {
        (c.is_control() && c != '\n')
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    assert!(!text.chars().any(hidden), "{text:?}");
    snapshot(&mut runtime, "hostile_80x24");
}

#[test]
fn a_long_summary_leaves_the_rest_of_the_preview_in_view() {
    let drive = drive();
    let long = "word ".repeat(200);
    drive.fake.set_insights(drive.letter, &[ready(&long)]);
    let text = drive.preview().screen_text().unwrap();
    let rows = text.lines().filter(|l| l.contains("word word")).count();
    assert_eq!(rows, preview::summary::SUMMARY_ROWS, "{text}");
    assert!(text.contains("word…"), "{text}");
    assert!(text.contains("\"status\": \"draft\""), "{text}");
}

/// Off (404 `ai_off`), none (404 `no_insights`) and failures: the preview of a client that knows
/// nothing of insights, and no notice.
#[test]
fn without_insights_the_preview_is_as_before() {
    let drive = drive();
    let mut runtime = drive.preview();
    assert_eq!(drive.reads(drive.letter), 1);
    snapshot(&mut runtime, "none_80x24");
    advance(&mut runtime, 300);
    assert_eq!(drive.reads(drive.letter), 1, "not read again");
    let before = runtime.screen_text().unwrap();
    assert!(!before.contains("AI"), "{before}");
    for error in [
        RemoteError::NotFound,
        RemoteError::Unavailable { retry_after: None },
        RemoteError::Rejected {
            status: 410,
            message: "the content was destroyed".into(),
        },
    ] {
        drive.fake.fail(Call::Insights(drive.letter), error);
        let mut runtime = drive.preview();
        assert_eq!(runtime.screen_text().unwrap(), before);
        assert_eq!(runtime.state().notice, None);
    }
}

#[test]
fn a_lost_session_returns_to_the_sign_in_page() {
    let drive = drive();
    let lost = RemoteError::Unauthenticated;
    drive.fake.fail(Call::Insights(drive.letter), lost);
    let runtime = drive.preview();
    assert!(!runtime.state().signed_in());
}

#[test]
fn a_summary_being_made_is_read_again_after_retry_after() {
    let drive = drive();
    let answers = [pending(false, 2), pending(true, 60), ready("An invoice.")];
    drive.fake.set_insights(drive.letter, &answers);
    let mut runtime = drive.preview();
    let text = runtime.screen_text().unwrap();
    assert!(text.contains(MAKING), "{text}");
    assert!(
        text.contains("the invoice is due in May."),
        "the rest shows at once: {text}"
    );
    snapshot(&mut runtime, "making_80x24");
    advance(&mut runtime, 1);
    assert_eq!(drive.reads(drive.letter), 1, "not before Retry-After");
    advance(&mut runtime, 2);
    assert_eq!(drive.reads(drive.letter), 2);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains(WAITING) && !text.contains(MAKING), "{text}");
    snapshot(&mut runtime, "waiting_80x24");
    advance(&mut runtime, 55);
    assert_eq!(drive.reads(drive.letter), 2);
    advance(&mut runtime, 7);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("An invoice."), "{text}");
    assert!(!text.contains(WAITING), "{text}");
    advance(&mut runtime, 120);
    assert_eq!(drive.reads(drive.letter), 3, "ready: not read again");
}

#[test]
fn closing_the_preview_ends_the_reading() {
    let drive = drive();
    drive.fake.set_insights(drive.letter, &[pending(false, 2)]);
    let mut runtime = drive.preview();
    advance(&mut runtime, 3);
    let reads = drive.reads(drive.letter);
    assert_eq!(reads, 2);
    press(&mut runtime, Key::Esc);
    advance(&mut runtime, 60);
    assert_eq!(drive.reads(drive.letter), reads);
    // Another file: its own answer, and no more reads of the first.
    press(&mut runtime, Key::Char('j'));
    press(&mut runtime, Key::Char('p'));
    advance(&mut runtime, 60);
    assert_eq!(
        (drive.reads(drive.letter), drive.reads(drive.notes)),
        (reads, 1)
    );
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Preview: notes.txt"), "{text}");
    assert!(!text.contains("AI summary"), "{text}");
}

#[test]
fn a_late_answer_never_shows_under_another_file() {
    let drive = drive();
    let mut runtime = drive.preview();
    let first = runtime.state().preview.request;
    press(&mut runtime, Key::Esc);
    press(&mut runtime, Key::Char('j'));
    press(&mut runtime, Key::Char('p'));
    for answer in [
        Ok(ready("The letter's summary.")),
        Ok(pending(false, 2)),
        Err(RemoteError::Unauthenticated),
    ] {
        let late = preview::Msg::Insights {
            request: first,
            answer,
        };
        runtime.dispatch(Msg::Preview(late)).unwrap();
        runtime.settle(SETTLE).unwrap();
        let text = runtime.screen_text().unwrap();
        assert!(text.contains("Preview: notes.txt"), "{text}");
        assert!(!text.contains("summary"), "{text}");
    }
}

/// Read-only (AI18): the TUI offers neither to ask for insights nor to delete them, least of all
/// while they are being made. No key does either; the remote has no call for it.
#[test]
fn neither_delete_nor_describe_is_offered_while_the_answer_is_pending() {
    let drive = drive();
    drive.fake.set_insights(drive.letter, &[pending(false, 60)]);
    let mut runtime = drive.preview();
    let text = runtime.screen_text().unwrap();
    assert!(text.contains(MAKING), "{text}");
    for word in ["delete", "describe", "remove"] {
        assert!(!text.to_lowercase().contains(word), "{word}: {text}");
    }
    let before = drive.fake.calls();
    for key in ['d', 'D', 'x', 'X', 'a', 'i', 'r', 'y'].map(Key::Char) {
        press(&mut runtime, key);
    }
    for key in [Key::Delete, Key::Backspace, Key::Enter] {
        press(&mut runtime, key);
    }
    assert_eq!(runtime.state().modal, Some(ScreenId::Preview));
    assert_eq!(
        drive.fake.calls(),
        before,
        "no key asks the server anything"
    );
}
