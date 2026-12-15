//! The two-pane browser (task 3.1): a local directory on the left, a folder of the personal
//! drive on the right, vim keys in the focused pane and `Tab` to switch. The remote pane shows
//! what the server lists, which is only what the caller can read. `c` copies the selected file
//! to the other pane through the transfer queue (the root turns [`State::copy_request`] into a
//! queued transfer), and a transfer that lands in an open folder refreshes it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use termite::Node;
use time::OffsetDateTime;
use time::macros::format_description;

use crate::cmd::Cmd as RootCmd;
use crate::keys::Action;
use crate::msg::Msg as RootMsg;
use crate::remote::{
    Direction, EntryKind, LocalEntry, LocalFolder, QuotaScope, Remote, RemoteEntry, RemoteError,
    RemoteFolder, RemoteResult, StorageUsage, Transfer,
};
use crate::screens::{ScreenId, Target};

/// Rows of a pane shown at once; the window follows the cursor.
const WINDOW: usize = 16;
/// Characters of a name before it is cut.
const NAME_WIDTH: usize = 15;

/// The remote pane's fields sit at the top level; the local pane is [`State::local`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// The open remote folder; `None` until the drive root has loaded.
    pub folder: Option<RemoteFolder>,
    /// The folders above the open one, outermost first.
    pub trail: Vec<RemoteFolder>,
    pub entries: Vec<RemoteEntry>,
    /// Rows of the listing past [`crate::ui::TABLE_CAP`], left out.
    pub hidden: usize,
    pub cursor: usize,
    pub loading: bool,
    /// The latest remote request sent. Workers answer in any order, so only the reply to this
    /// one is applied; earlier ones are stale.
    pub request: Request,
    /// The names of the remote rows marked for copying.
    pub marked: BTreeSet<String>,
    pub local: LocalPane,
    pub focus: Pane,
    /// The storage figures of the status line; kept when a refresh fails.
    pub usage: Option<StorageUsage>,
}

