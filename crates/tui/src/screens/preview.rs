//! The preview modal (task 3.3): a file's text, or its Markdown rendered with Termite's
//! Markdown widget, up to [`TEXT_LIMIT`] (decision D-4c.7 C9), then its metadata namespaces as
//! indented JSON and its annotations. Binary and larger files, folders and shortcuts show
//! metadata and annotations only. PNG and JPEG images up to [`IMAGE_LIMIT`] show inline
//! (task B.8): through the terminal's graphics protocol, else in half-block cells; `--images
//! cells` forces the cells and `--images off` shows metadata only.

use termite::{
    Image, ImageCellMode, ImageProtocol, ImageView, MarkdownDocument, MarkdownView, Node, Widget,
};
use uuid::Uuid;

use crate::cmd::Cmd as RootCmd;
use crate::keys::Action;
use crate::msg::Msg as RootMsg;
use crate::remote::{AnnotationRow, EntryKind, FileDetails, Remote, RemoteError, RemoteResult};
use crate::screens::{ScreenId, Target};
use crate::state::Images;

/// The largest text or Markdown file shown, the MCP default (C9).
pub const TEXT_LIMIT: u64 = 256 * 1024;

/// The largest image shown inline.
pub const IMAGE_LIMIT: u64 = 8 * 1024 * 1024;

/// Rows the text or Markdown takes, so metadata and annotations stay in view below it.
const TEXT_ROWS: u16 = 10;

/// MIME types besides `text/*` that are text.
const TEXT_TYPES: &[&str] = &[
    "application/json",
    "application/xml",
    "application/yaml",
    "application/x-yaml",
    "application/toml",
    "application/javascript",
    "application/x-sh",
];

/// File extensions that are text whatever MIME type the server recorded.
const TEXT_EXTENSIONS: &[&str] = &[
    "txt", "log", "csv", "json", "yaml", "yml", "toml", "xml", "rs", "py", "go", "ts", "js", "sh",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// The node the modal is open on.
    pub target: Option<Target>,
    /// The latest load. Only its reply is applied: a reply for a node closed since is stale.
    pub request: Request,
    pub loading: bool,
    pub preview: Option<Preview>,
    /// The last failure, shown inline until the next load.
    pub error: Option<RemoteError>,
    /// How images show (`--images`), set by the root.
    pub images: Images,
}

/// Numbers the preview's loads, so a late reply is recognised.
pub type Request = u64;

impl State {
    /// Clears the modal for a new session. The request counter moves on, so a reply to the
    /// old session's request never matches a request of the next one.
    pub fn forget(&mut self) {
        *self = Self {
            request: self.request + 1,
            ..Self::default()
        };
    }
}

/// Everything the modal shows about one node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    pub details: FileDetails,
    pub body: Body,
    /// The annotations, or why they could not be listed: that failure is shown in their place
    /// and the rest of the preview still shows.
    pub annotations: Result<Vec<AnnotationRow>, RemoteError>,
}

/// What stands where the content would be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    Markdown(String),
    Text(String),
    /// Text, but over [`TEXT_LIMIT`].
    TooLarge,
    /// A PNG or JPEG within [`IMAGE_LIMIT`], decoded.
    Image(Image),
    /// Not text: metadata only.
    Binary,
    /// A folder or shortcut has no content.
    NoContent,
}

/// How a file is shown, decided from its type, name and size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Markdown,
    Text,
    TooLarge,
    Image,
    Binary,
    NoContent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Action(Action),
    Failed(RemoteError),
    /// Sent by the root when the modal opens on `Target`.
    Open(Target),
    /// The answer to `request`, applied only if it is still the latest one.
    Reply {
        request: Request,
        reply: Reply,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Loaded(Box<Preview>),
    Failed(RemoteError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load {
        request: Request,
        file: Uuid,
        images: Images,
    },
}

pub fn update(state: &mut State, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Open(target) => open(state, target),
        Msg::Failed(error) => {
            state.loading = false;
            state.error = Some(error);
            Vec::new()
        }
        Msg::Reply { request, reply } if request == state.request => on_reply(state, reply),
        Msg::Reply { .. } | Msg::Action(_) => Vec::new(),
    }
}

