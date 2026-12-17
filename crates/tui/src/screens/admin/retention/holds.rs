//! The legal holds half: the holds, active ones unless `v` adds the lifted, and the targets of
//! one of them (`Enter`). `p` places a hold, `t` adds targets to one, and `u` lifts one with a
//! reason and its name typed. The server names targets by ID only.

use uuid::Uuid;

use super::super::kit::Shared;
use super::super::kit::dialog::{Dialog, Field, Intent, Line};
use super::super::kit::fmt;
use super::super::kit::list::{Cell, Column, Row, column};
use super::super::kit::load::Load;
use super::super::kit::paged::{Handled, Paged};
use super::super::kit::style::{Lines, Tone, span};
use super::super::{Action, Screen};
use super::{Cmd as RetentionCmd, cmd, refuse};
use crate::cmd::Cmd as RootCmd;
use crate::keys::Action as RootAction;
use crate::remote::admin::types::{
    HeldTarget, Hold, HoldChange, HoldOn, HoldTarget, NewHold, Page,
};
use crate::remote::{Remote, RemoteResult};

const COLUMNS: &[Column] = &[
    column("Hold", 28),
    column("State", 8),
    column("Targets", 14),
    column("Placed", 16),
    column("By", 20),
];

const TARGET_COLUMNS: &[Column] = &[
    column("Kind", 6),
    column("ID", 36),
    column("Note", 16),
    column("Added", 11),
    column("By", 20),
];

/// Rows of the holds' table; the selected hold's details are below it.
const HEIGHT: usize = 7;
/// Rows of the targets' table.
const TARGETS_HEIGHT: usize = 11;
/// What a person may put on one hold.
const MAX_TARGETS: usize = 1000;
const MAX_NAME: usize = 200;
const MAX_REASON: usize = 2000;
/// Partly deleted targets a dialog lists; the targets' table marks them all.
const LISTED: usize = 8;

impl Row for Hold {
    fn cells(&self) -> Vec<Cell> {
        let state = match self.lifted {
            None => Cell::toned("active", Tone::Ok),
            Some(_) => Cell::muted("lifted"),
        };
        let targets = match self.moved {
            0 => self.targets.to_string(),
            moved => format!("{} (+{moved} moved)", self.targets),
        };
        vec![
            Cell::toned(&self.name, Tone::Strong),
            state,
            Cell::number(targets, self.targets + self.moved),
            Cell::muted(fmt::when(self.placed_at)),
            Cell::muted(&self.placed_by),
        ]
    }

    fn id(&self) -> String {
        self.id.to_string()
    }
}

/// A target and whether part of it was deleted before the hold was placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetRow {
    held: HeldTarget,
    partly_deleted: bool,
}

impl Row for TargetRow {
    fn cells(&self) -> Vec<Cell> {
        let note = match (self.partly_deleted, self.held.moved) {
            (true, _) => Cell::toned("partly deleted", Tone::Bad),
            (false, true) => Cell::muted("added by a move"),
            (false, false) => Cell::muted(""),
        };
        vec![
            Cell::text(self.held.target.kind),
            Cell::toned(&self.held.target.id, Tone::Strong),
            note,
            Cell::muted(fmt::stamp(self.held.added_at)),
            Cell::muted(self.held.added_by.as_deref().unwrap_or("the system")),
        ]
    }

