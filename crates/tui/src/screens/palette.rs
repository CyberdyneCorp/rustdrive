//! The command palette (`:`): every action of the binding table with its keys and where it
//! applies, filtered by what is typed. Enter closes the palette and runs the selected action as
//! if its key had been pressed, so `:share` Enter opens the share form for the node selected in
//! the browser.
//!
//! Actions with a need (audit verify needs `drive.admin.audit`) are listed only when
//! `GET /v1/me` granted it (decisions D-4c.7 C8 and K8); the root checks again when the action
//! runs, and the server enforces it. The palette's full listing is the bindings table of
//! `docs/tui.md` ([`markdown_table`]), so the two cannot drift apart.

use std::fmt::Write as _;

use termite::Node;

use crate::caps::Capabilities;
use crate::cmd::Cmd as RootCmd;
use crate::keys::{self, Action, Binding, Scope};
use crate::msg::Msg as RootMsg;
use crate::remote::{Remote, RemoteError};
use crate::screens::ScreenId;

/// Rows shown at once; the list scrolls to keep the selection in view.
const VISIBLE: usize = 12;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// What is typed: entries whose label contains it (ignoring case) are listed.
    pub filter: String,
    /// The selected row of the filtered list.
    pub cursor: usize,
    /// The caller's capabilities when the palette opened.
    pub caps: Capabilities,
}

impl State {
    /// The bindings listed for the current filter, in table order.
    pub fn entries(&self) -> Vec<&'static Binding> {
        let filter = self.filter.to_lowercase();
        offered(&self.caps)
            .into_iter()
            .filter(|b| b.label.to_lowercase().contains(&filter))
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Action(Action),
    /// The palette has no commands, so nothing of its own fails.
    Failed(RemoteError),
    /// Sent by the root when the palette opens, with the caller's capabilities.
    Open {
        caps: Capabilities,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {}

pub fn update(state: &mut State, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Open { caps } => {
            *state = State {
                caps,
                ..State::default()
            };
            Vec::new()
        }
        Msg::Action(action) => on_action(state, action),
        Msg::Failed(_) => Vec::new(),
    }
}

fn on_action(state: &mut State, action: Action) -> Vec<RootCmd> {
    let last = state.entries().len().saturating_sub(1);
    match action {
        Action::Type(c) => {
            state.filter.push(c);
            state.cursor = 0;
        }
        Action::Erase => {
            state.filter.pop();
            state.cursor = 0;
        }
        Action::Down => state.cursor = (state.cursor + 1).min(last),
        Action::Up => state.cursor = state.cursor.saturating_sub(1),
        Action::Top => state.cursor = 0,
        Action::Bottom => state.cursor = last,
        Action::Submit => return submit(state),
        _ => {}
    }
    Vec::new()
}

/// Closes the palette, then runs the selected action over the page beneath it.
fn submit(state: &State) -> Vec<RootCmd> {
    match state.entries().get(state.cursor) {
        Some(binding) => vec![
            RootCmd::Action(Action::Back),
            RootCmd::Action(binding.action),
        ],
        None => Vec::new(),
    }
}

#[allow(
    clippy::unused_async,
    reason = "the palette has no commands; the signature is the one every screen shares"
)]
pub async fn run(cmd: Cmd, _remote: &dyn Remote) -> RootMsg {
    match cmd {}
}

pub fn view(state: &State) -> Node {
    let base = ScreenId::Palette.key_base();
    let entries = state.entries();
    let mut rows = vec![Node::label(base + 1, format!(":{}_", state.filter))];
    if entries.is_empty() {
        rows.push(Node::label(base + 2, "No matching command."));
    }
    let first = (state.cursor + 1).saturating_sub(VISIBLE);
    let shown = entries.iter().enumerate().skip(first).take(VISIBLE);
    rows.extend(shown.map(|(index, binding)| {
        let cursor = if index == state.cursor { ">" } else { " " };
        let line = format!("{cursor} {}", line(binding));
        Node::label(base + 10 + index as u64, line.trim_end().to_owned())
    }));
    Node::column(base, rows)
}

/// The bindings the palette lists to a caller with these capabilities: the whole table, less
/// the actions whose need is missing.
pub fn offered(caps: &Capabilities) -> Vec<&'static Binding> {
    keys::bindings().filter(|b| caps.allows(b.need)).collect()
}

/// One palette row: keys, label and where the action applies.
pub fn line(binding: &Binding) -> String {
    format!(
        "{:<16} {:<28} {}",
        keys_of(binding),
        binding.label,
        scope_of(binding)
    )
}

/// The keys, or `(palette)` for an action reachable from the palette only.
pub fn keys_of(binding: &Binding) -> String {
    if binding.keys.is_empty() {
        "(palette)".to_owned()
    } else {
        binding.keys_label()
    }
}

/// Where the action applies: `everywhere`, or the screens' titles.
pub fn scope_of(binding: &Binding) -> String {
    let titles = |screens: &mut dyn Iterator<Item = ScreenId>| {
        screens.map(ScreenId::title).collect::<Vec<_>>().join(", ")
    };
    match binding.scope {
        Scope::Global => "everywhere".to_owned(),
        Scope::Lists => titles(&mut ScreenId::all().filter(|s| s.is_list())),
        Scope::Forms => titles(&mut ScreenId::all().filter(|s| s.is_form())),
        Scope::Screens(screens) => titles(&mut screens.iter().copied()),
    }
}

