//! The browser: the remote pane over the personal drive. Wave 1 skeleton: it loads the drive
//! root, lists folders and moves through them; the local pane and transfers come with the
//! browser screen proper.

use termite::Node;
use time::macros::format_description;

use crate::cmd::Cmd as RootCmd;
use crate::keys::Action;
use crate::msg::Msg as RootMsg;
use crate::remote::{EntryKind, Remote, RemoteEntry, RemoteError, RemoteFolder};
use crate::screens::{ScreenId, Target};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// The open folder; `None` until the drive root has loaded.
    pub folder: Option<RemoteFolder>,
    /// The folders above the open one, outermost first.
    pub trail: Vec<RemoteFolder>,
    pub entries: Vec<RemoteEntry>,
    pub cursor: usize,
    pub loading: bool,
    /// The latest request sent. Workers answer in any order, so only the reply to this one
    /// is applied; earlier ones are stale.
    pub request: Request,
}

/// Numbers the browser's requests, so a late reply to an earlier one is recognised.
pub type Request = u64;

impl State {
    pub fn selected(&self) -> Option<&RemoteEntry> {
        self.entries.get(self.cursor)
    }

    /// The selected node, for the preview and share modals.
    pub fn target(&self) -> Option<Target> {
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

    /// Clears the listing for a new session. The request counter moves on, so every reply still
    /// in flight is stale.
    pub fn forget(&mut self) {
        *self = Self {
            request: self.request + 1,
            ..Self::default()
        };
    }

    /// Starts a new request; replies to every earlier one become stale.
    fn next_request(&mut self) -> Request {
        self.request += 1;
        self.loading = true;
        self.request
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Action(Action),
    /// The root has shown a failure of this screen; stop loading.
    Failed(RemoteError),
    /// Load the personal drive's root folder.
    Start,
    /// The answer to `request`, applied only if it is still the latest one.
    Reply {
        request: Request,
        reply: Reply,
    },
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
}

pub fn update(state: &mut State, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Action(action) => on_action(state, action),
        Msg::Failed(_) => {
            state.loading = false;
            Vec::new()
        }
        Msg::Start => {
            let request = state.next_request();
            vec![RootCmd::Browser(Cmd::LoadRoot { request })]
        }
        Msg::Reply { request, reply } if request == state.request => on_reply(state, reply),
        Msg::Reply { .. } => Vec::new(),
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
            *state = State {
                folder: Some(folder),
                trail,
                entries,
                cursor: 0,
                loading: false,
                request: state.request,
            };
            Vec::new()
        }
        // The root shows it and hands it back as `Msg::Failed`.
        Reply::Failed(error) => vec![RootCmd::Fail {
            screen: ScreenId::Browser,
            error,
        }],
    }
}

fn on_action(state: &mut State, action: Action) -> Vec<RootCmd> {
    let last = state.entries.len().saturating_sub(1);
    match action {
        Action::Down => state.cursor = (state.cursor + 1).min(last),
        Action::Up => state.cursor = state.cursor.saturating_sub(1),
        Action::Top => state.cursor = 0,
        Action::Bottom => state.cursor = last,
        Action::Open => return open(state),
        Action::Parent => return parent(state),
        Action::Refresh => return refresh(state),
        _ => {}
    }
    Vec::new()
}

fn open(state: &mut State) -> Vec<RootCmd> {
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
    let mut trail = state.trail.clone();
    match trail.pop() {
        Some(folder) => list(state, folder, trail),
        None => Vec::new(),
    }
}

fn refresh(state: &mut State) -> Vec<RootCmd> {
    match state.folder.clone() {
        Some(folder) => list(state, folder, state.trail.clone()),
        None => update(state, Msg::Start),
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
    };
    let reply = result.unwrap_or_else(Reply::Failed);
    RootMsg::Browser(Msg::Reply { request, reply })
}

pub fn view(state: &State) -> Node {
    let base = ScreenId::Browser.key_base();
    let mut rows = vec![Node::label(base + 1, format!("Remote: {}", state.path()))];
    if state.loading {
        rows.push(Node::label(base + 2, "Loading..."));
    } else if state.entries.is_empty() {
        rows.push(Node::label(base + 2, "(empty folder)"));
    }
    rows.extend(state.entries.iter().enumerate().map(|(index, entry)| {
        Node::label(base + 10 + index as u64, row(entry, index == state.cursor))
    }));
    Node::column(base, rows)
}

fn row(entry: &RemoteEntry, selected: bool) -> String {
    let cursor = if selected { ">" } else { " " };
    let name = match entry.kind {
        EntryKind::Folder => format!("{}/", entry.name),
        EntryKind::File => entry.name.clone(),
        EntryKind::Shortcut => format!("{} ->", entry.name),
    };
    let size = if entry.is_folder() {
        String::new()
    } else {
        human_size(entry.size)
    };
    let modified = entry
        .modified
        .format(format_description!("[year]-[month]-[day] [hour]:[minute]"))
        .unwrap_or_default();
    let shared = if entry.shared { "shared" } else { "" };
    format!("{cursor} {name:<32} {size:>9}  {modified}  {shared}")
        .trim_end()
        .to_owned()
}

/// Sizes in binary units with one decimal (truncated), such as `4.7 KiB`.
fn human_size(bytes: u64) -> String {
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
            modified: time::OffsetDateTime::UNIX_EPOCH,
            shared: n == 3,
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
        state
    }

    /// The request of the single listing command in `cmds`.
    fn list_request(cmds: &[RootCmd]) -> (Request, RemoteFolder, Vec<RemoteFolder>) {
        let [
            RootCmd::Browser(Cmd::List {
                request,
                folder,
                trail,
            }),
        ] = cmds
        else {
            panic!("expected a listing, got {cmds:?}");
        };
        (*request, folder.clone(), trail.clone())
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
    fn rows_show_name_size_date_and_the_shared_marker() {
        let state = listed();
        assert_eq!(
            row(&state.entries[1], true),
            format!(
                "> {:<32} {:>9}  1970-01-01 00:00  shared",
                "a.txt", "1.5 KiB"
            )
        );
        assert_eq!(human_size(999), "999 B");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MiB");
    }
}
