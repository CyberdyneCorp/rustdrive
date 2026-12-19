//! Replay tests of the preview modal (task 3.3): `p` on a Markdown file renders its headings,
//! list and code block; on a binary file only its metadata and annotations show, and its
//! content is never downloaded. A WebP, a GIF and a picture over the inline limit show the
//! server's thumbnail instead (thumbnails task 5.4), in cells, not with `--images off`, and not
//! for a file that has none.
//!
//! Set `RUSTDRIVE_TUI_SHOTS=<dir>` to also write the thumbnail frames there as SVG.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_tui::keys::Key;
use rustdrive_tui::remote::fake::{Call, FakeRemote};
use rustdrive_tui::remote::{AnnotationRow, RemoteError};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::preview::{IMAGE_LIMIT, TEXT_LIMIT, THUMBNAIL_RETRIES};
use rustdrive_tui::state::{Images, Level};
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

/// A drive listing `guide.md` (Markdown), then `photos.zip` (binary, with metadata and an
/// annotation), then `huge.log` (text over the preview limit).
fn drive() -> Drive {
    let fake = FakeRemote::with_root("My Drive");
    let root = fake.root_id();
    let guide = fake.add_file(root, "guide.md", 1);
    fake.set_content(guide, "text/markdown", GUIDE.as_bytes());
    let photo = fake.add_file(root, "photos.zip", 1);
    fake.set_content(photo, "application/zip", &[0x50, 0x4b, 0x03, 0x04, 0x00]);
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
    assert!(text.contains("Preview: photos.zip"), "{text}");
    assert!(text.contains("application/zip, 5 bytes"), "{text}");
    assert!(text.contains("Binary file: metadata only."), "{text}");
    assert!(text.contains("\"camera\": \"X100V\""), "{text}");
    assert!(text.contains("alice  page 1  crop the left edge"), "{text}");
    let calls = drive.fake.calls();
    assert!(
        !calls.contains(&Call::ReadText(drive.photo))
            && !calls.contains(&Call::ReadBytes(drive.photo)),
        "binary content is never downloaded: {calls:?}"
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

/// A 1×1 PNG.
const PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0,
    0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 218, 99, 252, 207, 192, 80, 15, 0, 4,
    133, 1, 128, 132, 169, 140, 33, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

/// The preview of a PNG with `--images <images>`.
fn image_preview(images: Images) -> String {
    let tokio = tokio();
    let fake = FakeRemote::with_root("My Drive");
    let dot = fake.add_file(fake.root_id(), "dot.png", 1);
    fake.set_content(dot, "image/png", PNG);
    let session = Session::headless(Size::new(80, 24), Theme::default()).unwrap();
    let (mut state, start) = app::signed_in(StartAt::Files);
    state.display.images = images;
    let remote = Arc::new(fake) as Arc<dyn rustdrive_tui::remote::Remote>;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    press(&mut runtime, &[Key::Char('p')]);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Preview: dot.png"), "{text}");
    if images == Images::Cells {
        snapshots().assert(&mut runtime.draw().unwrap(), "image_cells");
    }
    text
}

#[test]
fn an_image_shows_inline_in_cells_unless_images_are_off() {
    let cells = image_preview(Images::Cells);
    assert!(!cells.contains("Binary file"), "{cells}");
    assert!(cells.contains("Metadata"), "{cells}");
    let off = image_preview(Images::Off);
    assert!(off.contains("Binary file: metadata only."), "{off}");
}

// Thumbnails (thumbnails-previews task 5.4): a file not shown inline shows the server's reduced
// picture, marked as reduced, and its original is never downloaded.

/// A 64×32 landscape (sky, sun, hill) as PNG: what a thumbnail answer carries here.
fn landscape() -> Vec<u8> {
    const WIDTH: u32 = 64;
    const HEIGHT: u32 = 32;
    let mut pixels = Vec::new();
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            pixels.extend_from_slice(&landscape_pixel(x, y));
        }
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, WIDTH, HEIGHT);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&pixels).unwrap();
    writer.finish().unwrap();
    out
}