    fn id(&self) -> String {
        format!("{} {}", self.held.target.kind, self.held.target.id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub holds: Paged<Hold>,
    /// Lifted holds are listed too.
    pub lifted_too: bool,
    /// The hold whose targets show instead of the list.
    pub showing: Option<Uuid>,
    pub targets: Paged<TargetRow>,
    /// Targets the server reported as partly deleted in this session, by hold.
    partly: Vec<(Uuid, HoldTarget)>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            holds: Paged::new(COLUMNS),
            lifted_too: false,
            showing: None,
            targets: Paged::new(TARGET_COLUMNS),
            partly: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Loaded {
        request: u64,
        more: bool,
        result: RemoteResult<Page<Hold>>,
    },
    Targets {
        request: u64,
        more: bool,
        result: RemoteResult<Page<HeldTarget>>,
    },
    Placed(RemoteResult<Box<HoldChange>>),
    Added {
        hold: Uuid,
        result: RemoteResult<Box<HoldChange>>,
    },
    Lifted {
        hold: Uuid,
        result: RemoteResult<Box<Hold>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load {
        request: u64,
        lifted: bool,
        page: Option<String>,
    },
    Targets {
        request: u64,
        hold: Uuid,
        page: Option<String>,
    },
    Place(NewHold),
    AddTargets {
        hold: Uuid,
        targets: Vec<HoldOn>,
    },
    Lift {
        hold: Uuid,
        name: String,
        reason: String,
    },
}

fn send(holds: Cmd) -> Vec<RootCmd> {
    vec![cmd(RetentionCmd::Holds(holds))]
}

impl State {
    /// Loads the table shown from its first page.
    pub fn load(&mut self) -> Vec<RootCmd> {
        match self.showing {
            Some(_) => self.load_targets(),
            None => self.load_holds(),
        }
    }

    fn load_holds(&mut self) -> Vec<RootCmd> {
        let lifted = self.lifted_too;
        let request = self.holds.load.restart();
        request.map_or_else(Vec::new, |request| {
            send(Cmd::Load {
                request,
                lifted,
                page: None,
            })
        })
    }

    fn load_targets(&mut self) -> Vec<RootCmd> {
        let Some(hold) = self.showing else {
            return Vec::new();
        };
        let request = self.targets.load.restart();
        request.map_or_else(Vec::new, |request| {
            send(Cmd::Targets {
                request,
                hold,
                page: None,
            })
        })
    }

    /// The next page of the table shown.
    fn load_more(&mut self) -> Vec<RootCmd> {
        let lifted = self.lifted_too;
        let next = match self.showing {
            Some(hold) => self
                .targets
                .begin(true)
                .map(|(request, page)| Cmd::Targets {
                    request,
                    hold,
                    page,
                }),
            None => self.holds.begin(true).map(|(request, page)| Cmd::Load {
                request,
                lifted,
                page,
            }),
        };
        next.map_or_else(Vec::new, send)
    }

    pub fn interrupted(&mut self) {
        self.holds.load.interrupted();
        self.targets.load.interrupted();
    }

    pub fn forget(&mut self) {
        self.holds.forget();
        self.targets.forget();
        self.lifted_too = false;
        self.showing = None;
        self.partly.clear();
    }

    pub fn heading(&self) -> (&'static str, &Load) {
        match self.showing {
            Some(_) => (
                "t adds targets, u lifts the hold, h goes back to the holds",
                &self.targets.load,
            ),
            None => (
                "p places, t adds targets, u lifts, Enter targets, v lifted ones",
                &self.holds.load,
            ),
        }
    }

    pub fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd> {
        let handled = match self.showing {
            Some(_) => self.targets.on_action(shared, Screen::Retention, &action),
            None => self.holds.on_action(shared, Screen::Retention, &action),
        };
        match handled {
            Handled::Yes(cmds) => return cmds,
            Handled::More => return self.load_more(),
            Handled::No => {}
        }
        match action {
            RootAction::Admin(Action::PlaceHold) => place(shared),
            RootAction::Admin(Action::AddTargets) => self.extend(shared),
            RootAction::Admin(Action::LiftHold) => self.lift(shared),
            RootAction::Admin(Action::Open) => self.open(),
            RootAction::Admin(Action::Leave) => {
                self.showing = None;
                Vec::new()
            }
            RootAction::Admin(Action::LiftedToo) if self.showing.is_none() => {
                self.lifted_too = !self.lifted_too;
                self.load_holds()
            }
            _ => Vec::new(),
        }
    }

    pub fn submit(
        &mut self,
        shared: &mut Shared,
        intent: &Intent,
        values: &[String],
    ) -> Vec<RootCmd> {
        match *intent {
            Intent::Filter(_) if self.showing.is_some() => self.targets.filtered(shared, values),
            Intent::Filter(_) => self.holds.filtered(shared, values),
            Intent::PlaceHold => match new_hold(values) {
                Ok(hold) => send(Cmd::Place(hold)),
                Err((field, problem)) => refuse(shared, field, problem),
            },
            Intent::AddHoldTargets(hold) => match targets(values) {
                Ok(targets) => send(Cmd::AddTargets { hold, targets }),
                Err((field, problem)) => refuse(shared, field, problem),
            },
            Intent::LiftHold(hold) => match values {
                [name, reason] => match check_reason(reason) {
                    Ok(reason) => send(Cmd::Lift {
                        hold,
                        name: name.clone(),
                        reason,
                    }),
                    Err(problem) => refuse(shared, 1, problem),
                },
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// Shows the selected hold's targets.
    fn open(&mut self) -> Vec<RootCmd> {
        let selected = self.holds.list.selected().map(|hold| hold.id);
        let Some(hold) = selected.filter(|_| self.showing.is_none()) else {
            return Vec::new();
        };
        self.targets.list.replace(Vec::new(), None);
        self.targets.list.set_filter("");
        self.targets.load.loaded = false;
        self.showing = Some(hold);
        self.load_targets()
    }

    /// The hold the keys act on: the one whose targets show, else the selected one.
    fn current(&self) -> Option<&Hold> {
        match self.showing {
            Some(id) => self.holds.list.rows().iter().find(|hold| hold.id == id),
            None => self.holds.list.selected(),
        }
    }

    /// [`State::current`], if it is active.
    fn active(&self, shared: &mut Shared) -> Option<&Hold> {
        let hold = self.current()?;
        if hold.lifted.is_some() {
            let text = "This hold is lifted. Place a new one instead.";
            shared.flash(Screen::Retention, Tone::Warn, text);
            return None;
        }
        Some(hold)
    }

    fn extend(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let Some(hold) = self.active(shared) else {
            return Vec::new();
        };
        let dialog = Dialog::form(
            Screen::Retention,
            "Add targets to a hold",
            Intent::AddHoldTargets(hold.id),
            target_fields(),
        );
        shared.open(dialog.with_body(vec![
            Line::plain(format!("The hold {}.", hold.name)),
            Line::new("Targets cannot be taken off again.", Tone::Muted),
        ]))
    }

    fn lift(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let Some(hold) = self.active(shared) else {
            return Vec::new();
        };
        let dialog = Dialog::typed(
            Screen::Retention,
            "Lift a legal hold",
            Intent::LiftHold(hold.id),
            "Name of the hold",
            hold.name.clone(),
        );
        shared.open_typed(dialog.with_field(Field::text("Reason", "")).with_body(vec![
            Line::plain("To lift this hold, type its name and a reason:"),
            Line::new(hold.name.clone(), Tone::Strong),
            Line::new("A lifted hold cannot be made active again.", Tone::Warn),
            Line::plain("Its content can then be deleted, unless another hold covers it."),
            Line::new(
                "Automatic deletion waits 7 more days. A person can delete it at once.",
                Tone::Muted,
            ),
        ]))
    }

    fn loaded(
        &mut self,
        request: u64,
        more: bool,
        result: RemoteResult<Page<Hold>>,
    ) -> Vec<RootCmd> {
        if self.holds.superseded(request) {
            return self.load_holds();
        }
        self.holds.loaded(Screen::Retention, request, more, result)
    }

    fn targets_loaded(
        &mut self,
        request: u64,
        more: bool,
        result: RemoteResult<Page<HeldTarget>>,
    ) -> Vec<RootCmd> {
        if self.targets.superseded(request) {
            return self.load_targets();
        }
        let hold = self.showing;
        let marked = |target: &HoldTarget| {
            let found = |(of, gone): &(Uuid, HoldTarget)| Some(*of) == hold && gone == target;
            self.partly.iter().any(found)
        };
        let page = result.map(|page| Page {
            rows: page
                .rows
                .into_iter()
                .map(|held| TargetRow {
                    partly_deleted: marked(&held.target),
                    held,
                })
                .collect(),
            next: page.next,
        });
        self.targets.loaded(Screen::Retention, request, more, page)
    }

    /// A hold was placed or given targets: says so, or, when part of a target was already
    /// deleted, shows which in a dialog of its own.
    fn changed(
        &mut self,
        shared: &mut Shared,
        intent: &Intent,
        result: &RemoteResult<Box<HoldChange>>,
        text: impl FnOnce(&HoldChange) -> String,
    ) -> Vec<RootCmd> {
        let change = match result {
            Ok(change) if !change.partly_deleted.is_empty() => change,
            _ => {
                return shared.settle(Screen::Retention, intent, result, || {
                    result
                        .as_ref()
                        .map(|change| text(change))
                        .unwrap_or_default()
                });
            }
        };
        let gone = &change.partly_deleted;
        self.partly
            .extend(gone.iter().map(|t| (change.hold.id, t.clone())));
        let warning = format!("{} {} already partly deleted.", text(change), gone.len());
        shared.flash(Screen::Retention, Tone::Warn, warning);
        shared.open(Dialog::detail(
            Screen::Retention,
            "Part of the content is already deleted",
            partly_lines(change),
            None,
        ))
    }

    fn placed(
        &mut self,
        shared: &mut Shared,
        result: &RemoteResult<Box<HoldChange>>,
    ) -> Vec<RootCmd> {
        let cmds = self.changed(shared, &Intent::PlaceHold, result, |change| {
            let count = counted(change.added);
            format!("Placed the hold {} on {count}.", change.hold.name)
        });
        if let Ok(change) = result {
            self.showing = None;
            self.holds.list.insert(change.hold.clone());
        }
        cmds
    }

    fn added(
        &mut self,
        shared: &mut Shared,
        hold: Uuid,
        result: &RemoteResult<Box<HoldChange>>,
    ) -> Vec<RootCmd> {
        let intent = Intent::AddHoldTargets(hold);
        let mut cmds = self.changed(shared, &intent, result, |change| match change.added {
            0 => format!("The hold {} was on these already.", change.hold.name),
            added => format!("Added {} to {}.", counted(added), change.hold.name),
        });
        if let Ok(change) = result {
            self.holds
                .list
                .update(&hold.to_string(), change.hold.clone());
            if self.showing == Some(hold) {
                cmds.extend(self.load_targets());
            }
        }
        cmds
    }

    fn lifted(
        &mut self,
        shared: &mut Shared,
        hold: Uuid,
        result: RemoteResult<Box<Hold>>,
    ) -> Vec<RootCmd> {
        let intent = Intent::LiftHold(hold);
        let cmds = shared.settle(Screen::Retention, &intent, &result, || {
            let name = result.as_ref().map(|h| h.name.as_str()).unwrap_or_default();
            format!("Lifted the hold {name}. It stays on record: v shows lifted holds.")
        });
        if let Ok(lifted) = result {
            if self.showing == Some(hold) {
                self.showing = None;
            }
            if self.lifted_too {
                self.holds.list.update(&hold.to_string(), *lifted);
            } else {
                self.holds.list.remove(&hold.to_string());
            }
        }
        cmds
    }

    pub fn view(&self, out: &mut Lines) {
        if self.showing.is_some() {
            let name = self.current().map_or("", |h| h.name.as_str());
            out.spans(vec![
                span("Targets of ", Tone::Muted),
                span(fmt::clip(name, 60), Tone::Strong),
            ]);
            self.targets.view(out, TARGETS_HEIGHT, "No targets.");
            return;
        }
        let empty = if self.lifted_too {
            "No legal holds yet. Press p to place one."
        } else {
            "No active legal holds. Press p to place one, v to see lifted ones."
        };
        self.holds.view(out, HEIGHT, empty);
        out.blank();
        if let Some(hold) = self.holds.list.selected() {
            details(out, hold);
        }
    }
}

/// `1 target` or `3 targets`.
fn counted(targets: usize) -> String {
    match targets {
        1 => "1 target".to_owned(),
        targets => format!("{targets} targets"),
    }
}

/// Who placed the selected hold and why, and who lifted it.
fn details(out: &mut Lines, hold: &Hold) {
    let mut line = |label: &str, text: String| {
        out.spans(vec![
            span(format!("{label:<8}"), Tone::Muted),
            span(text, Tone::Plain),
        ]);
    };
    let at = fmt::when(hold.placed_at);
    line("Placed", format!("{at} UTC by {}", hold.placed_by));
    if let Some(lifted) = &hold.lifted {
        let at = fmt::when(lifted.at);
        line(
            "Lifted",
            format!("{at} UTC by {}: {}", lifted.by, lifted.reason),
        );
    }
    line("Reason", hold.reason.clone());
}

/// What a deletion had already taken from the hold's targets.
fn partly_lines(change: &HoldChange) -> Vec<Line> {
    let gone = &change.partly_deleted;
    let mut lines = vec![
        Line::plain(format!("The hold {} is in place.", change.hold.name)),
        Line::new(
            "These targets were being deleted for good. Part of their content is gone;",
            Tone::Bad,
        ),
        Line::new("the hold keeps the rest.", Tone::Bad),
    ];
    let shown = gone.iter().take(LISTED);
    lines.extend(shown.map(|t| Line::new(format!("  {:<7}{}", t.kind, t.id), Tone::Strong)));
    if gone.len() > LISTED {
        let more = gone.len() - LISTED;
        lines.push(Line::plain(format!("  and {more} more")));
    }
    lines.push(Line::new(
        "The hold's targets (Enter) mark them until you quit or sign out.",
        Tone::Muted,
    ));
    lines
}

fn place(shared: &mut Shared) -> Vec<RootCmd> {
    let mut fields = vec![
        Field::text("Name", "").hint("such as Case 2026-114"),
        Field::text("Reason", ""),
    ];
    fields.extend(target_fields());
    let dialog = Dialog::form(
        Screen::Retention,
        "Place a legal hold",
        Intent::PlaceHold,
        fields,
    );
    shared.open(dialog.with_body(vec![
        Line::plain("Nobody can delete what it covers for good until the hold is lifted."),
        Line::new(
            "A folder or drive covers everything in it. A user covers their personal",
            Tone::Muted,
        ),
        Line::new("drive and every version they created.", Tone::Muted),
    ]))
}

/// The fields that name targets.
fn target_fields() -> Vec<Field> {
    vec![
        Field::text("Files and folders", "").hint("their IDs, separated by spaces"),
        Field::text("Drives", "").hint("their IDs, separated by spaces"),
        Field::text("Users", "").hint("their subjects, separated by spaces"),
    ]
}

type Problem = (usize, String);

fn check_reason(reason: &str) -> Result<String, String> {
    match reason.chars().count() {
        0 => Err("Enter a reason.".to_owned()),
        1..=MAX_REASON => Ok(reason.to_owned()),
        _ => Err(format!("A reason has at most {MAX_REASON} characters.")),
    }
}

fn new_hold(values: &[String]) -> Result<NewHold, Problem> {
    let [name, reason, rest @ ..] = values else {
        return Err((0, "Enter a name.".to_owned()));
    };
    if name.is_empty() {
        return Err((0, "Enter a name.".to_owned()));
    }
    if name.chars().count() > MAX_NAME {
        return Err((0, format!("A name has at most {MAX_NAME} characters.")));
    }
    let reason = check_reason(reason).map_err(|problem| (1, problem))?;
    let targets = targets(rest).map_err(|(field, problem)| (field + 2, problem))?;
    Ok(NewHold {
        name: name.clone(),
        reason,
        targets,
    })
}

/// The targets of the files, drives and users fields; a problem counts the fields from there.
fn targets(values: &[String]) -> Result<Vec<HoldOn>, Problem> {
    let words = |field: usize| {
        values
            .get(field)
            .map_or("", String::as_str)
            .split_whitespace()
    };
    let ids = |field: usize, on: fn(Uuid) -> HoldOn| {
        words(field)
            .map(|word| {
                let id = word
                    .parse()
                    .map_err(|_| (field, format!("{word} is not an ID.")))?;
                Ok(on(id))
            })
            .collect::<Result<Vec<_>, Problem>>()
    };
    let mut targets = ids(0, HoldOn::Node)?;
    targets.extend(ids(1, HoldOn::Drive)?);
    targets.extend(words(2).map(|subject| HoldOn::User(subject.to_owned())));
    match targets.len() {
        0 => Err((
            0,
            "Enter at least one file, folder, drive or user.".to_owned(),
        )),
        1..=MAX_TARGETS => Ok(targets),
        _ => Err((0, format!("A hold has at most {MAX_TARGETS} targets."))),
    }
}

pub fn update(state: &mut State, shared: &mut Shared, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Loaded {
            request,
            more,
            result,
        } => state.loaded(request, more, result),
        Msg::Targets {
            request,
            more,
            result,
        } => state.targets_loaded(request, more, result),
        Msg::Placed(result) => state.placed(shared, &result),
        Msg::Added { hold, result } => state.added(shared, hold, &result),
        Msg::Lifted { hold, result } => state.lifted(shared, hold, result),
    }
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Msg {
    match cmd {
        Cmd::Load {
            request,
            lifted,
            page,
        } => Msg::Loaded {
            request,
            more: page.is_some(),
            result: remote.list_holds(lifted, page).await,
        },
        Cmd::Targets {
            request,
            hold,
            page,
        } => Msg::Targets {
            request,
            more: page.is_some(),
            result: remote.hold_targets(hold, page).await,
        },
        Cmd::Place(hold) => Msg::Placed(remote.place_hold(hold).await.map(Box::new)),
        Cmd::AddTargets { hold, targets } => Msg::Added {
            hold,
            result: remote.add_hold_targets(hold, targets).await.map(Box::new),
        },
        Cmd::Lift { hold, name, reason } => Msg::Lifted {
            hold,
            result: remote.lift_hold(hold, name, reason).await.map(Box::new),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| (*v).to_owned()).collect()
    }

    #[test]
    fn targets_are_read_from_their_three_fields() {
        let (file, drive) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let values = form(&[
            "Case 7",
            "dispute",
            &file.to_string(),
            &drive.to_string(),
            "bob  carol",
        ]);
        let hold = new_hold(&values).unwrap();
        let users = ["bob", "carol"].map(|user| HoldOn::User(user.into()));
        let [bob, carol] = users;
        assert_eq!(
            hold.targets,
            [HoldOn::Node(file), HoldOn::Drive(drive), bob, carol]
        );
    }

    #[test]
    fn a_missing_or_wrong_value_names_its_field() {
        let long = "x".repeat(201);
        for (values, field) in [
            (["", "why", "", "", "bob"], 0),
            ([long.as_str(), "why", "", "", "bob"], 0),
            (["Case 7", "", "", "", "bob"], 1),
            (["Case 7", "why", "", "", ""], 2),
            (["Case 7", "why", "not-an-id", "", ""], 2),
            (["Case 7", "why", "", "1, 2", ""], 3),
        ] {
            let refused = new_hold(&form(&values)).map_err(|(field, _)| field);
            assert_eq!(refused.unwrap_err(), field, "{values:?}");
        }
        let many = vec!["bob"; MAX_TARGETS + 1].join(" ");
        assert!(targets(&form(&["", "", &many])).is_err());
    }
}
