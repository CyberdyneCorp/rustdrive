//! Admin → Hooks (K9): the tenant's WebAssembly hook components with the selected one's recent
//! runs, and the bindings that attach components to commits. `Tab` moves between components and
//! bindings.
//!
//! - `t` test-runs the selected component on a sample (a JSON body is checked before sending)
//!   and shows each phase's outcome, labels, logs, time and fuel.
//! - `u` uploads a local `.wasm` component under a name.
//! - On a binding, `e` turns it on or off and `o` flips fail-open; turning fail-open on asks
//!   first, since a failing hook then lets the write through. `x` deletes a binding.

use std::path::PathBuf;

use termite::Node;
use uuid::Uuid;

use super::kit::dialog::{Dialog, Field, Intent, Line};
use super::kit::fmt::{self, stamp};
use super::kit::list::{Cell, Column, List, Moved, Row, column};
use super::kit::load::Load;
use super::kit::style::{Lines, Tone, badge, span};
use super::kit::{Shared, failure, top};
use super::{Action, Cmd as AdminCmd, Panel, Screen, needs, screen_key};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key};
use crate::remote::admin::types::{
    BindingChange, HookBinding, HookComponent, HookRun, HookSample, HookTest, Page, TestPhase,
};
use crate::remote::{Remote, RemoteResult};
use crate::screens::ScreenId;

const HERE: &[ScreenId] = &[Screen::Hooks.id()];

pub const BINDINGS: &[Binding] = &[
    screen_key(
        Action::SwitchPane,
        "Components or bindings",
        &[&[Key::Tab]],
        HERE,
        needs::HOOKS,
    ),
    screen_key(
        Action::Test,
        "Test-run the component",
        &[&[Key::Char('t')]],
        HERE,
        needs::HOOKS,
    ),
    screen_key(
        Action::Upload,
        "Upload a component (.wasm)",
        &[&[Key::Char('u')]],
        HERE,
        needs::HOOKS,
    ),
    screen_key(
        Action::ToggleEnabled,
        "Turn the binding on or off",
        &[&[Key::Char('e')]],
        HERE,
        needs::HOOKS,
    ),
    screen_key(
        Action::ToggleFailOpen,
        "Flip the binding's fail-open",
        &[&[Key::Char('o')]],
        HERE,
        needs::HOOKS,
    ),
    screen_key(
        Action::Remove,
        "Delete the binding",
        &[&[Key::Char('x')]],
        HERE,
        needs::HOOKS,
    ),
];

const COMPONENT_COLUMNS: &[Column] = &[
    column("Component", 18),
    column("Ver", 4),
    column("Size", 10),
    column("State", 10),
    column("Uploaded", 12),
];
const RUN_COLUMNS: &[Column] = &[
    column("When", 12),
    column("Trigger", 12),
    column("Outcome", 12),
    column("Time", 8),
    column("Fuel", 10),
    column("Reason", 30),
];
const BINDING_COLUMNS: &[Column] = &[
    column("Component", 18),
    column("Trigger", 12),
    column("Priority", 8),
    column("Enabled", 8),
    column("On failure", 14),
];

impl Row for HookComponent {
    fn cells(&self) -> Vec<Cell> {
        let tone = if self.state == "bound" {
            Tone::Ok
        } else {
            Tone::Muted
        };
        vec![
            Cell::toned(&self.name, Tone::Strong),
            Cell::number(self.version.to_string(), self.version),
            Cell::number(fmt::size(self.size), self.size),
            Cell::toned(&self.state, tone),
            Cell::muted(stamp(self.created_at)),
        ]
    }

    fn id(&self) -> String {
        self.id.to_string()
    }
}

fn outcome_tone(outcome: &str) -> Tone {
    match outcome {
        "accepted" | "ok" | "succeeded" => Tone::Ok,
        "rejected" => Tone::Warn,
        _ => Tone::Bad,
    }
}

impl Row for HookRun {
    fn cells(&self) -> Vec<Cell> {
        let tone = outcome_tone(&self.outcome);
        vec![
            Cell::muted(stamp(self.at)),
            Cell::text(&self.trigger),
            Cell::toned(badge(&self.outcome, tone), tone),
            Cell::number(format!("{} ms", self.duration_ms), self.duration_ms),
            Cell::number(self.fuel.to_string(), self.fuel),
            Cell::muted(self.reason.clone().unwrap_or_default()),
        ]
    }

    fn id(&self) -> String {
        format!("{}{}", self.at, self.trigger)
    }
}