fn landscape_pixel(x: u32, y: u32) -> [u8; 3] {
    let (dx, dy) = (x.abs_diff(46), y.abs_diff(9));
    let hill = 22 + (x.abs_diff(20) * x.abs_diff(20)) / 60;
    if dx * dx + dy * dy <= 25 {
        [250, 204, 21]
    } else if y >= hill.min(31) {
        [34, 139 - u8::try_from(y).unwrap(), 34]
    } else {
        let shade = u8::try_from(y * 4).unwrap();
        [70 + shade, 130 + shade, 230]
    }
}

struct Pictures {
    fake: Arc<FakeRemote>,
    webp: uuid::Uuid,
    gif: uuid::Uuid,
    large: uuid::Uuid,
    refused: uuid::Uuid,
    plain: uuid::Uuid,
}

/// A drive listing `photo.webp` (with a thumbnail and a camera's metadata), `anim.gif` (with a
/// thumbnail), `large.png` (over the inline limit, with a thumbnail), `damaged.gif` (offered,
/// but the decoder refused it) and `old.gif` (none offered, as with thumbnails off).
fn pictures() -> Pictures {
    let fake = FakeRemote::with_root("My Drive");
    let root = fake.root_id();
    let picture = landscape();
    let file = |name, mime, bytes: &[u8]| {
        let id = fake.add_file(root, name, 1);
        fake.set_content(id, mime, bytes);
        id
    };
    let webp = file("photo.webp", "image/webp", b"RIFF\0\0\0\0WEBPVP8 ");
    fake.set_thumbnail(webp, Some(&picture));
    fake.add_metadata(webp, "exif", "{\n  \"camera\": \"X100V\"\n}");
    let gif = file("anim.gif", "image/gif", b"GIF89a");
    fake.set_thumbnail(gif, Some(&picture));
    let over = vec![0; usize::try_from(IMAGE_LIMIT).unwrap() + 1];
    let large = file("large.png", "image/png", &over);
    fake.set_thumbnail(large, Some(&picture));
    let refused = file("damaged.gif", "image/gif", b"GIF89a");
    fake.set_thumbnail(refused, None);
    let plain = file("old.gif", "image/gif", b"GIF89a");
    Pictures {
        fake: Arc::new(fake),
        webp,
        gif,
        large,
        refused,
        plain,
    }
}

/// Opens the preview of the `row`th file of the listing (0 is the first) with `--images
/// <images>`.
fn preview_row(
    fake: &Arc<FakeRemote>,
    tokio: &tokio::runtime::Runtime,
    images: Images,
    size: Size,
    row: usize,
) -> Runtime {
    let session = Session::headless(size, Theme::default()).unwrap();
    let (mut state, start) = app::signed_in(StartAt::Files);
    state.display.images = images;
    let remote = Arc::clone(fake) as Arc<dyn rustdrive_tui::remote::Remote>;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    let mut keys = vec![Key::Char('j'); row];
    keys.push(Key::Char('p'));
    press(&mut runtime, &keys);
    runtime
}

fn shot(runtime: &mut Runtime, name: &str) {
    let mut frame = runtime.draw().unwrap();
    if let Ok(dir) = std::env::var("RUSTDRIVE_TUI_SHOTS") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(format!("{dir}/preview-{name}.svg"), frame.snapshot_svg()).unwrap();
    }
    snapshots().assert(&mut frame, name);
}

fn reads_of(fake: &FakeRemote, file: uuid::Uuid) -> (usize, bool) {
    let calls = fake.calls();
    let thumbnails = calls
        .iter()
        .filter(|c| **c == Call::Thumbnail(file))
        .count();
    let original = calls
        .iter()
        .any(|c| matches!(c, Call::ReadBytes(f) | Call::ReadText(f) if *f == file));
    (thumbnails, original)
}

