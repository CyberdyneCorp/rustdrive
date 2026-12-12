//! Admin → Egress (K9): the hosts webhooks and hooks may reach. Edits are staged: `a` adds a
//! host (checked inline), `x` removes or restores one, and the table shows the difference with
//! the stored list. `w` shows that difference once more and saves on `y`; the server's own
//! validation errors stay in the dialog. `r` drops the staged edits and reloads.

use termite::Node;

use super::kit::dialog::{Dialog, Field, Intent, Line};
use super::kit::list::{Cell, Column, List, Row, column};
use super::kit::load::Load;
use super::kit::style::{Lines, Tone, badge};
use super::kit::{ROWS, Shared, failure, top};
use super::{Action, Cmd as AdminCmd, Panel, Screen, needs, screen_key};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key};
use crate::remote::admin::types::Egress;
use crate::remote::{Remote, RemoteResult};
use crate::screens::ScreenId;

const HERE: &[ScreenId] = &[Screen::Egress.id()];

pub const BINDINGS: &[Binding] = &[
    screen_key(
        Action::Add,
        "Add a host",
        &[&[Key::Char('a')]],
        HERE,
        needs::ADMIN_ROLE,
    ),
    screen_key(
        Action::Remove,
        "Remove or restore a host",
        &[&[Key::Char('x')]],
        HERE,
        needs::ADMIN_ROLE,
    ),
    screen_key(
        Action::Save,
        "Review and save the changes",
        &[&[Key::Char('w')]],
        HERE,
        needs::ADMIN_ROLE,
    ),
];

const COLUMNS: &[Column] = &[column("Host", 36), column("Change", 14)];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Kept,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub name: String,
    pub change: Change,
}

impl Row for Host {
    fn cells(&self) -> Vec<Cell> {
        let (word, tone) = match self.change {
            Change::Kept => ("stored", Tone::Muted),
            Change::Added => ("+ to add", Tone::Ok),
            Change::Removed => ("- to remove", Tone::Bad),
        };
        let host_tone = match self.change {
            Change::Kept => Tone::Plain,
            other => {
                if other == Change::Added {
                    Tone::Ok
                } else {
                    Tone::Bad
                }
            }
        };
        vec![Cell::toned(&self.name, host_tone), Cell::toned(word, tone)]
    }

    fn id(&self) -> String {
        self.name.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// What the server holds; `None` until loaded.
    pub stored: Option<Egress>,
    /// The stored hosts with the staged changes.
    pub list: List<Host>,
    pub load: Load,
}

impl Default for State {
    fn default() -> Self {
        Self {
            stored: None,
            list: List::new(COLUMNS),
            load: Load::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Loaded {
        request: u64,
        result: RemoteResult<Egress>,
    },
    Saved(RemoteResult<Egress>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load { request: u64 },
    Save(Egress),
}

fn cmd(cmd: Cmd) -> RootCmd {
    RootCmd::Admin(AdminCmd::Egress(cmd))
}

/// The server's rule for a host, checked before sending: lowercase, a name with a dot or a
/// `*.suffix` pattern.
pub fn check_host(host: &str) -> Result<(), &'static str> {
    if host.is_empty() {
        return Err("Enter a host.");
    }
    if host.chars().any(|c| c.is_ascii_uppercase()) {
        return Err("Hosts are lowercase.");
    }
    let name = host.strip_prefix("*.").unwrap_or(host);
    let allowed = name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-');
    if !allowed || name.contains("..") || name.starts_with('.') {
        return Err("A host name, or *.suffix, without a scheme, port or path.");
    }
    if !name.contains('.') {
        return Err("A full host name, such as hooks.example.com.");
    }
    Ok(())
}

impl State {
    fn load(&mut self) -> Vec<RootCmd> {
        self.load
            .begin()
            .map(|request| cmd(Cmd::Load { request }))
            .into_iter()
            .collect()
    }

    fn reset(&mut self, stored: Egress) {
        let rows = stored.iter().flatten().map(|name| Host {
            name: name.clone(),
            change: Change::Kept,
        });
        self.list.replace(rows.collect(), None);
        self.stored = Some(stored);
    }

    /// The list that saving would store.
    pub fn draft(&self) -> Vec<String> {
        let kept = self
            .list
            .rows()
            .iter()
            .filter(|h| h.change != Change::Removed);
        kept.map(|h| h.name.clone()).collect()
    }

    fn changes(&self) -> Vec<&Host> {
        self.list
            .rows()
            .iter()
            .filter(|h| h.change != Change::Kept)
            .collect()
    }

    fn toggle(&mut self) {
        let Some(host) = self.list.selected().cloned() else {
            return;
        };
        match host.change {
            Change::Added => self.list.remove(&host.name),
            Change::Kept | Change::Removed => {
                let change = if host.change == Change::Kept {
                    Change::Removed
                } else {
                    Change::Kept
                };
                self.list
                    .update(&host.name.clone(), Host { change, ..host });
            }
        }
    }

    fn review(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let changes = self.changes();
        if changes.is_empty() {
            shared.flash(Screen::Egress, Tone::Muted, "Nothing to save.");
            return Vec::new();
        }
        let mut body = vec![Line::plain("Save these changes to the egress allowlist?")];
        for host in changes {
            body.push(match host.change {
                Change::Added => Line::new(format!("  + {}", host.name), Tone::Ok),
                _ => Line::new(format!("  - {}", host.name), Tone::Bad),
            });
        }
        if self.draft().is_empty() {
            body.push(Line::new(
                "The list becomes empty: no host can be reached.",
                Tone::Warn,
            ));
        }
        shared.open(Dialog::confirm(
            Screen::Egress,
            "Egress allowlist",
            Intent::SaveEgress,
            body,
        ))
    }

    fn add(&mut self, shared: &mut Shared, host: String) -> Vec<RootCmd> {
        if let Err(problem) = check_host(&host) {
            if let Some(dialog) = shared.dialog.as_mut() {
                dialog.busy = false;
                dialog.field_error(0, problem);
            }
            return Vec::new();
        }
        match self.list.rows().iter().find(|h| h.name == host).cloned() {
            Some(existing) if existing.change == Change::Removed => {
                self.list.update(
                    &host,
                    Host {
                        change: Change::Kept,
                        ..existing
                    },
                );
            }
            Some(_) => {}
            None => self.list.insert(Host {
                name: host,
                change: Change::Added,
            }),
        }
        shared.close()
    }
}

pub fn update(state: &mut State, shared: &mut Shared, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Loaded { request, result } if state.load.accept(request) => match result {
            Ok(stored) => {
                state.reset(stored);
                state.load.succeeded();
                Vec::new()
            }
            Err(error) => {
                state.load.failed(&error);
                failure(Screen::Egress, error)
            }
        },
        Msg::Loaded { .. } => Vec::new(),
        Msg::Saved(result) => {
            let cmds = shared.settle(Screen::Egress, &Intent::SaveEgress, &result, || {
                "The allowlist was saved.".to_owned()
            });
            if let Ok(stored) = result {
                state.reset(stored);
            }
            cmds
        }
    }
}

impl Panel for State {
    fn shown(&mut self, _shared: &mut Shared) -> Vec<RootCmd> {
        // Staged edits survive leaving the screen; only `r` drops them.
        if self.stored.is_some() {
            return Vec::new();
        }
        self.load()
    }

    fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd> {
        let RootAction::Admin(action) = action else {
            self.list.on_action(action);
            return Vec::new();
        };
        match action {
            Action::Reload => self.load(),
            Action::Sort => {
                self.list.cycle_sort();
                Vec::new()
            }
            Action::Filter => shared.open(Dialog::form(
                Screen::Egress,
                "Filter",
                Intent::Filter(Screen::Egress),
                vec![Field::text("Contains", self.list.filter.clone())],
            )),
            Action::Add => shared.open(Dialog::form(
                Screen::Egress,
                "Add a host",
                Intent::AddHost,
                vec![Field::text("Host", "").hint("such as hooks.example.com or *.example.org")],
            )),
            Action::Remove => {
                self.toggle();
                Vec::new()
            }
            Action::Save => self.review(shared),
            _ => Vec::new(),
        }
    }

    fn submit(&mut self, shared: &mut Shared, intent: Intent, values: Vec<String>) -> Vec<RootCmd> {
        let first = values.into_iter().next().unwrap_or_default();
        match intent {
            Intent::AddHost => self.add(shared, first),
            Intent::SaveEgress => vec![cmd(Cmd::Save(Some(self.draft())))],
            Intent::Filter(_) => {
                self.list.set_filter(&first);
                shared.close()
            }
            _ => Vec::new(),
        }
    }

    fn interrupted(&mut self) {
        self.load.interrupted();
    }

    fn forget(&mut self) {
        let mut fresh = Self::default();
        fresh.load.request = self.load.request + 1;
        *self = fresh;
    }

    fn view(&self, shared: &Shared) -> Node {
        let mut out = Lines::new(Screen::Egress.key_base());
        let pending = self.changes().len();
        let detail = match (&self.stored, pending) {
            (Some(None), 0) => "no allowlist: every public host can be reached".to_owned(),
            (_, 0) => format!(
                "{} hosts · webhooks and hooks may reach only these",
                self.list.rows().len()
            ),
            (_, n) => format!("{n} unsaved changes · w reviews and saves, r discards"),
        };
        top(&mut out, shared, Screen::Egress, &detail, &self.load);
        out.node(|key| self.list.view(key, ROWS - 1, true));
        out.text(self.list.status(), Tone::Muted);
        if pending > 0 {
            out.text(badge("Changes are not saved yet.", Tone::Warn), Tone::Warn);
        }
        out.column()
    }
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Msg {
    match cmd {
        Cmd::Load { request } => Msg::Loaded {
            request,
            result: remote.egress().await,
        },
        Cmd::Save(hosts) => Msg::Saved(remote.set_egress(hosts).await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_checked_like_the_server_does() {
        assert!(check_host("hooks.example.com").is_ok());
        assert!(check_host("*.example.org").is_ok());
        for bad in [
            "",
            "Hooks.example.com",
            "https://x.com",
            "x.com:443",
            "localhost",
            "a..b",
        ] {
            assert!(check_host(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn staged_changes_make_the_draft() {
        let mut state = State::default();
        state.reset(Some(vec!["a.example".into(), "b.example".into()]));
        let mut shared = Shared::default();
        state.add(&mut shared, "c.example".into());
        state.list.select(|h| h.name == "a.example");
        state.toggle();
        assert_eq!(state.draft(), ["c.example", "b.example"]);
        assert_eq!(state.changes().len(), 2);
        // Removing an added host drops it; removing again restores a stored one.
        state.list.select(|h| h.name == "c.example");
        state.toggle();
        state.list.select(|h| h.name == "a.example");
        state.toggle();
        assert_eq!(state.draft(), ["a.example", "b.example"]);
        assert!(state.list.rows().iter().all(|h| h.change == Change::Kept));
    }
}