/// Numbers the browser's requests, so a late reply to an earlier one is recognised.
pub type Request = u64;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Pane {
    Local,
    #[default]
    Remote,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalPane {
    /// The open directory; `None` until the first listing.
    pub path: Option<PathBuf>,
    pub entries: Vec<LocalEntry>,
    /// Rows of the listing past [`crate::ui::TABLE_CAP`], left out.
    pub hidden: usize,
    pub cursor: usize,
    pub loading: bool,
    pub request: Request,
    /// The names of the rows marked for copying.
    pub marked: BTreeSet<String>,
}

impl State {
    pub fn selected(&self) -> Option<&RemoteEntry> {
        self.entries.get(self.cursor)
    }

    /// The selected remote node, for the preview and share modals; none while the local pane
    /// has the focus.
    pub fn target(&self) -> Option<Target> {
        if self.focus != Pane::Remote {
            return None;
        }
        self.selected().map(|entry| Target {
            id: entry.id,
            name: entry.name.clone(),
            is_folder: entry.is_folder(),
        })
    }

    /// The open folder's path, such as `My Drive / projects`.
    pub fn path(&self) -> String {
        self.trail
            .iter()
            .chain(self.folder.as_ref())
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>()
            .join(" / ")
    }

    /// The transfers `c` asks for: the marked files of the focused pane (else the file under
    /// the cursor) into the other pane's open folder. `Err` holds what to tell the user
    /// instead. A download onto a name the local folder already has is refused: downloads
    /// never replace a local file.
    pub fn copy_request(&self) -> Result<Vec<Transfer>, String> {
        let (Some(folder), Some(dir)) = (&self.folder, &self.local.path) else {
            return Err("Wait for both panes to load before copying.".into());
        };
        match self.focus {
            Pane::Local => self.uploads(folder, dir),
            Pane::Remote => self.downloads(dir),
        }
    }

    fn uploads(&self, folder: &RemoteFolder, dir: &Path) -> Result<Vec<Transfer>, String> {
        let pane = &self.local;
        let chosen = chosen(&pane.entries, &pane.marked, pane.cursor, |e| &e.name);
        let files: Vec<_> = chosen.into_iter().filter(|e| !e.is_dir).collect();
        if files.is_empty() {
            return Err("Select a local file to upload.".into());
        }
        let upload = |file: &LocalEntry| Transfer {
            direction: Direction::Upload,
            name: file.name.clone(),
            size: file.size,
            local: dir.join(&file.name),
            remote: folder.id,
            version: None,
        };
        Ok(files.into_iter().map(upload).collect())
    }

    fn downloads(&self, dir: &Path) -> Result<Vec<Transfer>, String> {
        let chosen = chosen(&self.entries, &self.marked, self.cursor, |e| &e.name);
        let files: Vec<_> = chosen
            .into_iter()
            .filter(|e| e.kind == EntryKind::File)
            .collect();
        if files.is_empty() {
            return Err("Select a remote file to download.".into());
        }
        let local = &self.local.entries;
        if let Some(taken) = files
            .iter()
            .find(|f| local.iter().any(|l| l.name == f.name))
        {
            return Err(format!(
                "{} already exists in the local folder; a download never replaces a local file.",
                taken.name
            ));
        }
        let download = |file: &RemoteEntry| Transfer {
            direction: Direction::Download,
            name: file.name.clone(),
            size: file.size,
            local: dir.join(&file.name),
            remote: file.id,
            version: file.version,
        };
        Ok(files.into_iter().map(download).collect())
    }

    /// Unmarks every row of both panes, once their files are queued.
    pub fn clear_marks(&mut self) {
        self.marked.clear();
        self.local.marked.clear();
    }

    /// Clears both panes for a new session. The request counters move on, so every reply
    /// still in flight is stale.
    pub fn forget(&mut self) {
        *self = Self {
            request: self.request + 1,
            local: LocalPane {
                request: self.local.request + 1,
                ..LocalPane::default()
            },
            ..Self::default()
        };
    }

    /// Starts a new remote request; replies to every earlier one become stale.
    fn next_request(&mut self) -> Request {
        self.request += 1;
        self.loading = true;
        self.request
    }
}

/// The marked rows, else the row under the cursor.
fn chosen<'a, T>(
    entries: &'a [T],
    marked: &BTreeSet<String>,
    cursor: usize,
    name: impl Fn(&T) -> &String,
) -> Vec<&'a T> {
    if marked.is_empty() {
        return entries.get(cursor).into_iter().collect();
    }
    entries
        .iter()
        .filter(|e| marked.contains(name(e)))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Action(Action),
    /// The root has shown a failure of this screen; stop loading.
    Failed(RemoteError),
    /// Load the personal drive's root folder and the starting local directory.
    Start,
    /// The answer to remote `request`, applied only if it is still the latest one.
    Reply {
        request: Request,
        reply: Reply,
    },
    /// The answer to local `request`, likewise.
    LocalReply {
        request: Request,
        reply: LocalReply,
    },
    /// A transfer finished: refresh the pane showing its destination.
    Landed(Transfer),
    /// The storage figures answered.
    Usage(RemoteResult<StorageUsage>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    RootLoaded(RemoteFolder),
    Listed {
        folder: RemoteFolder,
        trail: Vec<RemoteFolder>,
        entries: Vec<RemoteEntry>,
    },
    Failed(RemoteError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalReply {
    Listed(LocalFolder),
    Failed(RemoteError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    LoadRoot {
        request: Request,
    },
    /// List `folder`; `trail` is the path above it once it opens.
    List {
        request: Request,
        folder: RemoteFolder,
        trail: Vec<RemoteFolder>,
    },
    /// List a local directory; `None` is the one the TUI started in.
    ListLocal {
        request: Request,
        dir: Option<PathBuf>,
    },
    /// Read the storage figures for the status line.
    Usage,
}

pub fn update(state: &mut State, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Action(action) => on_action(state, action),
        Msg::Failed(_) => {
            state.loading = false;
            state.local.loading = false;
            Vec::new()
        }
        Msg::Start => {
            let request = state.next_request();
            let mut cmds = vec![
                RootCmd::Browser(Cmd::LoadRoot { request }),
                RootCmd::Browser(Cmd::Usage),
            ];
            cmds.extend(list_local(state, None));
            cmds
        }
        Msg::Reply { request, reply } if request == state.request => on_reply(state, reply),
        Msg::LocalReply { request, reply } if request == state.local.request => {
            on_local_reply(state, reply)
        }
        Msg::Reply { .. } | Msg::LocalReply { .. } => Vec::new(),
        Msg::Landed(transfer) => landed(state, &transfer),
        Msg::Usage(result) => {
            // A failed read keeps the last figures: the status line is not worth an error.
            if let Ok(usage) = result {
                state.usage = Some(usage);
            }
            Vec::new()
        }
    }
}

fn on_reply(state: &mut State, reply: Reply) -> Vec<RootCmd> {
    match reply {
        Reply::RootLoaded(folder) => list(state, folder, Vec::new()),
        Reply::Listed {
            folder,
            trail,
            entries,
        } => {
            // The same folder listed again (after a change in the feed) keeps the cursor.
            let same = state.folder.as_ref().is_some_and(|f| f.id == folder.id);
            state.folder = Some(folder);
            state.trail = trail;
            state.entries = entries;
            state.hidden = crate::ui::cap(&mut state.entries);
            state.cursor = if same {
                state.cursor.min(state.entries.len().saturating_sub(1))
            } else {
                0
            };
            state.marked.clear();
            state.loading = false;
            Vec::new()
        }
        Reply::Failed(error) => fail(error),
    }
}

fn on_local_reply(state: &mut State, reply: LocalReply) -> Vec<RootCmd> {
    match reply {
        LocalReply::Listed(folder) => {
            let pane = &mut state.local;
            pane.path = Some(folder.path);
            pane.entries = folder.entries;
            pane.hidden = crate::ui::cap(&mut pane.entries);
            pane.cursor = 0;
            pane.marked.clear();
            pane.loading = false;
            Vec::new()
        }
        LocalReply::Failed(error) => fail(error),
    }
}

/// The root shows it and hands it back as `Msg::Failed`.
fn fail(error: RemoteError) -> Vec<RootCmd> {
    vec![RootCmd::Fail {
        screen: ScreenId::Browser,
        error,
    }]
}

fn on_action(state: &mut State, action: Action) -> Vec<RootCmd> {
    match action {
        Action::SwitchPane => {
            state.focus = match state.focus {
                Pane::Local => Pane::Remote,
                Pane::Remote => Pane::Local,
            };
            Vec::new()
        }
        Action::Open => open(state),
        Action::Parent => parent(state),
        Action::Refresh => refresh(state),
        Action::Mark => {
            mark(state);
            Vec::new()
        }
        other => {
            move_cursor(state, other);
            Vec::new()
        }
    }
}

fn move_cursor(state: &mut State, action: Action) {
    let (cursor, len) = match state.focus {
        Pane::Local => (&mut state.local.cursor, state.local.entries.len()),
        Pane::Remote => (&mut state.cursor, state.entries.len()),
    };
    let last = len.saturating_sub(1);
    match action {
        Action::Down => *cursor = (*cursor + 1).min(last),
        Action::Up => *cursor = cursor.saturating_sub(1),
        Action::Top => *cursor = 0,
        Action::Bottom => *cursor = last,
        _ => {}
    }
}

/// Marks or unmarks the row under the cursor for copying, then moves down.
fn mark(state: &mut State) {
    let (name, marked) = match state.focus {
        Pane::Local => {
            let pane = &mut state.local;
            (
                pane.entries.get(pane.cursor).map(|e| e.name.clone()),
                &mut pane.marked,
            )
        }
        Pane::Remote => (state.selected().map(|e| e.name.clone()), &mut state.marked),
    };
    let Some(name) = name else {
        return;
    };
    if !marked.remove(&name) {
        marked.insert(name);
    }
    move_cursor(state, Action::Down);
}

fn open(state: &mut State) -> Vec<RootCmd> {
    if state.focus == Pane::Local {
        let pane = &state.local;
        let dir = pane.entries.get(pane.cursor).filter(|e| e.is_dir);
        return match (dir, &pane.path) {
            (Some(dir), Some(path)) => {
                let next = path.join(&dir.name);
                list_local(state, Some(next))
            }
            _ => Vec::new(),
        };
    }
    let (Some(current), Some(entry)) = (state.folder.clone(), state.selected()) else {
        return Vec::new();
    };
    if entry.kind != EntryKind::Folder {
        return Vec::new();
    }
    let folder = RemoteFolder {
        id: entry.id,
        name: entry.name.clone(),
        parent: Some(current.id),
    };
    let mut trail = state.trail.clone();
    trail.push(current);
    list(state, folder, trail)
}

fn parent(state: &mut State) -> Vec<RootCmd> {
    if state.focus == Pane::Local {
        let up = state.local.path.as_deref().and_then(Path::parent);
        return match up.map(Path::to_path_buf) {
            Some(up) => list_local(state, Some(up)),
            None => Vec::new(),
        };
    }
    let mut trail = state.trail.clone();
    match trail.pop() {
        Some(folder) => list(state, folder, trail),
        None => Vec::new(),
    }
}

fn refresh(state: &mut State) -> Vec<RootCmd> {
    if state.focus == Pane::Local {
        let dir = state.local.path.clone();
        return list_local(state, dir);
    }
    refresh_remote(state)
}

/// Lists the open remote folder again (the feed saw changes); nothing before it has loaded.
pub fn relist(state: &mut State) -> Vec<RootCmd> {
    if state.folder.is_none() || state.loading {
        return Vec::new();
    }
    refresh_remote(state)
}

/// Lists the open remote folder again (or loads the root) and re-reads the storage figures,
/// which a change in the folder may have moved.
fn refresh_remote(state: &mut State) -> Vec<RootCmd> {
    let mut cmds = if let Some(folder) = state.folder.clone() {
        list(state, folder, state.trail.clone())
    } else {
        let request = state.next_request();
        vec![RootCmd::Browser(Cmd::LoadRoot { request })]
    };
    cmds.push(RootCmd::Browser(Cmd::Usage));
    cmds
}

/// Refreshes the pane whose open folder `transfer` went into.
fn landed(state: &mut State, transfer: &Transfer) -> Vec<RootCmd> {
    match transfer.direction {
        Direction::Upload
            if state
                .folder
                .as_ref()
                .is_some_and(|f| f.id == transfer.remote) =>
        {
            refresh_remote(state)
        }
        // An upload elsewhere still adds stored bytes.
        Direction::Upload => vec![RootCmd::Browser(Cmd::Usage)],
        Direction::Download
            if state.local.path.is_some()
                && state.local.path.as_deref() == transfer.local.parent() =>
        {
            let dir = state.local.path.clone();
            list_local(state, dir)
        }
        Direction::Download => Vec::new(),
    }
}

fn list(state: &mut State, folder: RemoteFolder, trail: Vec<RemoteFolder>) -> Vec<RootCmd> {
    let request = state.next_request();
    vec![RootCmd::Browser(Cmd::List {
        request,
        folder,
        trail,
    })]
}

fn list_local(state: &mut State, dir: Option<PathBuf>) -> Vec<RootCmd> {
    state.local.request += 1;
    state.local.loading = true;
    vec![RootCmd::Browser(Cmd::ListLocal {
        request: state.local.request,
        dir,
    })]
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> RootMsg {
    let (request, result) = match cmd {
        Cmd::LoadRoot { request } => (request, remote.personal_root().await.map(Reply::RootLoaded)),
        Cmd::List {
            request,
            folder,
            trail,
        } => {
            let listed = remote.list_folder(folder.id).await;
            (
                request,
                listed.map(|entries| Reply::Listed {
                    folder,
                    trail,
                    entries,
                }),
            )
        }
        Cmd::ListLocal { request, dir } => {
            let listed = remote.list_local(dir).await;
            let reply = listed.map_or_else(LocalReply::Failed, LocalReply::Listed);
            return RootMsg::Browser(Msg::LocalReply { request, reply });
        }
        Cmd::Usage => return RootMsg::Browser(Msg::Usage(remote.usage().await)),
    };
    let reply = result.unwrap_or_else(Reply::Failed);
    RootMsg::Browser(Msg::Reply { request, reply })
}

pub fn view(state: &State) -> Node {
    let base = ScreenId::Browser.key_base();
    let panes = |key| {
        Node::row(
            key,
            vec![local_view(state, base + 1), remote_view(state, base + 500)],
        )
    };
    match &state.usage {
        Some(usage) => Node::column(
            base,
            vec![
                panes(base + 980),
                Node::label(base + 990, storage_line(usage)),
            ],
        ),
        None => panes(base),
    }
}

/// The status line: the caller's usage against the limit that binds them first, and what a
/// warning or the limit means.
fn storage_line(usage: &StorageUsage) -> String {
    let (scope, figure) = usage.tighter();
    let whose = match (scope, figure.limit) {
        (QuotaScope::User, Some(_)) => " · your cap",
        _ => "",
    };
    let state = match figure.level {
        100.. => " · full: uploads are refused, deleting frees space",
        80..=99 => " · nearly full",
        _ => "",
    };
    format!("Storage: {}{whose}{state}", figure.text())
}

fn local_view(state: &State, base: u64) -> Node {
    let pane = &state.local;
    let title = match &pane.path {
        Some(path) => format!("Local: {}", path.display()),
        None => "Local:".to_owned(),
    } + &crate::ui::capped_note(pane.entries.len(), pane.hidden);
    let rows = pane
        .entries
        .iter()
        .map(|e| local_row(e, pane.marked.contains(&e.name)));
    pane_view(
        base,
        title,
        pane.loading,
        rows.collect(),
        pane.cursor,
        state.focus == Pane::Local,
    )
}

fn remote_view(state: &State, base: u64) -> Node {
    let rows = state
        .entries
        .iter()
        .map(|e| remote_row(e, state.marked.contains(&e.name)));
    pane_view(
        base,
        format!(
            "Remote: {}{}",
            state.path(),
            crate::ui::capped_note(state.entries.len(), state.hidden)
        ),
        state.loading,
        rows.collect(),
        state.cursor,
        state.focus == Pane::Remote,
    )
}

/// One pane: its title, a status line while loading or empty, and a window of rows around the
/// cursor, which is `>` in the focused pane and `-` in the other.
fn pane_view(
    base: u64,
    title: String,
    loading: bool,
    rows: Vec<String>,
    cursor: usize,
    focused: bool,
) -> Node {
    let mut nodes = vec![Node::label(base + 1, title)];
    if loading {
        nodes.push(Node::label(base + 2, "Loading..."));
    } else if rows.is_empty() {
        nodes.push(Node::label(base + 2, "(empty folder)"));
    }
    let start = (cursor + 1).saturating_sub(WINDOW);
    let marker = if focused { '>' } else { '-' };
    let visible = rows.into_iter().enumerate().skip(start).take(WINDOW);
    nodes.extend(visible.map(|(index, row)| {
        let mark = if index == cursor { marker } else { ' ' };
        Node::label(base + 10 + (index - start) as u64, format!("{mark}{row}"))
    }));
    Node::column(base, nodes)
}

/// Marks a row marked for copying, in the marker column.
const MARKED: char = '+';

/// `S name size date` after the cursor column: `+` marks a row marked for copying, else `*` a
/// shared node.
fn remote_row(entry: &RemoteEntry, marked: bool) -> String {
    let name = match entry.kind {
        EntryKind::Folder => format!("{}/", entry.name),
        EntryKind::File => entry.name.clone(),
        EntryKind::Shortcut => format!("{}->", entry.name),
    };
    let size = (!entry.is_folder()).then_some(entry.size);
    let sign = match (marked, entry.shared) {
        (true, _) => MARKED,
        (false, true) => '*',
        (false, false) => ' ',
    };
    row(sign, &name, size, Some(entry.modified))
}

fn local_row(entry: &LocalEntry, marked: bool) -> String {
    let name = if entry.is_dir {
        format!("{}/", entry.name)
    } else {
        entry.name.clone()
    };
    let size = (!entry.is_dir).then_some(entry.size);
    let sign = if marked { MARKED } else { ' ' };
    row(sign, &name, size, entry.modified)
}

fn row(marker: char, name: &str, size: Option<u64>, modified: Option<OffsetDateTime>) -> String {
    let name = cut(name, NAME_WIDTH);
    let size = size.map(human_size).unwrap_or_default();
    let modified = modified
        .and_then(|m| m.format(format_description!("[year]-[month]-[day]")).ok())
        .unwrap_or_default();
    format!("{marker} {name:<NAME_WIDTH$} {size:>9} {modified}")
        .trim_end()
        .to_owned()
}

/// `name` in at most `width` characters, ending in `~` when cut.
fn cut(name: &str, width: usize) -> String {
    if name.chars().count() <= width {
        return name.to_owned();
    }
    let mut short: String = name.chars().take(width - 1).collect();
    short.push('~');
    short
}

/// Sizes in binary units with one decimal (truncated), such as `4.7 KiB`.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut tenths = u128::from(bytes) * 10;
    let mut unit = 0;
    while tenths >= 10 * 1024 && unit + 1 < UNITS.len() {
        tenths /= 1024;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn folder(n: u128, name: &str) -> RemoteFolder {
        RemoteFolder {
            id: Uuid::from_u128(n),
            name: name.into(),
            parent: None,
        }
    }

    fn entry(n: u128, name: &str, kind: EntryKind) -> RemoteEntry {
        RemoteEntry {
            id: Uuid::from_u128(n),
            name: name.into(),
            kind,
            size: 1_536,
            modified: OffsetDateTime::UNIX_EPOCH,
            version: (kind == EntryKind::File).then(|| Uuid::from_u128(n + 1000)),
            shared: n == 3,
        }
    }

    fn local(name: &str, is_dir: bool) -> LocalEntry {
        LocalEntry {
            name: name.into(),
            is_dir,
            size: if is_dir { 0 } else { 10 },
            modified: None,
        }
    }

    fn listed_msg(
        request: Request,
        folder: RemoteFolder,
        trail: Vec<RemoteFolder>,
        entries: Vec<RemoteEntry>,
    ) -> Msg {
        Msg::Reply {
            request,
            reply: Reply::Listed {
                folder,
                trail,
                entries,
            },
        }
    }

    fn local_msg(request: Request, path: &str, entries: Vec<LocalEntry>) -> Msg {
        Msg::LocalReply {
            request,
            reply: LocalReply::Listed(LocalFolder {
                path: PathBuf::from(path),
                entries,
            }),
        }
    }

    /// Both panes loaded: `My Drive` with `docs/` and `a.txt`, `/home/me` with `src/` and
    /// `b.txt`.
    fn listed() -> State {
        let mut state = State::default();
        let entries = vec![
            entry(2, "docs", EntryKind::Folder),
            entry(3, "a.txt", EntryKind::File),
        ];
        update(
            &mut state,
            listed_msg(0, folder(1, "My Drive"), Vec::new(), entries),
        );
        let files = vec![local("src", true), local("b.txt", false)];
        update(&mut state, local_msg(0, "/home/me", files));
        state
    }

    /// The request of the single remote listing command in `cmds`, besides a usage read.
    fn list_request(cmds: &[RootCmd]) -> (Request, RemoteFolder, Vec<RemoteFolder>) {
        let usage = RootCmd::Browser(Cmd::Usage);
        let cmds: Vec<RootCmd> = cmds.iter().filter(|c| **c != usage).cloned().collect();
        let [
            RootCmd::Browser(Cmd::List {
                request,
                folder,
                trail,
            }),
        ] = cmds.as_slice()
        else {
            panic!("expected a listing, got {cmds:?}");
        };
        (*request, folder.clone(), trail.clone())
    }

    fn local_request(cmds: &[RootCmd]) -> (Request, Option<PathBuf>) {
        let [RootCmd::Browser(Cmd::ListLocal { request, dir })] = cmds else {
            panic!("expected a local listing, got {cmds:?}");
        };
        (*request, dir.clone())
    }

    #[test]
    fn starting_loads_the_drive_root_and_the_local_start_directory() {
        let mut state = State::default();
        assert_eq!(
            update(&mut state, Msg::Start),
            [
                RootCmd::Browser(Cmd::LoadRoot { request: 1 }),
                RootCmd::Browser(Cmd::Usage),
                RootCmd::Browser(Cmd::ListLocal {
                    request: 1,
                    dir: None
                }),
            ]
        );
        assert!(state.loading && state.local.loading);
    }

    #[test]
    fn the_cursor_stays_inside_the_listing() {
        let mut state = listed();
        for _ in 0..5 {
            update(&mut state, Msg::Action(Action::Down));
        }
        assert_eq!(state.cursor, 1);
        update(&mut state, Msg::Action(Action::Top));
        update(&mut state, Msg::Action(Action::Up));
        assert_eq!(state.cursor, 0);
        update(&mut state, Msg::Action(Action::Bottom));
        assert_eq!(state.selected().map(|e| e.name.as_str()), Some("a.txt"));
    }

    #[test]
    fn tab_moves_the_vim_keys_to_the_other_pane() {
        let mut state = listed();
        assert_eq!(state.focus, Pane::Remote);
        update(&mut state, Msg::Action(Action::SwitchPane));
        assert_eq!(state.focus, Pane::Local);
        update(&mut state, Msg::Action(Action::Down));
        assert_eq!((state.local.cursor, state.cursor), (1, 0));
        assert_eq!(state.target(), None, "modals open on remote nodes only");
        update(&mut state, Msg::Action(Action::SwitchPane));
        update(&mut state, Msg::Action(Action::Down));
        assert_eq!((state.local.cursor, state.cursor), (1, 1));
        assert_eq!(state.target().map(|t| t.name), Some("a.txt".to_owned()));
    }

    #[test]
    fn the_local_pane_opens_directories_and_goes_up() {
        let mut state = listed();
        update(&mut state, Msg::Action(Action::SwitchPane));
        let (request, dir) = local_request(&update(&mut state, Msg::Action(Action::Open)));
        assert_eq!(dir, Some(PathBuf::from("/home/me/src")));
        update(&mut state, local_msg(request, "/home/me/src", Vec::new()));
        assert_eq!(state.local.path, Some(PathBuf::from("/home/me/src")));
        let (_, up) = local_request(&update(&mut state, Msg::Action(Action::Parent)));
        assert_eq!(up, Some(PathBuf::from("/home/me")));
        // Files do not open, and a stale local reply changes nothing.
        let before = state.clone();
        update(&mut state, local_msg(request, "/elsewhere", Vec::new()));
        assert_eq!(state, before);
    }

    #[test]
    fn opening_a_folder_lists_it_below_the_trail_and_parent_goes_back() {
        let mut state = listed();
        let cmds = update(&mut state, Msg::Action(Action::Open));
        let (request, docs, trail) = list_request(&cmds);
        assert_eq!(
            (docs.name.as_str(), &trail),
            ("docs", &vec![folder(1, "My Drive")])
        );
        assert!(state.loading);
        update(&mut state, listed_msg(request, docs, trail, Vec::new()));
        assert_eq!(state.path(), "My Drive / docs");
        let back = update(&mut state, Msg::Action(Action::Parent));
        assert_eq!(
            back,
            vec![RootCmd::Browser(Cmd::List {
                request: request + 1,
                folder: folder(1, "My Drive"),
                trail: Vec::new(),
            })]
        );
    }

    #[test]
    fn only_the_reply_to_the_latest_request_is_applied() {
        let mut state = State::default();
        let sub = vec![entry(5, "sub", EntryKind::Folder)];
        let trail = vec![folder(1, "My Drive")];
        update(&mut state, listed_msg(0, folder(2, "docs"), trail, sub));
        // `l` on sub, then `h` before its listing returns: the second lists My Drive.
        let (opened, sub, sub_trail) = list_request(&update(&mut state, Msg::Action(Action::Open)));
        let (latest, root, root_trail) =
            list_request(&update(&mut state, Msg::Action(Action::Parent)));
        assert_eq!(root.name, "My Drive");
        let newest = vec![entry(9, "fresh.txt", EntryKind::File)];
        update(&mut state, listed_msg(latest, root, root_trail, newest));
        // The reply to the earlier request arrives last and changes nothing.
        let before = state.clone();
        update(&mut state, listed_msg(opened, sub, sub_trail, Vec::new()));
        assert_eq!(state, before);
        assert_eq!(state.path(), "My Drive");
        assert_eq!(state.entries[0].name, "fresh.txt");
    }

    #[test]
    fn a_stale_failure_is_dropped_and_a_current_one_reaches_the_root() {
        let mut state = listed();
        let (earlier, ..) = list_request(&update(&mut state, Msg::Action(Action::Refresh)));
        let (latest, ..) = list_request(&update(&mut state, Msg::Action(Action::Refresh)));
        let failed = |request| Msg::Reply {
            request,
            reply: Reply::Failed(RemoteError::NotFound),
        };
        assert_eq!(update(&mut state, failed(earlier)), []);
        assert!(state.loading, "the latest request is still running");
        assert_eq!(
            update(&mut state, failed(latest)),
            vec![RootCmd::Fail {
                screen: ScreenId::Browser,
                error: RemoteError::NotFound,
            }]
        );
    }

    #[test]
    fn files_do_not_open_and_the_root_has_no_parent() {
        let mut state = listed();
        update(&mut state, Msg::Action(Action::Down));
        assert_eq!(update(&mut state, Msg::Action(Action::Open)), []);
        assert_eq!(update(&mut state, Msg::Action(Action::Parent)), []);
    }

    #[test]
    fn a_failure_stops_loading_and_keeps_the_listing() {
        let mut state = listed();
        update(&mut state, Msg::Action(Action::Refresh));
        assert!(state.loading);
        update(&mut state, Msg::Failed(RemoteError::NotFound));
        assert!(!state.loading);
        assert_eq!(state.entries.len(), 2);
    }

    #[test]
    fn copy_uploads_a_local_file_or_downloads_a_remote_one() {
        let mut state = listed();
        assert!(state.copy_request().is_err(), "docs/ is a folder");
        update(&mut state, Msg::Action(Action::Down));
        let [download] = &state.copy_request().unwrap()[..] else {
            panic!("one download");
        };
        assert_eq!(download.direction, Direction::Download);
        assert_eq!(download.remote, Uuid::from_u128(3));
        assert_eq!(download.version, Some(Uuid::from_u128(1003)), "pinned");
        assert_eq!(download.local, PathBuf::from("/home/me/a.txt"));
        update(&mut state, Msg::Action(Action::SwitchPane));
        assert!(state.copy_request().is_err(), "src/ is a directory");
        update(&mut state, Msg::Action(Action::Down));
        let [upload] = &state.copy_request().unwrap()[..] else {
            panic!("one upload");
        };
        assert_eq!(
            (
                upload.direction,
                upload.remote,
                &upload.local,
                upload.version
            ),
            (
                Direction::Upload,
                Uuid::from_u128(1),
                &PathBuf::from("/home/me/b.txt"),
                None
            )
        );
        assert!(State::default().copy_request().is_err());
    }

    #[test]
    fn marked_files_are_copied_together_and_folders_are_skipped() {
        let mut state = State::default();
        let files = vec![
            local("src", true),
            local("a.txt", false),
            local("b.txt", false),
            local("c.txt", false),
        ];
        update(&mut state, local_msg(0, "/home/me", files));
        update(
            &mut state,
            listed_msg(0, folder(1, "My Drive"), Vec::new(), Vec::new()),
        );
        update(&mut state, Msg::Action(Action::SwitchPane));
        // Space on src/, a.txt and c.txt (skipping b.txt); Space again unmarks.
        for action in [Action::Mark, Action::Mark, Action::Down, Action::Mark] {
            update(&mut state, Msg::Action(action));
        }
        assert_eq!(state.local.cursor, 3, "the cursor stops on the last row");
        let names = |state: &State| -> Vec<String> {
            let transfers = state.copy_request().unwrap();
            transfers.into_iter().map(|t| t.name).collect()
        };
        assert_eq!(names(&state), ["a.txt", "c.txt"]);
        assert!(local_row(&state.local.entries[1], true).starts_with('+'));
        state.local.cursor = 1;
        update(&mut state, Msg::Action(Action::Mark));
        assert_eq!(names(&state), ["c.txt"]);
        state.clear_marks();
        assert_eq!(
            names(&state),
            ["b.txt"],
            "the row under the cursor, moved on by Space"
        );
        // A new listing drops the marks.
        update(&mut state, Msg::Action(Action::Mark));
        update(&mut state, Msg::Action(Action::Refresh));
        let request = state.local.request;
        let files = vec![local("a.txt", false), local("b.txt", false)];
        update(&mut state, local_msg(request, "/home/me", files));
        assert_eq!(state.local.marked, BTreeSet::new());
    }

    #[test]
    fn a_download_onto_an_existing_local_name_is_refused() {
        let mut state = listed();
        let mut files = state.local.entries.clone();
        files.push(local("a.txt", false));
        update(&mut state, local_msg(0, "/home/me", files));
        update(&mut state, Msg::Action(Action::Down));
        let refused = state.copy_request().unwrap_err();
        assert!(refused.contains("a.txt already exists"), "{refused}");
    }

    #[test]
    fn a_landed_transfer_refreshes_the_pane_showing_its_destination() {
        let mut state = listed();
        let upload = Transfer {
            direction: Direction::Upload,
            name: "b.txt".into(),
            size: 10,
            local: PathBuf::from("/home/me/b.txt"),
            remote: Uuid::from_u128(1),
            version: None,
        };
        let (_, refreshed, _) = list_request(&update(&mut state, Msg::Landed(upload.clone())));
        assert_eq!(refreshed.name, "My Drive");
        let elsewhere = Transfer {
            remote: Uuid::from_u128(77),
            ..upload.clone()
        };
        assert_eq!(
            update(&mut state, Msg::Landed(elsewhere)),
            [RootCmd::Browser(Cmd::Usage)],
            "only the storage figures"
        );
        let download = Transfer {
            direction: Direction::Download,
            ..upload
        };
        let (_, dir) = local_request(&update(&mut state, Msg::Landed(download)));
        assert_eq!(dir, Some(PathBuf::from("/home/me")));
    }

    #[test]
    fn forgetting_makes_replies_of_both_panes_stale() {
        let mut state = listed();
        let (remote, ..) = list_request(&update(&mut state, Msg::Action(Action::Refresh)));
        update(&mut state, Msg::Action(Action::SwitchPane));
        let (local_req, _) = local_request(&update(&mut state, Msg::Action(Action::Refresh)));
        state.forget();
        update(
            &mut state,
            listed_msg(remote, folder(1, "x"), Vec::new(), Vec::new()),
        );
        update(&mut state, local_msg(local_req, "/x", Vec::new()));
        assert_eq!(
            (state.folder.clone(), state.local.path.clone()),
            (None, None)
        );
    }

    #[test]
    fn rows_show_name_size_date_and_the_shared_marker() {
        let state = listed();
        assert_eq!(
            remote_row(&state.entries[1], false),
            format!("* {:<15} {:>9} 1970-01-01", "a.txt", "1.5 KiB")
        );
        assert_eq!(
            remote_row(&state.entries[0], false),
            format!("  {:<15} {:>9} 1970-01-01", "docs/", "")
        );
        assert_eq!(local_row(&state.local.entries[0], false), "  src/");
        assert_eq!(cut("a-very-long-file-name.txt", 15), "a-very-long-fi~");
        assert_eq!(human_size(999), "999 B");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MiB");
    }

    fn figure(used: u64, limit: Option<u64>, level: u8) -> crate::remote::UsageFigure {
        crate::remote::UsageFigure {
            used: used << 30,
            pending: 0,
            limit: limit.map(|l| l << 30),
            level,
        }
    }

    #[test]
    fn the_status_line_shows_the_tighter_limit_and_its_state() {
        let usage = |caller, tenant| StorageUsage {
            tenant,
            caller,
            plan: None,
            enforced: true,
        };
        let line = |caller, tenant| storage_line(&usage(caller, tenant));
        assert_eq!(
            line(figure(4, None, 0), figure(30, Some(100), 0)),
            "Storage: 30.0 GiB of 100.0 GiB (30 %)"
        );
        assert_eq!(
            line(figure(17, Some(20), 80), figure(30, Some(100), 0)),
            "Storage: 17.0 GiB of 20.0 GiB (85 %) · your cap · nearly full"
        );
        assert_eq!(
            line(figure(4, None, 0), figure(100, Some(100), 100)),
            "Storage: 100.0 GiB of 100.0 GiB (100 %) · full: uploads are refused, deleting \
             frees space"
        );
        assert_eq!(
            line(figure(4, None, 0), figure(30, None, 0)),
            "Storage: 4.0 GiB used"
        );
    }

    #[test]
    fn usage_is_read_again_after_an_upload_and_a_refresh_and_kept_on_failure() {
        let mut state = listed();
        let upload = Transfer {
            direction: Direction::Upload,
            name: "x".into(),
            size: 1,
            local: PathBuf::from("/home/me/x"),
            remote: Uuid::from_u128(77),
            version: None,
        };
        assert_eq!(
            update(&mut state, Msg::Landed(upload)),
            [RootCmd::Browser(Cmd::Usage)],
            "an upload into another folder"
        );
        let refreshed = update(&mut state, Msg::Action(Action::Refresh));
        assert!(
            refreshed.contains(&RootCmd::Browser(Cmd::Usage)),
            "{refreshed:?}"
        );
        let figures = StorageUsage {
            caller: figure(1, None, 0),
            ..StorageUsage::default()
        };
        update(&mut state, Msg::Usage(Ok(figures.clone())));
        update(&mut state, Msg::Usage(Err(RemoteError::NotFound)));
        assert_eq!(state.usage, Some(figures));
    }

    #[test]
    fn the_window_follows_the_cursor() {
        let mut state = State::default();
        let entries = (0..40)
            .map(|n| entry(100 + n, &format!("f{n:02}"), EntryKind::File))
            .collect();
        update(
            &mut state,
            listed_msg(0, folder(1, "big"), Vec::new(), entries),
        );
        for _ in 0..30 {
            update(&mut state, Msg::Action(Action::Down));
        }
        let mut pilot = termite::testing::Pilot::new(80, 24).unwrap();
        pilot.session_mut().submit(view(&state)).unwrap();
        let text = pilot.screen_text().unwrap();
        assert!(text.contains(">  f30"), "{text}");
        assert!(text.contains("   f15"), "{text}");
        assert!(!text.contains("f14"), "{text}");
    }
}
