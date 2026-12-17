//! Admin → Retention: retention policies and legal holds, each half behind its own permission
//! (`drive.admin.retention`, `drive.admin.legal_hold`; the admin role does not imply the
//! second). A caller with one sees only that half, and nothing is requested for the other.
//! `Tab` switches between them.

mod holds;
mod policies;
#[cfg(test)]
mod tests;

use termite::Node;

pub use self::holds::Cmd as HoldsCmd;
pub use self::policies::Cmd as PoliciesCmd;
use super::kit::dialog::Intent;
use super::kit::style::{Lines, Tone, span};
use super::kit::{Shared, top};
use super::{Action, Cmd as AdminCmd, Panel, Screen, needs, screen_key};
use crate::caps::Capabilities;
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key};
use crate::remote::Remote;
use crate::screens::ScreenId;

const HERE: &[ScreenId] = &[Screen::Retention.id()];

pub const BINDINGS: &[Binding] = &[
    screen_key(
        Action::SwitchPane,
        "Policies or legal holds",
        &[&[Key::Tab]],
        HERE,
        needs::RETENTION_AND_HOLDS,
    ),
    screen_key(
        Action::Edit,
        "Change the policy",
        &[&[Key::Char('e')]],
        HERE,
        needs::SET_RETENTION,
    ),
    screen_key(
        Action::Add,
        "Set a folder's policy",
        &[&[Key::Char('a')]],
        HERE,
        needs::SET_RETENTION,
    ),
    screen_key(
        Action::Remove,
        "Cancel the waiting change",
        &[&[Key::Char('x')]],
        HERE,
        needs::SET_RETENTION,
    ),
    screen_key(
        Action::PlaceHold,
        "Place a legal hold",
        &[&[Key::Char('p')]],
        HERE,
        needs::LEGAL_HOLD,
    ),
    screen_key(
        Action::AddTargets,
        "Add targets to the hold",
        &[&[Key::Char('t')]],
        HERE,
        needs::LEGAL_HOLD,
    ),
    screen_key(
        Action::LiftHold,
        "Lift the hold (typed confirmation)",
        &[&[Key::Char('u')]],
        HERE,
        needs::LEGAL_HOLD,
    ),
    screen_key(
        Action::Open,
        "Show the hold's targets",
        &[&[Key::Enter], &[Key::Char('l')]],
        HERE,
        needs::LEGAL_HOLD,
    ),
    screen_key(
        Action::Leave,
        "Back to the holds",
        &[&[Key::Char('h')], &[Key::Backspace]],
        HERE,
        needs::LEGAL_HOLD,
    ),
    screen_key(
        Action::LiftedToo,
        "Show or hide lifted holds",
        &[&[Key::Char('v')]],
        HERE,
        needs::LEGAL_HOLD,
    ),
];

/// The half of the screen shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Half {
    #[default]
    Policies,
    Holds,
}

/// The halves the caller may use, from `GET /v1/me`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Access {
    policies: bool,
    holds: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    access: Access,
    pub half: Half,
    pub policies: policies::State,
    pub holds: holds::State,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Policies(policies::Msg),
    Holds(holds::Msg),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Policies(policies::Cmd),
    Holds(holds::Cmd),
}

fn cmd(cmd: Cmd) -> RootCmd {
    RootCmd::Admin(AdminCmd::Retention(cmd))
}

/// Marks `field` of the open form wrong and sends nothing.
fn refuse(shared: &mut Shared, field: usize, problem: impl Into<String>) -> Vec<RootCmd> {
    if let Some(dialog) = shared.dialog.as_mut() {
        dialog.busy = false;
        dialog.field_error(field, problem);
    }
    Vec::new()
}

impl State {
    /// Takes the caller's permissions and says whether they changed. A half the caller lost
    /// drops what it loaded.
    pub fn permit(&mut self, caps: &Capabilities) -> bool {
        let access = Access {
            policies: caps.holds(needs::RETENTION),
            holds: caps.holds(needs::LEGAL_HOLD),
        };
        let changed = access != self.access;
        self.access = access;
        if !access.policies {
            self.policies.forget();
        }
        if !access.holds {
            self.holds.forget();
        }
        self.half = match self.half {
            Half::Policies if !access.policies && access.holds => Half::Holds,
            Half::Holds if !access.holds => Half::Policies,
            half => half,
        };
        changed
    }

