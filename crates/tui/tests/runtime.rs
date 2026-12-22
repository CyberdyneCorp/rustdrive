//! The runtime adapter end to end on a headless Termite session and the fake remote: key
//! input reaches `update`, commands run on Termite workers and their messages come back, and
//! the frame shows the result.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_tui::keys::Key;
use rustdrive_tui::remote::fake::{Call, FakeRemote};
use rustdrive_tui::remote::{
    ActivityBatch, AuditReport, RemoteEntry, RemoteError, RemoteFolder, SearchPage,
};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::state::Level;
use rustdrive_tui::{StartAt, app};
use termite::{Session, Size, Theme};

const SETTLE: Duration = Duration::from_secs(10);

fn start(fake: &Arc<FakeRemote>, tokio: &tokio::runtime::Runtime) -> Runtime {
    let session = Session::headless(Size::new(80, 14), Theme::default()).unwrap();
    let (state, start) = app::signed_in(StartAt::Files);
    let remote = Arc::clone(fake) as Arc<dyn rustdrive_tui::remote::Remote>;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    runtime
}

fn tokio() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn the_browser_opens_on_the_personal_drive_through_a_worker() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    let mut runtime = start(&fake, &tokio);
    let root = fake.root_id();
    let remote_pane: Vec<_> = fake
        .calls()
        .into_iter()
        .filter(|c| matches!(c, Call::PersonalRoot | Call::ListFolder(_)))
        .collect();
    assert_eq!(remote_pane, [Call::PersonalRoot, Call::ListFolder(root)]);
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("2 Files") && text.contains("Local: "),
        "{text}"
    );
    assert!(text.contains("Remote: My Drive\n"), "{text}");
    assert!(text.contains(">  projects/"), "{text}");
    assert!(text.contains("   README.md"), "{text}");
    assert!(text.contains("j down"), "{text}");
}

#[test]
fn vim_keys_open_a_folder_and_go_back() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    let mut runtime = start(&fake, &tokio);
    runtime.press(Key::Char('l')).unwrap();
    runtime.settle(SETTLE).unwrap();
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Remote: My Drive / projects\n"), "{text}");
    assert!(text.contains(">  plan.md"), "{text}");
    runtime.press(Key::Char('j')).unwrap();
    assert!(runtime.screen_text().unwrap().contains(">  notes.txt"));
    runtime.press(Key::Char('h')).unwrap();
    runtime.settle(SETTLE).unwrap();
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Remote: My Drive\n"), "{text}");
    assert!(text.contains(">  projects/"), "{text}");
}

#[test]
fn unreadable_nodes_never_reach_the_screen() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    fake.add_unreadable_file(fake.root_id(), "salaries.xlsx");
    let mut runtime = start(&fake, &tokio);
    assert!(!runtime.screen_text().unwrap().contains("salaries"));
}

#[test]
fn an_unavailable_server_shows_a_warning_and_a_retry_recovers() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    let root = fake.root_id();
    fake.fail(
        Call::ListFolder(root),
        RemoteError::Unavailable { retry_after: None },
    );
    let mut runtime = start(&fake, &tokio);
    let notice = runtime.state().notice.clone().expect("a notice");
    assert_eq!(notice.level, Level::Warning);
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("Browser: service unavailable; try again"),
        "{text}"
    );
    assert!(!runtime.state().browser.loading);

    fake.recover(&Call::ListFolder(root));
    runtime.press(Key::Char('r')).unwrap();
    runtime.settle(SETTLE).unwrap();
    assert_eq!(runtime.state().notice, None);
    assert!(runtime.screen_text().unwrap().contains(">  projects/"));
}

#[test]
fn an_ended_session_shows_the_login_page() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    fake.fail(Call::PersonalRoot, RemoteError::Unauthenticated);
    let mut runtime = start(&fake, &tokio);
    assert_eq!(runtime.state().page(), ScreenId::Login);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Sign in to Rustdrive"), "{text}");
    assert!(
        text.contains("Your session has ended; sign in again."),
        "{text}"
    );
}

#[test]
fn q_quits_and_the_loop_stops() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    let mut runtime = start(&fake, &tokio);
    runtime.press(Key::Char(':')).unwrap();
    // The key hints are the last line; the palette above lists every binding in full.
    let text = runtime.screen_text().unwrap();
    let hints = text.lines().last().unwrap_or_default();
    assert!(hints.contains("Down down"), "{hints}");
    assert!(
        !hints.contains("j down"),
        "j is text in the palette: {hints}"
    );
    runtime.press(Key::Char('q')).unwrap();
    assert!(!runtime.state().quit, "q is text in the palette");
    runtime.press(Key::Esc).unwrap();
    runtime.press(Key::Char('q')).unwrap();
    assert!(runtime.state().quit);
    assert!(!runtime.step(Duration::ZERO).unwrap());
}

use rustdrive_tui::remote;

/// Answers the drive root, then panics on every listing.
#[derive(Debug)]
struct PanickingRemote(FakeRemote);