fn open(state: &mut State, target: Target) -> Vec<RootCmd> {
    let request = state.request + 1;
    let file = target.id;
    *state = State {
        target: Some(target),
        request,
        loading: true,
        preview: None,
        error: None,
        images: state.images,
    };
    let images = state.images;
    vec![RootCmd::Preview(Cmd::Load {
        request,
        file,
        images,
    })]
}

fn on_reply(state: &mut State, reply: Reply) -> Vec<RootCmd> {
    match reply {
        Reply::Loaded(preview) => {
            state.loading = false;
            state.preview = Some(*preview);
            Vec::new()
        }
        // The root shows it and hands it back as `Msg::Failed`.
        Reply::Failed(error) => vec![RootCmd::Fail {
            screen: ScreenId::Preview,
            error,
        }],
    }
}

/// How `details` is shown: text kinds within [`TEXT_LIMIT`] as text, the rest by metadata.
pub fn classify(details: &FileDetails) -> Kind {
    if details.kind != EntryKind::File {
        return Kind::NoContent;
    }
    match text_kind(details.mime_type.as_deref(), &details.name) {
        Some(_) if details.size > TEXT_LIMIT => Kind::TooLarge,
        Some(kind) => kind,
        None if is_image(details.mime_type.as_deref(), &details.name)
            && details.size <= IMAGE_LIMIT =>
        {
            Kind::Image
        }
        None => Kind::Binary,
    }
}

/// A PNG or JPEG. A MIME type, when the file has one, decides alone, so a ZIP named `x.png` is
/// never downloaded; the extension decides only for a file without one.
fn is_image(mime_type: Option<&str>, name: &str) -> bool {
    let essence = mime_type
        .and_then(|m| m.split(';').next())
        .map(|m| m.trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty() && m != "application/octet-stream");
    if let Some(essence) = essence {
        return matches!(essence.as_str(), "image/png" | "image/jpeg");
    }
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(extension.as_str(), "png" | "jpg" | "jpeg")
}