#[test]
fn a_webp_shows_its_thumbnail_in_cells_marked_as_reduced() {
    let tokio = tokio();
    let drive = pictures();
    let mut runtime = preview_row(&drive.fake, &tokio, Images::Cells, Size::new(80, 24), 0);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Preview: photo.webp"), "{text}");
    assert!(
        text.contains("Reduced picture (64×32), not the original."),
        "{text}"
    );
    assert!(text.contains("\"camera\": \"X100V\""), "{text}");
    assert!(!text.contains("Binary file"), "{text}");
    assert_eq!(reads_of(&drive.fake, drive.webp), (1, false));
    // The fourth row of the modal (name, type, the mark, then the picture) is the image, drawn
    // in cells with the file's name as its alternative text.
    let key = ScreenId::Preview.key_base() + 4;
    let image = runtime
        .session_mut()
        .image_state(key)
        .unwrap()
        .expect("an image");
    assert_eq!((image.alt.as_str(), image.graphics), ("photo.webp", false));
    assert_eq!(image.image, [64, 32]);
    shot(&mut runtime, "thumbnail_cells");
    let mut wide = preview_row(&drive.fake, &tokio, Images::Cells, Size::new(160, 48), 0);
    shot(&mut wide, "thumbnail_cells_160x48");
}

#[test]
fn a_gif_and_a_picture_over_the_inline_limit_show_their_thumbnail() {
    let tokio = tokio();
    let drive = pictures();
    for (row, file, name) in [(1, drive.gif, "anim.gif"), (2, drive.large, "large.png")] {
        let mut runtime = preview_row(&drive.fake, &tokio, Images::Cells, Size::new(80, 24), row);
        let text = runtime.screen_text().unwrap();
        assert!(text.contains(&format!("Preview: {name}")), "{text}");
        assert!(text.contains("Reduced picture (64×32)"), "{text}");
        assert_eq!(reads_of(&drive.fake, file), (1, false), "{name}");
    }
}

#[test]
fn with_images_off_no_thumbnail_is_asked_for() {
    let tokio = tokio();
    let drive = pictures();
    let mut runtime = preview_row(&drive.fake, &tokio, Images::Off, Size::new(80, 24), 0);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Binary file: metadata only."), "{text}");
    assert!(!text.contains("Reduced picture"), "{text}");
    assert_eq!(reads_of(&drive.fake, drive.webp), (0, false));
    shot(&mut runtime, "thumbnail_off");
}

#[test]
fn a_file_without_a_thumbnail_shows_metadata_only() {
    let tokio = tokio();
    let drive = pictures();
    let mut runtime = preview_row(&drive.fake, &tokio, Images::Cells, Size::new(80, 24), 3);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Preview: damaged.gif"), "{text}");
    assert!(text.contains("Binary file: metadata only."), "{text}");
    assert_eq!(reads_of(&drive.fake, drive.refused), (1, false));
    shot(&mut runtime, "no_thumbnail");
    // Not offered at all (`hasThumbnail` false): not even asked for.
    let mut runtime = preview_row(&drive.fake, &tokio, Images::Cells, Size::new(80, 24), 4);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Preview: old.gif"), "{text}");
    assert!(text.contains("Binary file: metadata only."), "{text}");
    assert_eq!(reads_of(&drive.fake, drive.plain), (0, false));
}

#[test]
fn a_thumbnail_being_made_shows_once_it_is_ready() {
    let tokio = tokio();
    let drive = pictures();
    drive
        .fake
        .delay_thumbnail(drive.webp, 2, Duration::from_millis(20));
    let mut runtime = preview_row(&drive.fake, &tokio, Images::Cells, Size::new(80, 24), 0);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Reduced picture (64×32)"), "{text}");
    assert_eq!(reads_of(&drive.fake, drive.webp), (3, false));
}

#[test]
fn a_thumbnail_still_being_made_is_given_up_with_metadata_shown() {
    let tokio = tokio();
    let drive = pictures();
    drive
        .fake
        .delay_thumbnail(drive.gif, 100, Duration::from_millis(5));
    let mut runtime = preview_row(&drive.fake, &tokio, Images::Cells, Size::new(80, 24), 1);
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("The reduced picture is not ready yet: metadata only."),
        "{text}"
    );
    let asks = usize::try_from(THUMBNAIL_RETRIES).unwrap() + 1;
    assert_eq!(reads_of(&drive.fake, drive.gif), (asks, false));
}