#[async_trait::async_trait]
impl remote::DriveRemote for PanickingRemote {
    async fn personal_root(&self) -> rustdrive_tui::remote::RemoteResult<RemoteFolder> {
        self.0.personal_root().await
    }

    // The other start-up commands answer like the fake: left to the trait's `unsupported`
    // defaults they post Error notices that race the listing's Warning for the notice slot.
    async fn me(&self) -> remote::RemoteResult<remote::Caller> {
        self.0.me().await
    }

    async fn load_queue(&self) -> remote::RemoteResult<Vec<remote::Transfer>> {
        self.0.load_queue().await
    }

    async fn list_local(
        &self,
        dir: Option<std::path::PathBuf>,
    ) -> remote::RemoteResult<remote::LocalFolder> {
        self.0.list_local(dir).await
    }

    async fn list_folder(
        &self,
        _folder: uuid::Uuid,
    ) -> rustdrive_tui::remote::RemoteResult<Vec<RemoteEntry>> {
        panic!("the listing broke");
    }

    // Content, sharing, search, feed and admin: the fake's answers.

    async fn file_details(&self, file: uuid::Uuid) -> remote::RemoteResult<remote::FileDetails> {
        self.0.file_details(file).await
    }

    async fn read_text(
        &self,
        file: uuid::Uuid,
        limit: u64,
    ) -> remote::RemoteResult<Option<String>> {
        self.0.read_text(file, limit).await
    }

    async fn thumbnail(&self, file: uuid::Uuid) -> remote::RemoteResult<remote::ThumbnailAnswer> {
        self.0.thumbnail(file).await
    }

    async fn insights(&self, file: uuid::Uuid) -> remote::RemoteResult<remote::InsightsAnswer> {
        self.0.insights(file).await
    }

    async fn annotations(
        &self,
        file: uuid::Uuid,
    ) -> remote::RemoteResult<Vec<remote::AnnotationRow>> {
        self.0.annotations(file).await
    }

    async fn list_grants(&self, node: uuid::Uuid) -> remote::RemoteResult<Vec<remote::Grant>> {
        self.0.list_grants(node).await
    }

    async fn add_grant(
        &self,
        node: uuid::Uuid,
        grant: remote::NewGrant,
    ) -> remote::RemoteResult<remote::Grant> {
        self.0.add_grant(node, grant).await
    }

    async fn remove_grant(&self, node: uuid::Uuid, grant: uuid::Uuid) -> remote::RemoteResult<()> {
        self.0.remove_grant(node, grant).await
    }

    async fn list_links(&self, node: uuid::Uuid) -> remote::RemoteResult<Vec<remote::ShareLink>> {
        self.0.list_links(node).await
    }

    async fn create_link(
        &self,
        node: uuid::Uuid,
        link: remote::NewLink,
    ) -> remote::RemoteResult<remote::CreatedLink> {
        self.0.create_link(node, link).await
    }

    async fn revoke_link(&self, link: uuid::Uuid) -> remote::RemoteResult<()> {
        self.0.revoke_link(link).await
    }

    async fn list_file_requests(
        &self,
        folder: uuid::Uuid,
    ) -> remote::RemoteResult<Vec<remote::FileRequestRow>> {
        self.0.list_file_requests(folder).await
    }

    async fn create_file_request(
        &self,
        folder: uuid::Uuid,
        request: remote::NewFileRequest,
    ) -> remote::RemoteResult<remote::CreatedFileRequest> {
        self.0.create_file_request(folder, request).await
    }

    async fn close_file_request(&self, request: uuid::Uuid) -> remote::RemoteResult<()> {
        self.0.close_file_request(request).await
    }

    async fn search(&self, query: &str) -> rustdrive_tui::remote::RemoteResult<SearchPage> {
        self.0.search(query).await
    }

    async fn verify_audit(&self) -> rustdrive_tui::remote::RemoteResult<AuditReport> {
        self.0.verify_audit().await
    }
}

#[async_trait::async_trait]
impl remote::FeedRemote for PanickingRemote {
    async fn next_activity(&self) -> rustdrive_tui::remote::RemoteResult<ActivityBatch> {
        self.0.next_activity().await
    }

    async fn commit_activity(&self) -> rustdrive_tui::remote::RemoteResult<()> {
        self.0.commit_activity().await
    }
}

impl remote::AdminRemote for PanickingRemote {}

impl remote::OperatorRemote for PanickingRemote {}

#[test]
fn a_command_that_dies_still_settles_and_stops_the_spinner() {
    let tokio = tokio();
    let session = Session::headless(Size::new(80, 14), Theme::default()).unwrap();
    let (state, start) = app::signed_in(StartAt::Files);
    let remote = Arc::new(PanickingRemote(FakeRemote::demo()));
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    assert!(!runtime.state().browser.loading);
    let notice = runtime.state().notice.clone().expect("a notice");
    assert_eq!(notice.level, Level::Warning);
    assert!(
        notice.text.starts_with("Browser: server unreachable"),
        "{}",
        notice.text
    );
}