    fn allowed(&self, half: Half) -> bool {
        match half {
            Half::Policies => self.access.policies,
            Half::Holds => self.access.holds,
        }
    }

    fn load(&mut self) -> Vec<RootCmd> {
        match self.half {
            half if !self.allowed(half) => Vec::new(),
            Half::Policies => self.policies.load(),
            Half::Holds => self.holds.load(),
        }
    }

    fn switch(&mut self, shared: &mut Shared) -> Vec<RootCmd> {
        let other = match self.half {
            Half::Policies => Half::Holds,
            Half::Holds => Half::Policies,
        };
        if !self.allowed(other) {
            return Vec::new();
        }
        self.half = other;
        // The last outcome was about the other half.
        if shared.flash_of(Screen::Retention).is_some() {
            shared.flash = None;
        }
        self.load()
    }
}

/// The half `action` belongs to, when only one has it.
fn owner(action: RootAction) -> Option<Half> {
    let RootAction::Admin(action) = action else {
        return None;
    };
    match action {
        Action::Edit | Action::Add | Action::Remove => Some(Half::Policies),
        Action::PlaceHold
        | Action::AddTargets
        | Action::LiftHold
        | Action::Open
        | Action::Leave
        | Action::LiftedToo => Some(Half::Holds),
        _ => None,
    }
}

/// An answer for a half the caller no longer has is dropped.
pub fn update(state: &mut State, shared: &mut Shared, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Policies(msg) if state.access.policies => {
            policies::update(&mut state.policies, shared, msg)
        }
        Msg::Holds(msg) if state.access.holds => holds::update(&mut state.holds, shared, msg),
        Msg::Policies(_) | Msg::Holds(_) => Vec::new(),
    }
}

impl Panel for State {
    fn shown(&mut self, _shared: &mut Shared) -> Vec<RootCmd> {
        self.load()
    }

    fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd> {
        match action {
            RootAction::Admin(Action::SwitchPane) => return self.switch(shared),
            RootAction::Admin(Action::Reload) | RootAction::RefreshNow => return self.load(),
            _ if !self.allowed(self.half) => return Vec::new(),
            _ => {}
        }
        if owner(action).is_some_and(|half| half != self.half) {
            let text = "That key is for the other table. Press Tab first.";
            shared.flash(Screen::Retention, Tone::Warn, text);
            return Vec::new();
        }
        match self.half {
            Half::Policies => self.policies.on_action(shared, action),
            Half::Holds => self.holds.on_action(shared, action),
        }
    }

    fn submit(&mut self, shared: &mut Shared, intent: Intent, values: Vec<String>) -> Vec<RootCmd> {
        match self.half {
            Half::Policies => self.policies.submit(shared, intent, &values),
            Half::Holds => self.holds.submit(shared, &intent, &values),
        }
    }

    fn interrupted(&mut self) {
        self.policies.interrupted();
        self.holds.interrupted();
    }

    fn forget(&mut self) {
        self.access = Access::default();
        self.half = Half::default();
        self.policies.forget();
        self.holds.forget();
    }

    fn view(&self, shared: &Shared) -> Node {
        let mut out = Lines::new(Screen::Retention.key_base());
        if !self.allowed(self.half) {
            out.text("Nothing here is available to you.", Tone::Muted);
            return out.column();
        }
        let (detail, load) = match self.half {
            Half::Policies => self.policies.heading(),
            Half::Holds => self.holds.heading(),
        };
        top(&mut out, shared, Screen::Retention, detail, load);
        self.halves(&mut out);
        match self.half {
            Half::Policies => self.policies.view(&mut out),
            Half::Holds => self.holds.view(&mut out),
        }
        out.column()
    }
}

impl State {
    /// The halves the caller has, the one shown marked.
    fn halves(&self, out: &mut Lines) {
        let halves = [(Half::Policies, "Policies"), (Half::Holds, "Legal holds")];
        let mut spans = Vec::new();
        for (half, title) in halves.into_iter().filter(|(half, _)| self.allowed(*half)) {
            spans.push(if half == self.half {
                span(format!("▸ {title}   "), Tone::Accent)
            } else {
                span(format!("  {title}   "), Tone::Muted)
            });
        }
        out.spans(spans);
    }
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Msg {
    match cmd {
        Cmd::Policies(cmd) => Msg::Policies(policies::run(cmd, remote).await),
        Cmd::Holds(cmd) => Msg::Holds(holds::run(cmd, remote).await),
    }
}
