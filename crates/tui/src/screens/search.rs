//! Search (`/`): a prompt for a filter-language query (`name ~ "plan"`) and a table of
//! the results. The server returns only nodes the caller reads, so the table shows its answer
//! as is. A failed search keeps the previous results and shows the error inline.

use termite::Node;
use time::OffsetDateTime;
use time::macros::format_description;

use crate::cmd::Cmd as RootCmd;
use crate::keys::Action;
use crate::msg::Msg as RootMsg;
use crate::remote::{EntryKind, Remote, RemoteError, SearchHit, SearchPage};
use crate::screens::ScreenId;

/// Result rows shown at once; the table scrolls to keep the selection in view.
const VISIBLE: usize = 12;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// The query being typed.
    pub query: String,
    /// The query the results belong to; `None` before the first search.
    pub searched: Option<String>,
    pub results: SearchPage,
    pub cursor: usize,
    pub loading: bool,
    /// The latest request sent; replies to earlier ones are stale.
    pub request: u64,
    /// The last failure of a search, shown under the prompt.
    pub error: Option<RemoteError>,
}

impl State {
    pub fn selected(&self) -> Option<&SearchHit> {
        self.results.hits.get(self.cursor)
    }

    /// Clears the screen for a new session. The request counter moves on, so a reply to the
    /// old session's search never matches a search of the next one.
    pub fn forget(&mut self) {
        *self = Self {
            request: self.request + 1,
            ..Self::default()
        };
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Action(Action),
    /// The root has shown a failure of this screen.
    Failed(RemoteError),
    /// The answer to `request`, applied only if it is still the latest one.
    Reply {
        request: u64,
        query: String,
        result: Result<SearchPage, RemoteError>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Search { request: u64, query: String },
}

pub fn update(state: &mut State, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Action(action) => on_action(state, action),
        Msg::Failed(error) => {
            state.loading = false;
            state.error = Some(error);
            Vec::new()
        }
        Msg::Reply {
            request,
            query,
            result,
        } if request == state.request => on_reply(state, query, result),
        Msg::Reply { .. } => Vec::new(),
    }
}

fn on_reply(
    state: &mut State,
    query: String,
    result: Result<SearchPage, RemoteError>,
) -> Vec<RootCmd> {
    match result {
        Ok(results) => {
            state.loading = false;
            state.error = None;
            state.searched = Some(query);
            state.results = results;
            state.cursor = 0;
            Vec::new()
        }
        // The root shows it and hands it back as `Msg::Failed`.
        Err(error) => vec![RootCmd::Fail {
            screen: ScreenId::Search,
            error,
        }],
    }
}

fn on_action(state: &mut State, action: Action) -> Vec<RootCmd> {
    let last = state.results.hits.len().saturating_sub(1);
    match action {
        Action::Type(c) => state.query.push(c),
        Action::Erase => {
            state.query.pop();
        }
        Action::Submit => return submit(state),
        Action::Down => state.cursor = (state.cursor + 1).min(last),
        Action::Up => state.cursor = state.cursor.saturating_sub(1),
        Action::Top => state.cursor = 0,
        Action::Bottom => state.cursor = last,
        _ => {}
    }
    Vec::new()
}

fn submit(state: &mut State) -> Vec<RootCmd> {
    let query = state.query.trim().to_owned();
    if query.is_empty() {
        return Vec::new();
    }
    state.request += 1;
    state.loading = true;
    vec![RootCmd::Search(Cmd::Search {
        request: state.request,
        query,
    })]
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> RootMsg {
    let Cmd::Search { request, query } = cmd;
    let result = remote.search(&query).await;
    RootMsg::Search(Msg::Reply {
        request,
        query,
        result,
    })
}

pub fn view(state: &State) -> Node {
    let base = ScreenId::Search.key_base();
    let mut rows = vec![Node::label(base + 1, format!("Search: {}_", state.query))];
    let status = status(state);
    if !status.is_empty() {
        let line = Node::label(base + 2, status);
        rows.push(match state.error {
            Some(_) => line.class("error"),
            None => line,
        });
    }
    let first = (state.cursor + 1).saturating_sub(VISIBLE);
    let shown = state
        .results
        .hits
        .iter()
        .enumerate()
        .skip(first)
        .take(VISIBLE);
    rows.extend(shown.map(|(index, hit)| {
        Node::label(base + 10 + index as u64, row(hit, index == state.cursor))
    }));
    if state.results.more {
        rows.push(Node::label(
            base + 3,
            "More results not shown; refine the query.",
        ));
    }
    Node::column(base, rows)
}

/// The line under the prompt: progress, the error, or what the results are.
fn status(state: &State) -> String {
    if state.loading {
        return "Searching...".to_owned();
    }
    if let Some(error) = &state.error {
        return error.to_string();
    }
    match &state.searched {
        None => "Type a query, such as name ~ \"plan\", and press Enter.".to_owned(),
        Some(query) if state.results.hits.is_empty() => format!("No results for {query}"),
        Some(_) => String::new(),
    }
}

fn row(hit: &SearchHit, selected: bool) -> String {
    let cursor = if selected { ">" } else { " " };
    let (name, size) = match hit.kind {
        EntryKind::Folder => (format!("{}/", hit.name), String::new()),
        EntryKind::File => (hit.name.clone(), human_size(hit.size)),
        EntryKind::Shortcut => (format!("{} ->", hit.name), String::new()),
    };
    format!("{cursor} {name:<32} {size:>9}  {}", timestamp(hit.modified))
}

/// A time as `2026-01-02 09:30` (UTC), as the other screens show it.
pub(crate) fn timestamp(at: OffsetDateTime) -> String {
    at.format(format_description!("[year]-[month]-[day] [hour]:[minute]"))
        .unwrap_or_default()
}

/// Sizes in binary units with one decimal (truncated), such as `4.7 KiB`.
pub(crate) fn human_size(bytes: u64) -> String {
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

    fn typed(text: &str) -> State {
        let mut state = State::default();
        for c in text.chars() {
            update(&mut state, Msg::Action(Action::Type(c)));
        }
        state
    }

    fn hit(n: u128, name: &str) -> SearchHit {
        SearchHit {
            id: Uuid::from_u128(n),
            name: name.into(),
            kind: EntryKind::File,
            size: 2_048,
            modified: OffsetDateTime::UNIX_EPOCH,
        }
    }

    fn page(names: &[&str]) -> SearchPage {
        SearchPage {
            hits: (1..).zip(names).map(|(n, name)| hit(n, name)).collect(),
            more: false,
        }
    }

    fn reply(request: u64, result: Result<SearchPage, RemoteError>) -> Msg {
        Msg::Reply {
            request,
            query: "q".into(),
            result,
        }
    }

    #[test]
    fn typing_builds_the_query_and_enter_searches() {
        let mut state = typed("name ~ \"pla");
        update(&mut state, Msg::Action(Action::Erase));
        let cmds = update(&mut state, Msg::Action(Action::Submit));
        assert_eq!(
            cmds,
            [RootCmd::Search(Cmd::Search {
                request: 1,
                query: "name ~ \"pl".into(),
            })]
        );
        assert!(state.loading);
    }

    #[test]
    fn an_empty_query_sends_nothing() {
        let mut state = typed("   ");
        assert_eq!(
            update(&mut state, Msg::Action(Action::Submit)),
            [] as [RootCmd; 0]
        );
        assert!(!state.loading);
    }

    #[test]
    fn results_replace_the_table_and_the_cursor_stays_inside_it() {
        let mut state = typed("x");
        update(&mut state, Msg::Action(Action::Submit));
        update(&mut state, reply(1, Ok(page(&["a", "b"]))));
        assert_eq!(
            (state.loading, state.searched.as_deref()),
            (false, Some("q"))
        );
        for _ in 0..3 {
            update(&mut state, Msg::Action(Action::Down));
        }
        assert_eq!(state.selected().map(|h| h.name.as_str()), Some("b"));
        update(&mut state, Msg::Action(Action::Top));
        assert_eq!(state.cursor, 0);
    }

    #[test]
    fn a_late_reply_to_an_earlier_search_is_dropped() {
        let mut state = typed("x");
        update(&mut state, Msg::Action(Action::Submit));
        update(&mut state, Msg::Action(Action::Submit));
        update(&mut state, reply(1, Ok(page(&["old"]))));
        assert_eq!(state.results.hits, [] as [SearchHit; 0]);
        assert!(state.loading);
        update(&mut state, reply(2, Ok(page(&["new"]))));
        assert_eq!(state.results.hits[0].name, "new");
    }

    #[test]
    fn a_failure_goes_to_the_root_and_keeps_the_previous_results() {
        let mut state = typed("x");
        update(&mut state, Msg::Action(Action::Submit));
        update(&mut state, reply(1, Ok(page(&["a"]))));
        update(&mut state, Msg::Action(Action::Submit));
        let unavailable = RemoteError::Unavailable { retry_after: None };
        let cmds = update(&mut state, reply(2, Err(unavailable.clone())));
        assert_eq!(
            cmds,
            [RootCmd::Fail {
                screen: ScreenId::Search,
                error: unavailable.clone(),
            }]
        );
        update(&mut state, Msg::Failed(unavailable.clone()));
        assert!(!state.loading);
        assert_eq!(state.error, Some(unavailable));
        assert_eq!(state.results.hits.len(), 1, "nothing is hidden");
        assert_eq!(status(&state), "service unavailable; try again");
    }

    #[test]
    fn the_status_line_says_what_the_table_shows() {
        let mut state = State::default();
        assert!(status(&state).starts_with("Type a query"));
        state.searched = Some("name ~ \"zzz\"".into());
        assert_eq!(status(&state), "No results for name ~ \"zzz\"");
        state.results = page(&["a"]);
        assert_eq!(status(&state), "");
    }

    #[test]
    fn sizes_and_times_read_like_the_browsers() {
        assert_eq!(human_size(312), "312 B");
        assert_eq!(human_size(48_213), "47.0 KiB");
        assert_eq!(timestamp(OffsetDateTime::UNIX_EPOCH), "1970-01-01 00:00");
    }
}