/// A binding with its component's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bound {
    pub binding: HookBinding,
    pub name: String,
}

impl Row for Bound {
    fn cells(&self) -> Vec<Cell> {
        let b = &self.binding;
        let enabled = if b.enabled {
            Cell::toned(badge("on", Tone::Ok), Tone::Ok)
        } else {
            Cell::toned(badge("off", Tone::Muted), Tone::Muted)
        };
        let failure = if b.fail_open {
            Cell::toned(badge("fail open", Tone::Warn), Tone::Warn)
        } else {
            Cell::toned(badge("fail closed", Tone::Ok), Tone::Ok)
        };
        vec![
            Cell::toned(&self.name, Tone::Strong),
            Cell::text(&b.trigger),
            Cell::number(b.priority.to_string(), b.priority),
            enabled,
            failure,
        ]
    }

    fn id(&self) -> String {
        self.binding.id.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pane {
    #[default]
    Components,
    Bindings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub components: List<HookComponent>,
    pub runs: List<HookRun>,
    pub bindings: List<Bound>,
    pub focus: Pane,
    pub load: Load,
    pub runs_load: Load,
    pub bindings_load: Load,
    /// The component whose runs are shown.
    pub showing: Option<Uuid>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            components: List::new(COMPONENT_COLUMNS),
            runs: List::new(RUN_COLUMNS),
            bindings: List::new(BINDING_COLUMNS),
            focus: Pane::Components,
            load: Load::default(),
            runs_load: Load::default(),
            bindings_load: Load::default(),
            showing: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Loaded {
        request: u64,
        more: bool,
        result: RemoteResult<Page<HookComponent>>,
    },
    Runs {
        request: u64,
        id: Uuid,
        result: RemoteResult<Page<HookRun>>,
    },
    Bindings {
        request: u64,
        more: bool,
        result: RemoteResult<Page<HookBinding>>,
    },
    Tested {
        id: Uuid,
        result: RemoteResult<HookTest>,
    },
    Uploaded(RemoteResult<HookComponent>),
    Changed {
        id: Uuid,
        change: BindingChange,
        result: RemoteResult<HookBinding>,
    },
    Deleted {
        id: Uuid,
        result: RemoteResult<()>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load { request: u64, page: Option<String> },
    Runs { request: u64, id: Uuid },
    Bindings { request: u64, page: Option<String> },
    Test { id: Uuid, sample: HookSample },
    Upload { name: String, path: PathBuf },
    Change { id: Uuid, change: BindingChange },
    Delete(Uuid),
}

fn cmd(cmd: Cmd) -> RootCmd {
    RootCmd::Admin(AdminCmd::Hooks(cmd))
}

/// The test form's values as a sample, or the field to fix and why. A JSON sample must parse.
fn sample(values: &[String]) -> Result<HookSample, (usize, String)> {
    let value = |at: usize| values.get(at).map_or("", |v| v.trim()).to_owned();
    let (name, mime_type, body) = (value(0), value(1), value(2));
    if name.is_empty() {
        return Err((0, "Name the sample file, such as invoice.json.".to_owned()));
    }
    if !mime_type.contains('/') {
        return Err((1, "A MIME type, such as application/json.".to_owned()));
    }
    if mime_type.contains("json")
        && let Err(error) = serde_json::from_str::<serde_json::Value>(&body)
    {
        return Err((2, format!("Not valid JSON: {error}.")));
    }
    Ok(HookSample {
        name,
        mime_type,
        body,
    })
}

/// The upload form's values, or the field to fix and why.
fn upload(values: &[String]) -> Result<(String, PathBuf), (usize, &'static str)> {
    let name = values.first().map_or("", |v| v.trim()).to_owned();
    let path = values.get(1).map_or("", |v| v.trim());
    let valid = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if name.is_empty() || name.len() > 100 || !valid {
        return Err((0, "1 to 100 of letters, digits, -, _ and ."));
    }
    let wasm = std::path::Path::new(path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("wasm"));
    if !wasm {
        return Err((1, "The path of a local .wasm component."));
    }
    Ok((name, PathBuf::from(path)))
}

impl State {
    fn load(&mut self, more: bool) -> Vec<RootCmd> {
        let page = if more {
            self.components.next.clone()
        } else {
            None
        };
        let mut cmds: Vec<RootCmd> = self
            .load
            .begin()
            .map(|request| cmd(Cmd::Load { request, page }))
            .into_iter()
            .collect();
        if !more {
            cmds.extend(self.load_bindings(false));
        }
        cmds
    }

    /// The bindings (the first page, or the next).
    fn load_bindings(&mut self, more: bool) -> Vec<RootCmd> {
        let Some(request) = self.bindings_load.begin() else {
            return Vec::new();
        };
        let page = if more {
            self.bindings.next.clone()
        } else {
            None
        };
        vec![cmd(Cmd::Bindings { request, page })]
    }

    /// The runs follow the selected component.
    fn follow(&mut self) -> Vec<RootCmd> {
        let selected = self.components.selected().map(|c| c.id);
        if selected == self.showing {
            return Vec::new();
        }
        self.showing = selected;
        self.runs.replace(Vec::new(), None);
        self.load_runs()
    }

    /// The shown component's runs. A request in flight for another component is not doubled:
    /// its reply is dropped and this one sent then.
    fn load_runs(&mut self) -> Vec<RootCmd> {
        let Some(id) = self.showing else {
            return Vec::new();
        };
        let request = self.runs_load.begin();
        request
            .map(|request| cmd(Cmd::Runs { request, id }))
            .into_iter()
            .collect()
    }

    fn name_of(&self, component: Uuid) -> String {
        let found = self.components.rows().iter().find(|c| c.id == component);
        found.map_or_else(|| fmt::short(&component), |c| c.name.clone())
    }

    fn test(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let Some(component) = self.components.selected() else {
            return Vec::new();
        };
        shared.open(Dialog::form(
            Screen::Hooks,
            &format!("Test {} v{}", component.name, component.version),
            Intent::TestHook(component.id),
            vec![
                Field::text("File name", "sample.json"),
                Field::text("MIME type", "application/json"),
                Field::text("Body", "{\"hello\": \"world\"}")
                    .hint("checked as JSON when the type is JSON"),
            ],
        ))
    }

    fn change(&self, shared: &mut Shared, fail_open: bool) -> Vec<RootCmd> {
        let Some(bound) = self
            .bindings
            .selected()
            .filter(|_| self.focus == Pane::Bindings)
        else {
            shared.flash(Screen::Hooks, Tone::Muted, "Select a binding first (Tab).");
            return Vec::new();
        };
        let b = &bound.binding;
        if !fail_open {
            return vec![cmd(Cmd::Change {
                id: b.id,
                change: BindingChange::Enabled(!b.enabled),
            })];
        }
        if b.fail_open {
            return vec![cmd(Cmd::Change {
                id: b.id,
                change: BindingChange::FailOpen(false),
            })];
        }
        let body = vec![
            Line::plain(format!(
                "Let writes through when {} fails at {}?",
                bound.name, b.trigger
            )),
            Line::new(
                "A crash, a timeout or running out of fuel then accepts the write unchecked.",
                Tone::Warn,
            ),
        ];
        shared.open(Dialog::confirm(
            Screen::Hooks,
            "Fail open",
            Intent::FailOpen(b.id),
            body,
        ))
    }

    fn remove(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let Some(bound) = self
            .bindings
            .selected()
            .filter(|_| self.focus == Pane::Bindings)
        else {
            shared.flash(
                Screen::Hooks,
                Tone::Muted,
                "Select a binding first (Tab); components stay.",
            );
            return Vec::new();
        };
        let body = vec![Line::plain(format!(
            "Delete the binding of {} at {}? Writes are no longer checked by it.",
            bound.name, bound.binding.trigger
        ))];
        shared.open(Dialog::confirm(
            Screen::Hooks,
            "Delete a binding",
            Intent::DeleteBinding(bound.binding.id),
            body,
        ))
    }

    fn on_admin(&mut self, shared: &mut Shared, action: Action) -> Vec<RootCmd> {
        match action {
            Action::Reload => self.load(false),
            Action::SwitchPane => {
                self.focus = match self.focus {
                    Pane::Components => Pane::Bindings,
                    Pane::Bindings => Pane::Components,
                };
                Vec::new()
            }
            Action::Sort => {
                match self.focus {
                    Pane::Components => self.components.cycle_sort(),
                    Pane::Bindings => self.bindings.cycle_sort(),
                }
                self.follow()
            }
            Action::Test => self.test(shared),
            Action::Upload => shared.open(Dialog::form(
                Screen::Hooks,
                "Upload a component",
                Intent::UploadHook,
                vec![
                    Field::text("Name", "")
                        .hint("a new name, or an existing one for its next version"),
                    Field::text("File", "").hint("a local .wasm component"),
                ],
            )),
            Action::ToggleEnabled => self.change(shared, false),
            Action::ToggleFailOpen => self.change(shared, true),
            Action::Remove => self.remove(shared),
            _ => Vec::new(),
        }
    }

    fn list_action(&mut self, action: RootAction) -> Vec<RootCmd> {
        match self.focus {
            Pane::Components => match self.components.on_action(action) {
                Moved::LoadMore => {
                    let mut cmds = self.load(true);
                    cmds.extend(self.follow());
                    cmds
                }
                Moved::Moved => self.follow(),
                Moved::Ignored => Vec::new(),
            },
            Pane::Bindings => match self.bindings.on_action(action) {
                Moved::LoadMore => self.load_bindings(true),
                Moved::Moved | Moved::Ignored => Vec::new(),
            },
        }
    }

    fn loaded(&mut self, more: bool, result: RemoteResult<Page<HookComponent>>) -> Vec<RootCmd> {
        match result {
            Ok(page) => {
                if more {
                    self.components.append(page.rows, page.next);
                } else {
                    self.components.replace(page.rows, page.next);
                }
                self.load.succeeded();
                self.rename();
                self.follow()
            }
            Err(error) => {
                self.load.failed(&error);
                failure(Screen::Hooks, error)
            }
        }
    }

    /// Puts the components' names on the bindings.
    fn rename(&mut self) {
        let rows: Vec<Bound> = self.bindings.rows().to_vec();
        for bound in rows {
            let name = self.name_of(bound.binding.component);
            if name != bound.name {
                self.bindings.update(&bound.id(), Bound { name, ..bound });
            }
        }
    }

    fn bindings_loaded(
        &mut self,
        more: bool,
        result: RemoteResult<Page<HookBinding>>,
    ) -> Vec<RootCmd> {
        match result {
            Ok(page) => {
                let rows = page.rows.into_iter().map(|binding| Bound {
                    name: self.name_of(binding.component),
                    binding,
                });
                if more {
                    self.bindings.append(rows.collect(), page.next);
                } else {
                    self.bindings.replace(rows.collect(), page.next);
                }
                self.bindings_load.succeeded();
                Vec::new()
            }
            Err(error) => {
                self.bindings_load.failed(&error);
                failure(Screen::Hooks, error)
            }
        }
    }

    fn runs_loaded(&mut self, id: Uuid, result: RemoteResult<Page<HookRun>>) -> Vec<RootCmd> {
        if self.showing != Some(id) {
            // Another component was selected meanwhile.
            return self.load_runs();
        }
        match result {
            Ok(page) => {
                self.runs.replace(page.rows, page.next);
                self.runs_load.succeeded();
                Vec::new()
            }
            Err(error) => {
                self.runs_load.failed(&error);
                failure(Screen::Hooks, error)
            }
        }
    }

    fn tested(
        &mut self,
        shared: &mut Shared,
        id: Uuid,
        result: RemoteResult<HookTest>,
    ) -> Vec<RootCmd> {
        let test = match result {
            Ok(test) => test,
            Err(error) => {
                let failed: RemoteResult<()> = Err(error);
                return shared.settle(Screen::Hooks, &Intent::TestHook(id), &failed, String::new);
            }
        };
        if shared.dialog_for(&Intent::TestHook(id)).is_none() {
            return Vec::new();
        }
        let mut body = phase_lines("pre-commit", &test.pre_commit);
        if let Some(post) = &test.post_commit {
            body.push(Line::plain(""));
            body.extend(phase_lines("post-commit", post));
        }
        let title = format!("Test of {}", self.name_of(id));
        let mut cmds = shared.open(Dialog::detail(Screen::Hooks, &title, body, None));
        // The test is a run too.
        if self.showing == Some(id) {
            self.showing = None;
            cmds.extend(self.follow());
        }
        cmds
    }

    fn uploaded(
        &mut self,
        shared: &mut Shared,
        result: RemoteResult<HookComponent>,
    ) -> Vec<RootCmd> {
        let label = result
            .as_ref()
            .map(|c| format!("{} v{}", c.name, c.version))
            .unwrap_or_default();
        let mut cmds = shared.settle(Screen::Hooks, &Intent::UploadHook, &result, || {
            format!("Uploaded {label}; bind it to use it.")
        });
        if let Ok(component) = result {
            self.components.insert(component);
            self.focus = Pane::Components;
            cmds.extend(self.follow());
        }
        cmds
    }

    fn changed(
        &mut self,
        shared: &mut Shared,
        id: Uuid,
        change: BindingChange,
        result: RemoteResult<HookBinding>,
    ) -> Vec<RootCmd> {
        let intent = Intent::FailOpen(id);
        let text = match change {
            BindingChange::Enabled(true) => "The binding is on.",
            BindingChange::Enabled(false) => "The binding is off.",
            BindingChange::FailOpen(true) => "The binding now fails open.",
            BindingChange::FailOpen(false) => "The binding now fails closed.",
        };
        let cmds = shared.settle(Screen::Hooks, &intent, &result, || text.to_owned());
        if let Ok(binding) = result {
            let name = self.name_of(binding.component);
            self.bindings
                .update(&id.to_string(), Bound { binding, name });
        }
        cmds
    }
}

fn phase_lines(name: &str, phase: &TestPhase) -> Vec<Line> {
    let tone = outcome_tone(&phase.outcome);
    let mut lines = vec![Line::new(
        format!(
            "{name}: {}   {} ms · {} fuel",
            badge(&phase.outcome, tone),
            phase.duration_ms,
            phase.fuel
        ),
        tone,
    )];
    if let Some(reason) = &phase.reason {
        lines.push(Line::plain(format!("  reason  {reason}")));
    }
    if let Some(error) = &phase.error {
        lines.push(Line::new(format!("  error   {error}"), Tone::Bad));
    }
    if !phase.labels.is_empty() {
        lines.push(Line::plain(format!(
            "  labels  {}",
            phase.labels.join(", ")
        )));
    }
    for log in phase.logs.iter().take(8) {
        lines.push(Line::new(format!("  log     {log}"), Tone::Muted));
    }
    lines
}

fn refuse(shared: &mut Shared, field: usize, problem: impl Into<String>) -> Vec<RootCmd> {
    if let Some(dialog) = shared.dialog.as_mut() {
        dialog.busy = false;
        dialog.field_error(field, problem);
    }
    Vec::new()
}

pub fn update(state: &mut State, shared: &mut Shared, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Loaded {
            request,
            more,
            result,
        } if state.load.accept(request) => state.loaded(more, result),
        Msg::Runs {
            request,
            id,
            result,
        } if state.runs_load.accept(request) => state.runs_loaded(id, result),
        Msg::Bindings {
            request,
            more,
            result,
        } if state.bindings_load.accept(request) => state.bindings_loaded(more, result),
        Msg::Loaded { .. } | Msg::Runs { .. } | Msg::Bindings { .. } => Vec::new(),
        Msg::Tested { id, result } => state.tested(shared, id, result),
        Msg::Uploaded(result) => state.uploaded(shared, result),
        Msg::Changed { id, change, result } => state.changed(shared, id, change, result),
        Msg::Deleted { id, result } => {
            let cmds = shared.settle(Screen::Hooks, &Intent::DeleteBinding(id), &result, || {
                "Deleted the binding.".to_owned()
            });
            if result.is_ok() {
                state.bindings.remove(&id.to_string());
            }
            cmds
        }
    }
}

impl Panel for State {
    fn shown(&mut self, _shared: &mut Shared) -> Vec<RootCmd> {
        self.load(false)
    }

    fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd> {
        match action {
            RootAction::Admin(Action::Filter) => {
                let current = match self.focus {
                    Pane::Components => self.components.filter.clone(),
                    Pane::Bindings => self.bindings.filter.clone(),
                };
                shared.open(Dialog::form(
                    Screen::Hooks,
                    "Filter",
                    Intent::Filter(Screen::Hooks),
                    vec![Field::text("Contains", current)],
                ))
            }
            RootAction::Admin(action) => self.on_admin(shared, action),
            other => self.list_action(other),
        }
    }

    fn submit(&mut self, shared: &mut Shared, intent: Intent, values: Vec<String>) -> Vec<RootCmd> {
        match intent {
            Intent::TestHook(id) => match sample(&values) {
                Ok(sample) => vec![cmd(Cmd::Test { id, sample })],
                Err((field, problem)) => refuse(shared, field, problem),
            },
            Intent::UploadHook => match upload(&values) {
                Ok((name, path)) => vec![cmd(Cmd::Upload { name, path })],
                Err((field, problem)) => refuse(shared, field, problem),
            },
            Intent::FailOpen(id) => vec![cmd(Cmd::Change {
                id,
                change: BindingChange::FailOpen(true),
            })],
            Intent::DeleteBinding(id) => vec![cmd(Cmd::Delete(id))],
            Intent::Filter(_) => {
                let filter = values.into_iter().next().unwrap_or_default();
                match self.focus {
                    Pane::Components => self.components.set_filter(&filter),
                    Pane::Bindings => self.bindings.set_filter(&filter),
                }
                let mut cmds = shared.close();
                cmds.extend(self.follow());
                cmds
            }
            _ => Vec::new(),
        }
    }

    fn interrupted(&mut self) {
        self.load.interrupted();
        self.runs_load.interrupted();
        self.bindings_load.interrupted();
    }

    fn forget(&mut self) {
        let mut fresh = Self::default();
        fresh.load.request = self.load.request + 1;
        fresh.runs_load.request = self.runs_load.request + 1;
        fresh.bindings_load.request = self.bindings_load.request + 1;
        *self = fresh;
    }

    fn view(&self, shared: &Shared) -> Node {
        let mut out = Lines::new(Screen::Hooks.key_base());
        let detail = format!(
            "{} components · {} bindings · Tab switches tables",
            self.components.rows().len(),
            self.bindings.rows().len()
        );
        top(&mut out, shared, Screen::Hooks, &detail, &self.load);
        let focused = self.focus == Pane::Components;
        title(&mut out, "Components", focused);
        out.node(|key| self.components.view(key, 4, focused));
        let name = self
            .components
            .selected()
            .map_or_else(String::new, |c| format!(" of {}", c.name));
        out.spans(vec![span(format!("  Recent runs{name}"), Tone::Muted)]);
        out.node(|key| self.runs.view(key, 3, false));
        if self.runs.is_empty() && self.runs_load.loaded {
            out.text("  No runs yet: t test-runs it.", Tone::Muted);
        } else if self.runs.next.is_some() {
            out.text(
                "  The first 100 runs are shown; there are more.",
                Tone::Muted,
            );
        }
        out.blank();
        title(&mut out, "Bindings", !focused);
        out.node(|key| self.bindings.view(key, 3, !focused));
        out.text(
            "t test · u upload · e on/off · o fail-open · x delete binding",
            Tone::Muted,
        );
        out.column()
    }
}

fn title(out: &mut Lines, text: &str, focused: bool) {
    let (marker, tone) = if focused {
        ("▸ ", Tone::Accent)
    } else {
        ("  ", Tone::Muted)
    };
    out.spans(vec![span(format!("{marker}{text}"), tone)]);
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Msg {
    match cmd {
        Cmd::Load { request, page } => {
            let more = page.is_some();
            Msg::Loaded {
                request,
                more,
                result: remote.list_hooks(page).await,
            }
        }
        Cmd::Runs { request, id } => Msg::Runs {
            request,
            id,
            result: remote.hook_runs(id).await,
        },
        Cmd::Bindings { request, page } => Msg::Bindings {
            request,
            more: page.is_some(),
            result: remote.list_bindings(page).await,
        },
        Cmd::Test { id, sample } => Msg::Tested {
            id,
            result: remote.test_hook(id, sample).await,
        },
        Cmd::Upload { name, path } => Msg::Uploaded(remote.upload_hook(name, &path).await),
        Cmd::Change { id, change } => Msg::Changed {
            id,
            change,
            result: remote.change_binding(id, change).await,
        },
        Cmd::Delete(id) => Msg::Deleted {
            id,
            result: remote.delete_binding(id).await,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_owned()).collect()
    }

    #[test]
    fn a_json_sample_must_parse() {
        let ok = sample(&values(&["a.json", "application/json", "{\"a\": 1}"]));
        assert!(ok.is_ok());
        let Err((field, problem)) = sample(&values(&["a.json", "application/json", "{\"a\": "]))
        else {
            panic!("refused")
        };
        assert_eq!(field, 2);
        assert!(problem.starts_with("Not valid JSON"), "{problem}");
        assert!(sample(&values(&["a.txt", "text/plain", "not json"])).is_ok());
        assert_eq!(sample(&values(&["", "text/plain", ""])).unwrap_err().0, 0);
    }

    #[test]
    fn an_upload_needs_a_name_and_a_wasm_path() {
        assert!(upload(&values(&["scan", "/tmp/scan.wasm"])).is_ok());
        assert_eq!(upload(&values(&["", "/tmp/scan.wasm"])).unwrap_err().0, 0);
        assert_eq!(
            upload(&values(&["scan", "/tmp/scan.txt"])).unwrap_err().0,
            1
        );
    }
}
