//! Replay tests of the preview modal (task 3.3): `p` on a Markdown file renders its headings,
//! list and code block; on a binary file only its metadata and annotations show, and its
//! content is never downloaded.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_tui::keys::Key;
use rustdrive_tui::remote::fake::{Call, FakeRemote};
use rustdrive_tui::remote::{AnnotationRow, RemoteError};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::preview::TEXT_LIMIT;
use rustdrive_tui::state::Level;
use rustdrive_tui::{StartAt, app};
use termite::testing::Snapshots;
use termite::{Session, Size, Theme};

const SETTLE: Duration = Duration::from_secs(10);

const GUIDE: &str = "# Field guide

Read this **first**.

## Steps

- Install the client
- Sign in

```sh
rustdrive login
```
";

fn snapshots() -> Snapshots {
    Snapshots::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/snapshots/preview"
    ))
}

fn tokio() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn start(fake: &Arc<FakeRemote>, tokio: &tokio::runtime::Runtime) -> Runtime {
    let session = Session::headless(Size::new(80, 24), Theme::default()).unwrap();
    let (state, start) = app::signed_in(StartAt::Files);
    let remote = Arc::clone(fake) as Arc<dyn rustdrive_tui::remote::Remote>;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    runtime
}

fn press(runtime: &mut Runtime, keys: &[Key]) {
    for key in keys {
        runtime.press(*key).unwrap();
        runtime.settle(SETTLE).unwrap();
    }
}

struct Drive {
    fake: Arc<FakeRemote>,
    guide: uuid::Uuid,
    photo: uuid::Uuid,
}

/// A drive listing `guide.md` (Markdown), then `photo.jpg` (binary, with metadata and an
/// annotation), then `huge.log` (text over the preview limit).
fn drive() -> Drive {
    let fake = FakeRemote::with_root("My Drive");
    let root = fake.root_id();
    let guide = fake.add_file(root, "guide.md", 1);
    fake.set_content(guide, "text/markdown", GUIDE.as_bytes());
    let photo = fake.add_file(root, "photo.jpg", 1);
    fake.set_content(photo, "image/jpeg", &[0xff, 0xd8, 0xff, 0xe0, 0x00]);
    fake.add_metadata(
        photo,
        "exif",
        "{\n  \"camera\": \"X100V\",\n  \"iso\": 160\n}",
    );
    fake.add_annotation(
        photo,
        AnnotationRow {
            author: "alice".into(),
            anchor: "page 1".into(),
            text: "crop the left edge".into(),
            resolved: false,
        },
    );
    let huge = fake.add_file(root, "huge.log", 1);
    let big = vec![b'x'; usize::try_from(TEXT_LIMIT).unwrap() + 1];
    fake.set_content(huge, "text/plain", &big);
    Drive {
        fake: Arc::new(fake),
        guide,
        photo,
    }
}

#[test]
fn a_markdown_file_renders_headings_lists_and_code() {
    let tokio = tokio();
    let drive = drive();
    let mut runtime = start(&drive.fake, &tokio);
    press(&mut runtime, &[Key::Char('p')]);
    assert_eq!(runtime.state().modal, Some(ScreenId::Preview));
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Preview: guide.md"), "{text}");
    assert!(text.contains("Field guide"), "{text}");
    assert!(
        !text.contains("# Field guide"),
        "the heading is rendered: {text}"
    );
    assert!(text.contains("Install the client"), "{text}");
    assert!(text.contains("rustdrive login"), "{text}");
    assert!(!text.contains("```"), "the code fence is rendered: {text}");
    assert!(
        drive.fake.calls().contains(&Call::ReadText(drive.guide)),
        "{:?}",
        drive.fake.calls()
    );
    snapshots().assert(&mut runtime.draw().unwrap(), "markdown");
    press(&mut runtime, &[Key::Esc]);
    assert_eq!(runtime.state().modal, None);
}

#[test]
fn a_binary_file_shows_metadata_and_annotations_only() {
    let tokio = tokio();
    let drive = drive();
    let mut runtime = start(&drive.fake, &tokio);
    press(&mut runtime, &[Key::Char('j'), Key::Char('p')]);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Preview: photo.jpg"), "{text}");
    assert!(text.contains("image/jpeg, 5 bytes"), "{text}");
    assert!(text.contains("Binary file: metadata only."), "{text}");
    assert!(text.contains("\"camera\": \"X100V\""), "{text}");
    assert!(text.contains("alice  page 1  crop the left edge"), "{text}");
    assert!(
        !drive.fake.calls().contains(&Call::ReadText(drive.photo)),
        "binary content is never downloaded"
    );
    snapshots().assert(&mut runtime.draw().unwrap(), "binary");
}

#[test]
fn text_over_the_limit_is_not_downloaded() {
    let tokio = tokio();
    let drive = drive();
    let mut runtime = start(&drive.fake, &tokio);
    press(&mut runtime, &[Key::Char('G'), Key::Char('p')]);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Preview: huge.log"), "{text}");
    assert!(
        text.contains("Too large to preview (over 256 KiB): metadata only."),
        "{text}"
    );
    let reads = drive.fake.calls();
    assert!(
        !reads.iter().any(|c| matches!(c, Call::ReadText(_))),
        "{reads:?}"
    );
}

#[test]
fn an_unavailable_server_is_a_warning_shown_in_the_modal() {
    let tokio = tokio();
    let drive = drive();
    drive.fake.fail(
        Call::FileDetails(drive.guide),
        RemoteError::Unavailable { retry_after: None },
    );
    let mut runtime = start(&drive.fake, &tokio);
    press(&mut runtime, &[Key::Char('p')]);
    let notice = runtime.state().notice.clone().expect("a notice");
    assert_eq!(notice.level, Level::Warning);
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("Could not load the preview: service unavailable; try again"),
        "{text}"
    );
    // Retrying once the service is back loads the preview.
    drive.fake.recover(&Call::FileDetails(drive.guide));
    press(&mut runtime, &[Key::Esc, Key::Char('p')]);
    assert!(runtime.screen_text().unwrap().contains("Field guide"));
}

#[test]
fn annotations_that_cannot_be_listed_leave_the_rest_of_the_preview() {
    let tokio = tokio();
    let drive = drive();
    drive.fake.fail(
        Call::Annotations(drive.photo),
        RemoteError::Forbidden {
            message: "no annotation access".into(),
        },
    );
    let mut runtime = start(&drive.fake, &tokio);
    press(&mut runtime, &[Key::Char('j'), Key::Char('p')]);
    let text = runtime.screen_text().unwrap();
    assert!(!text.contains("Could not load the preview"), "{text}");
    assert!(runtime.state().notice.is_none(), "{text}");
    assert!(text.contains("\"camera\": \"X100V\""), "{text}");
    assert!(
        text.contains("annotations unavailable: permission denied: no annotation access"),
        "{text}"
    );
    assert!(!text.contains("crop the left edge"), "{text}");
}