fn text_kind(mime_type: Option<&str>, name: &str) -> Option<Kind> {
    let essence = mime_type
        .and_then(|m| m.split(';').next())
        .map(|m| m.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    if essence == "text/markdown" || extension == "md" || extension == "markdown" {
        Some(Kind::Markdown)
    } else if essence.starts_with("text/")
        || TEXT_TYPES.contains(&essence.as_str())
        || TEXT_EXTENSIONS.contains(&extension.as_str())
    {
        Some(Kind::Text)
    } else {
        None
    }
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> RootMsg {
    let Cmd::Load {
        request,
        file,
        images,
    } = cmd;
    let reply = match load(remote, file, images).await {
        Ok(preview) => Reply::Loaded(Box::new(preview)),
        Err(error) => Reply::Failed(error),
    };
    RootMsg::Preview(Msg::Reply { request, reply })
}

async fn load(remote: &dyn Remote, file: Uuid, images: Images) -> RemoteResult<Preview> {
    let details = remote.file_details(file).await?;
    let kind = classify(&details);
    let body = match kind {
        Kind::Markdown | Kind::Text => text_body(remote, &details, kind).await?,
        Kind::TooLarge => Body::TooLarge,
        Kind::Image if images != Images::Off => image_body(remote, &details).await?,
        Kind::Image | Kind::Binary => Body::Binary,
        Kind::NoContent => Body::NoContent,
    };
    let annotations = if details.kind == EntryKind::File {
        annotations(remote, file).await?
    } else {
        Ok(Vec::new())
    };
    Ok(Preview {
        details,
        body,
        annotations,
    })
}

/// The file's annotations; a failure other than a lost session is kept for display.
async fn annotations(
    remote: &dyn Remote,
    file: Uuid,
) -> RemoteResult<Result<Vec<AnnotationRow>, RemoteError>> {
    match remote.annotations(file).await {
        Err(RemoteError::Unauthenticated) => Err(RemoteError::Unauthenticated),
        listed => Ok(listed),
    }
}

/// The decoded image; bytes that do not decode are shown as binary.
async fn image_body(remote: &dyn Remote, details: &FileDetails) -> RemoteResult<Body> {
    let bytes = remote.read_bytes(details.id, IMAGE_LIMIT).await?;
    Ok(Image::decode(&bytes).map_or(Body::Binary, Body::Image))
}

/// The text of a file classified as text. An empty file needs no download; bytes that turn
/// out not to be UTF-8 are shown as binary.
async fn text_body(remote: &dyn Remote, details: &FileDetails, kind: Kind) -> RemoteResult<Body> {
    let text = if details.size == 0 {
        Some(String::new())
    } else {
        remote.read_text(details.id, TEXT_LIMIT).await?
    };
    Ok(match (text, kind) {
        (Some(text), Kind::Markdown) => Body::Markdown(text),
        (Some(text), _) => Body::Text(text),
        (None, _) => Body::Binary,
    })
}

pub fn view(state: &State) -> Node {
    let mut lines = Lines::new(ScreenId::Preview.key_base());
    let name = state.target.as_ref().map_or("", |t| t.name.as_str());
    lines.label(format!("Preview: {name}"));
    if let Some(error) = &state.error {
        lines.label(format!("Could not load the preview: {error}"));
    } else if state.loading {
        lines.label("Loading...");
    } else if let Some(preview) = &state.preview {
        preview_rows(&mut lines, preview, state.images);
    }
    lines.into_column()
}

fn preview_rows(lines: &mut Lines, preview: &Preview, images: Images) {
    let details = &preview.details;
    let mime = details.mime_type.as_deref().unwrap_or("unknown type");
    lines.label(format!("{mime}, {} bytes", details.size));
    body_rows(lines, &preview.body, images);
    lines.label("Metadata");
    if details.metadata.is_empty() {
        lines.label("  (none)");
    }
    for doc in &details.metadata {
        lines.label(format!("  {}:", doc.namespace));
        for line in doc.json.lines() {
            lines.label(format!("    {line}"));
        }
    }
    lines.label("Annotations");
    match &preview.annotations {
        Err(error) => lines.label(format!("  annotations unavailable: {error}")),
        Ok(annotations) if annotations.is_empty() => lines.label("  (none)"),
        Ok(annotations) => {
            for annotation in annotations {
                lines.label(annotation_row(annotation));
            }
        }
    }
}

fn body_rows(lines: &mut Lines, body: &Body, images: Images) {
    match body {
        Body::Markdown(source) => {
            let view = MarkdownView::new(MarkdownDocument::parse(source), TEXT_ROWS);
            lines.node(|key| Node::widget(key, Widget::markdown(view)).identified("markdown"));
        }
        Body::Text(text) => text_rows(lines, text),
        Body::TooLarge => lines.label(format!(
            "Too large to preview (over {} KiB): metadata only.",
            TEXT_LIMIT / 1024
        )),
        Body::Image(image) => {
            let protocol = match images {
                Images::Cells => ImageProtocol::Cells,
                Images::Auto | Images::Off => ImageProtocol::Auto,
            };
            let view = ImageView::new(image.clone())
                .with_fallback(ImageCellMode::HalfBlock)
                .with_protocol(protocol)
                .with_alt(format!("{}×{} image", image.width(), image.height()))
                .with_size(None, Some(TEXT_ROWS));
            lines.node(|key| Node::image(key, view).identified("image"));
        }
        Body::Binary => lines.label("Binary file: metadata only."),
        Body::NoContent => lines.label("No content to preview."),
    }
}

/// The first [`TEXT_ROWS`] lines of `text`, then how many more there are.
fn text_rows(lines: &mut Lines, text: &str) {
    let rows = usize::from(TEXT_ROWS);
    for line in text.lines().take(rows) {
        lines.label(line.to_owned());
    }
    let more = text.lines().count().saturating_sub(rows);
    if more > 0 {
        lines.label(format!("... {more} more lines"));
    }
}

fn annotation_row(annotation: &AnnotationRow) -> String {
    let resolved = if annotation.resolved {
        " (resolved)"
    } else {
        ""
    };
    format!(
        "  {}  {}  {}{resolved}",
        annotation.author, annotation.anchor, annotation.text
    )
}

/// The modal's rows, each with the next node key of this screen.
struct Lines {
    base: u64,
    rows: Vec<Node>,
}

impl Lines {
    fn new(base: u64) -> Self {
        Self {
            base,
            rows: Vec::new(),
        }
    }

    fn label(&mut self, text: impl Into<String>) {
        self.node(|key| Node::label(key, text));
    }

    fn node(&mut self, build: impl FnOnce(u64) -> Node) {
        let key = self.base + 1 + self.rows.len() as u64;
        self.rows.push(build(key));
    }

    fn into_column(self) -> Node {
        Node::column(self.base, self.rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(name: &str) -> Target {
        Target {
            id: Uuid::from_u128(7),
            name: name.into(),
            is_folder: false,
        }
    }

    fn details(name: &str, mime: Option<&str>, size: u64) -> FileDetails {
        FileDetails {
            id: Uuid::from_u128(7),
            name: name.into(),
            kind: EntryKind::File,
            mime_type: mime.map(Into::into),
            size,
            metadata: Vec::new(),
        }
    }

    fn loaded(body: Body) -> Reply {
        Reply::Loaded(Box::new(Preview {
            details: details("a.md", Some("text/markdown"), 4),
            body,
            annotations: Ok(Vec::new()),
        }))
    }

    #[test]
    fn opening_loads_the_node_and_forgets_the_previous_one() {
        let mut state = State {
            error: Some(RemoteError::NotFound),
            ..State::default()
        };
        let cmds = update(&mut state, Msg::Open(target("a.md")));
        assert_eq!(
            cmds,
            vec![RootCmd::Preview(Cmd::Load {
                request: 1,
                file: Uuid::from_u128(7),
                images: Images::Auto,
            })]
        );
        assert!(state.loading);
        assert_eq!((state.error, state.preview), (None, None));
    }

    #[test]
    fn only_the_reply_to_the_latest_load_is_applied() {
        let mut state = State::default();
        update(&mut state, Msg::Open(target("a.md")));
        update(&mut state, Msg::Open(target("b.md")));
        let late = Msg::Reply {
            request: 1,
            reply: loaded(Body::Text("old".into())),
        };
        assert_eq!(update(&mut state, late), []);
        assert!(state.loading);
        let current = Msg::Reply {
            request: 2,
            reply: loaded(Body::Markdown("# new".into())),
        };
        update(&mut state, current);
        assert!(!state.loading);
        assert_eq!(
            state.preview.map(|p| p.body),
            Some(Body::Markdown("# new".into()))
        );
    }

    #[test]
    fn a_current_failure_reaches_the_root_and_is_kept_inline() {
        let mut state = State::default();
        update(&mut state, Msg::Open(target("a.md")));
        let reply = Msg::Reply {
            request: 1,
            reply: Reply::Failed(RemoteError::NotFound),
        };
        assert_eq!(
            update(&mut state, reply),
            vec![RootCmd::Fail {
                screen: ScreenId::Preview,
                error: RemoteError::NotFound,
            }]
        );
        update(&mut state, Msg::Failed(RemoteError::NotFound));
        assert!(!state.loading);
        assert_eq!(state.error, Some(RemoteError::NotFound));
    }

    #[test]
    fn text_kinds_come_from_the_type_or_the_extension() {
        let kind = |name, mime, size| classify(&details(name, mime, size));
        assert_eq!(kind("a.md", None, 10), Kind::Markdown);
        assert_eq!(
            kind("notes", Some("text/markdown; charset=utf-8"), 10),
            Kind::Markdown
        );
        assert_eq!(kind("a.txt", Some("text/plain"), 10), Kind::Text);
        assert_eq!(kind("data", Some("application/json"), 10), Kind::Text);
        assert_eq!(
            kind("main.rs", Some("application/octet-stream"), 10),
            Kind::Text
        );
        assert_eq!(kind("photo.jpg", Some("image/jpeg"), 10), Kind::Image);
        assert_eq!(kind("shot.PNG", None, IMAGE_LIMIT), Kind::Image);
        assert_eq!(kind("huge.png", None, IMAGE_LIMIT + 1), Kind::Binary);
        assert_eq!(kind("anim.gif", Some("image/gif"), 10), Kind::Binary);
        assert_eq!(kind("x.png", Some("application/zip"), 10), Kind::Binary);
        assert_eq!(
            kind("x.png", Some("application/octet-stream"), 10),
            Kind::Image
        );
        assert_eq!(kind("blob", None, 10), Kind::Binary);
    }

    /// A 1×1 PNG.
    const PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 218, 99, 252, 207, 192, 80,
        15, 0, 4, 133, 1, 128, 132, 169, 140, 33, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];

    #[tokio::test]
    async fn an_image_decodes_unless_images_are_off_and_garbage_is_binary() {
        use crate::remote::fake::FakeRemote;
        let fake = FakeRemote::with_root("root");
        let photo = fake.add_file(fake.root_id(), "dot.png", 1);
        fake.set_content(photo, "image/png", PNG);
        let preview = load(&fake, photo, Images::Cells).await.unwrap();
        let Body::Image(image) = &preview.body else {
            panic!("{:?}", preview.body);
        };
        assert_eq!((image.width(), image.height()), (1, 1));
        let off = load(&fake, photo, Images::Off).await.unwrap();
        assert_eq!(off.body, Body::Binary);
        let broken = fake.add_file(fake.root_id(), "broken.jpg", 1);
        fake.set_content(broken, "image/jpeg", b"not a jpeg");
        assert_eq!(
            load(&fake, broken, Images::Auto).await.unwrap().body,
            Body::Binary
        );
    }

    #[tokio::test]
    async fn a_large_image_and_a_zip_download_nothing() {
        use crate::remote::fake::{Call, FakeRemote};
        let fake = FakeRemote::with_root("root");
        let huge = fake.add_file(fake.root_id(), "huge.png", 1);
        let over = usize::try_from(IMAGE_LIMIT).unwrap() + 1;
        fake.set_content(huge, "image/png", &vec![0; over]);
        let zip = fake.add_file(fake.root_id(), "bundle.png", 1);
        fake.set_content(zip, "application/zip", b"PK\x03\x04");
        for file in [huge, zip] {
            let preview = load(&fake, file, Images::Cells).await.unwrap();
            assert_eq!(preview.body, Body::Binary);
        }
        let calls = fake.calls();
        assert!(
            !calls
                .iter()
                .any(|c| matches!(c, Call::ReadBytes(_) | Call::ReadText(_))),
            "{calls:?}"
        );
    }

    #[test]
    fn text_over_the_limit_and_folders_show_metadata_only() {
        let at_limit = details("a.txt", Some("text/plain"), TEXT_LIMIT);
        assert_eq!(classify(&at_limit), Kind::Text);
        let over = details("a.txt", Some("text/plain"), TEXT_LIMIT + 1);
        assert_eq!(classify(&over), Kind::TooLarge);
        let folder = FileDetails {
            kind: EntryKind::Folder,
            ..details("docs", None, 0)
        };
        assert_eq!(classify(&folder), Kind::NoContent);
    }

    #[tokio::test]
    async fn only_a_lost_session_on_annotations_fails_the_whole_preview() {
        use crate::remote::fake::{Call, FakeRemote};
        let fake = FakeRemote::with_root("root");
        let file = fake.add_file(fake.root_id(), "blob", 1);
        fake.fail(Call::Annotations(file), RemoteError::NotFound);
        let preview = load(&fake, file, Images::Auto).await.unwrap();
        assert_eq!(preview.annotations, Err(RemoteError::NotFound));
        fake.fail(Call::Annotations(file), RemoteError::Unauthenticated);
        assert_eq!(
            load(&fake, file, Images::Auto).await,
            Err(RemoteError::Unauthenticated)
        );
    }

    #[test]
    fn annotation_rows_name_author_anchor_text_and_resolution() {
        let row = AnnotationRow {
            author: "alice".into(),
            anchor: "chars 3-9".into(),
            text: "fix wording".into(),
            resolved: true,
        };
        assert_eq!(
            annotation_row(&row),
            "  alice  chars 3-9  fix wording (resolved)"
        );
    }
}