/// The palette's full listing (every action, as an admin sees it) as the Markdown table of
/// `docs/tui.md`.
pub fn markdown_table() -> String {
    let mut table = String::from("| Keys | Action | Where | Needs |\n| --- | --- | --- | --- |\n");
    for binding in keys::bindings() {
        let keys = keys_of(binding).replace('|', "\\|");
        let needs = binding
            .need
            .map_or_else(String::new, |need| format!("`{need}`"));
        let _ = writeln!(
            table,
            "| `{keys}` | {} | {} | {needs} |",
            binding.label,
            scope_of(binding)
        );
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys;

    fn open(permissions: &[&str]) -> State {
        let mut state = State::default();
        let caps = Capabilities {
            permissions: permissions.iter().map(|p| (*p).to_owned()).collect(),
            ..Capabilities::default()
        };
        update(&mut state, Msg::Open { caps });
        state
    }

    fn type_text(state: &mut State, text: &str) {
        for c in text.chars() {
            update(state, Msg::Action(Action::Type(c)));
        }
    }

    fn labels(state: &State) -> Vec<&'static str> {
        state.entries().iter().map(|b| b.label).collect()
    }

    #[test]
    fn it_lists_every_action_of_the_table() {
        // A caller holding everything any binding needs.
        let mut caps = Capabilities::default();
        for need in keys::bindings().filter_map(|b| b.need) {
            let (set, name) = match need {
                crate::caps::Need::Permission(p) => (&mut caps.permissions, p),
                crate::caps::Need::Role(r) => (&mut caps.roles, r),
                crate::caps::Need::Scope(s) => (&mut caps.scopes, s),
                crate::caps::Need::Install(i) => (&mut caps.install, i),
            };
            set.insert(name.to_owned());
        }
        let mut state = State::default();
        update(&mut state, Msg::Open { caps });
        assert_eq!(state.entries().len(), keys::bindings().count());
    }

    #[test]
    fn audit_verify_is_listed_only_with_the_permission() {
        let mut member = open(&[]);
        type_text(&mut member, "audit");
        assert_eq!(labels(&member), [] as [&str; 0]);
        let mut admin = open(&[keys::AUDIT_PERMISSION]);
        type_text(&mut admin, "audit");
        assert_eq!(labels(&admin), ["Verify the audit log"]);
    }

    #[test]
    fn typing_filters_and_enter_closes_the_palette_then_runs_the_action() {
        let mut state = open(&[]);
        type_text(&mut state, "SHARE");
        assert_eq!(labels(&state), ["Share"]);
        assert_eq!(
            update(&mut state, Msg::Action(Action::Submit)),
            [
                RootCmd::Action(Action::Back),
                RootCmd::Action(Action::Share)
            ]
        );
    }

    #[test]
    fn enter_with_nothing_listed_does_nothing() {
        let mut state = open(&[]);
        type_text(&mut state, "zzz");
        assert_eq!(
            update(&mut state, Msg::Action(Action::Submit)),
            [] as [RootCmd; 0]
        );
    }

    #[test]
    fn the_cursor_moves_within_the_list_and_resets_when_the_filter_changes() {
        let mut state = open(&[]);
        type_text(&mut state, "show");
        assert_eq!(labels(&state).len(), 6);
        for _ in 0..10 {
            update(&mut state, Msg::Action(Action::Down));
        }
        assert_eq!(state.cursor, 5);
        update(&mut state, Msg::Action(Action::Erase));
        assert_eq!(state.cursor, 0);
        update(&mut state, Msg::Action(Action::Bottom));
        assert_eq!(state.entries()[state.cursor].label, "Show transfers");
    }

    #[test]
    fn transfers_is_a_palette_entry_for_the_files_sub_tab() {
        let mut state = open(&[]);
        type_text(&mut state, "show trans");
        assert_eq!(
            update(&mut state, Msg::Action(Action::Submit)),
            [
                RootCmd::Action(Action::Back),
                RootCmd::Action(Action::Show(ScreenId::Queue))
            ]
        );
    }

    #[test]
    fn opening_again_starts_fresh_with_the_new_capabilities() {
        let mut state = open(&[keys::AUDIT_PERMISSION]);
        type_text(&mut state, "x");
        let caps = Capabilities::default();
        update(&mut state, Msg::Open { caps });
        assert_eq!(state, State::default());
    }

    #[test]
    fn rows_show_keys_label_and_scope() {
        let find = |action| keys::bindings().find(|b| b.action == action).unwrap();
        assert_eq!(
            line(find(Action::Quit)).trim_end(),
            "q, Ctrl+c        Quit                         everywhere"
        );
        assert_eq!(keys_of(find(Action::AuditVerify)), "(palette)");
        assert_eq!(
            scope_of(find(Action::Down)),
            "Browser, Transfers, Activity, Search, Commands, Jobs, Groups, Audit, Egress, \
             Webhooks, Hooks, Credits, Buckets, Access keys, Sites"
        );
        assert_eq!(
            scope_of(find(Action::Submit)),
            "Sign in, Search, Commands, Share, Edit"
        );
    }

    #[test]
    fn the_markdown_table_has_one_row_per_binding() {
        let table = markdown_table();
        assert_eq!(table.lines().count(), keys::bindings().count() + 2);
        assert!(
            table.contains(
                "| `(palette)` | Verify the audit log | everywhere | `drive.admin.audit` |"
            )
        );
    }
}
