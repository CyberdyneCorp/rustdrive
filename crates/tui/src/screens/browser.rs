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
}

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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Action(Action),
    Failed(RemoteError),
    /// Load the personal drive's root folder.
    Start,
    RootLoaded(RemoteFolder),
    Listed {
        folder: RemoteFolder,
        trail: Vec<RemoteFolder>,
        entries: Vec<RemoteEntry>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    LoadRoot,
    /// List `folder`; `trail` is the path above it once it opens.
    List {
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
            state.loading = true;
            vec![RootCmd::Browser(Cmd::LoadRoot)]
        }
        Msg::RootLoaded(folder) => list(state, folder, Vec::new()),
        Msg::Listed {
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
            };
            Vec::new()
        }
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
    state.loading = true;
    vec![RootCmd::Browser(Cmd::List { folder, trail })]
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> RootMsg {
    let result = match cmd {
        Cmd::LoadRoot => remote.personal_root().await.map(Msg::RootLoaded),
        Cmd::List { folder, trail } => {
            remote
                .list_folder(folder.id)
                .await
                .map(|entries| Msg::Listed {
                    folder,
                    trail,
                    entries,
                })
        }
    };
    result.map_or_else(
        |error| RootMsg::Failed {
            screen: ScreenId::Browser,
            error,
        },
        RootMsg::Browser,
    )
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

    fn listed() -> State {
        let mut state = State::default();
        update(
            &mut state,
            Msg::Listed {
                folder: folder(1, "My Drive"),
                trail: Vec::new(),
                entries: vec![
                    entry(2, "docs", EntryKind::Folder),
                    entry(3, "a.txt", EntryKind::File),
                ],
            },
        );
        state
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
        let expected_trail = vec![folder(1, "My Drive")];
        let RootCmd::Browser(Cmd::List {
            folder: docs,
            trail,
        }) = &cmds[0]
        else {
            panic!("expected a listing, got {cmds:?}");
        };
        assert_eq!((docs.name.as_str(), trail), ("docs", &expected_trail));
        assert!(state.loading);
        update(
            &mut state,
            Msg::Listed {
                folder: docs.clone(),
                trail: trail.clone(),
                entries: Vec::new(),
            },
        );
        assert_eq!(state.path(), "My Drive / docs");
        let back = update(&mut state, Msg::Action(Action::Parent));
        assert_eq!(
            back,
            vec![RootCmd::Browser(Cmd::List {
                folder: folder(1, "My Drive"),
                trail: Vec::new(),
            })]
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
