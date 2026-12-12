//! Admin → Keys (K9, K10): the cipher, the active KEK version and the latest rotation, which
//! refreshes every 10 s while it runs (60 s otherwise). `o` starts a rotation after a
//! confirmation. `S` shreds the tenant's key only after the user types the tenant ID shown,
//! and that typed value is what is sent as `confirmTenantId`; `B` shreds one blob after the user
//! types its version ID twice. Typed confirmations refuse pastes and close after 60 s idle.

use std::time::Duration;

use termite::Node;
use uuid::Uuid;

use super::kit::dialog::{Dialog, Field, Intent, Line};
use super::kit::fmt::{maybe, when};
use super::kit::load::Load;
use super::kit::poll::Poll;
use super::kit::style::{Lines, Tone, badge, span};
use super::kit::{Shared, failure, top};
use super::{Action, Alert, Cmd as AdminCmd, Panel, Screen, needs, screen_key, wait};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key};
use crate::remote::admin::types::{KeyStatus, Rotation, RotationState, Shred};
use crate::remote::{Remote, RemoteResult};
use crate::screens::ScreenId;

/// Refresh while a rotation runs, and otherwise.
pub const RUNNING: Duration = Duration::from_secs(10);
pub const IDLE: Duration = Duration::from_secs(60);

const HERE: &[ScreenId] = &[Screen::Keys.id()];

pub const BINDINGS: &[Binding] = &[
    screen_key(
        Action::Rotate,
        "Rotate the tenant key",
        &[&[Key::Char('o')]],
        HERE,
        needs::KEYS,
    ),
    screen_key(
        Action::ShredTenant,
        "Shred the tenant (typed confirmation)",
        &[&[Key::Char('S')]],
        HERE,
        needs::KEYS,
    ),
    screen_key(
        Action::ShredBlob,
        "Shred one blob (typed confirmation)",
        &[&[Key::Char('B')]],
        HERE,
        needs::KEYS,
    ),
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    pub status: Option<KeyStatus>,
    pub load: Load,
    pub poll: Poll,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Loaded {
        request: u64,
        result: RemoteResult<KeyStatus>,
    },
    Rotated(RemoteResult<Rotation>),
    Shredded {
        shred: Shred,
        result: RemoteResult<()>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load {
        request: u64,
        /// The tenant ID from the last status, so it is not asked again.
        tenant: Option<Uuid>,
    },
    Rotate,
    Shred(Shred),
}

fn cmd(cmd: Cmd) -> RootCmd {
    RootCmd::Admin(AdminCmd::Keys(cmd))
}

impl State {
    fn load(&mut self) -> Vec<RootCmd> {
        let tenant = self.status.as_ref().map(|s| s.tenant);
        self.load
            .begin()
            .map(|request| cmd(Cmd::Load { request, tenant }))
            .into_iter()
            .collect()
    }

    fn running(&self) -> bool {
        let rotation = self.status.as_ref().and_then(|s| s.rotation.as_ref());
        rotation.is_some_and(|r| r.state == RotationState::Running)
    }

    fn interval(&self) -> Duration {
        if self.running() { RUNNING } else { IDLE }
    }

    fn rotate(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let Some(status) = &self.status else {
            return Vec::new();
        };
        if self.running() {
            shared.flash(Screen::Keys, Tone::Warn, "A rotation is already running.");
            return Vec::new();
        }
        let body = vec![
            Line::plain(format!(
                "Start rotating the tenant key: version {} → {}?",
                status.active_version,
                status.active_version + 1
            )),
            Line::new(
                "Every data key is re-wrapped in the background; files stay readable.",
                Tone::Muted,
            ),
        ];
        shared.open(Dialog::confirm(
            Screen::Keys,
            "Rotate the tenant key",
            Intent::Rotate,
            body,
        ))
    }

    fn shred_tenant(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let Some(status) = &self.status else {
            return Vec::new();
        };
        let tenant = status.tenant;
        let dialog = Dialog::typed(
            Screen::Keys,
            "Shred the tenant",
            Intent::ShredTenant(tenant),
            "Tenant ID",
            tenant.to_string(),
        )
        .with_body(vec![
            Line::new(
                "This destroys the tenant's key: every file of the tenant becomes unreadable,",
                Tone::Bad,
            ),
            Line::new("permanently. There is no undo.", Tone::Bad),
            Line::plain(""),
            Line::plain("Type the tenant ID to confirm:"),
            Line::new(tenant.to_string(), Tone::Strong),
        ]);
        shared.open_typed(dialog)
    }

    fn shred_blob(shared: &mut Shared) -> Vec<RootCmd> {
        let dialog = Dialog::form(
            Screen::Keys,
            "Shred one blob",
            Intent::ShredBlob,
            vec![Field::text("Version ID", "").hint("the file version whose blob to destroy")],
        )
        .with_body(vec![Line::new(
            "Every version that shares this blob becomes unreadable, permanently.",
            Tone::Bad,
        )]);
        shared.open(dialog)
    }

    /// The version ID is known: now the user types it again to confirm.
    fn confirm_blob(shared: &mut Shared, version: Uuid) -> Vec<RootCmd> {
        let dialog = Dialog::typed(
            Screen::Keys,
            "Shred one blob",
            Intent::ShredVersion(version),
            "Version ID",
            version.to_string(),
        )
        .with_body(vec![
            Line::new(
                "The blob behind this version is destroyed, permanently.",
                Tone::Bad,
            ),
            Line::plain("Type the version ID again to confirm:"),
            Line::new(version.to_string(), Tone::Strong),
        ]);
        // The same modal screen: the dialog is replaced in place.
        shared.open_typed(dialog)
    }

    fn loaded(&mut self, result: RemoteResult<KeyStatus>) -> Vec<RootCmd> {
        let mut cmds = match result {
            Ok(status) => {
                self.status = Some(status);
                self.load.succeeded();
                self.poll.succeeded();
                Vec::new()
            }
            Err(error) => {
                self.load.failed(&error);
                self.poll.failed(&error);
                failure(Screen::Keys, error)
            }
        };
        let interval = self.interval();
        cmds.extend(wait(Screen::Keys, &mut self.poll, interval));
        cmds
    }

    fn rotated(&mut self, shared: &mut Shared, result: RemoteResult<Rotation>) -> Vec<RootCmd> {
        let cmds = shared.settle(Screen::Keys, &Intent::Rotate, &result, || {
            "Rotation started.".to_owned()
        });
        if let (Ok(rotation), Some(status)) = (result, self.status.as_mut()) {
            status.rotation = Some(rotation);
        }
        cmds
    }

    fn shredded(shared: &mut Shared, what: Shred, result: &RemoteResult<()>) -> Vec<RootCmd> {
        let (intent, done) = match what {
            Shred::Tenant { confirm } => (
                Intent::ShredTenant(confirm),
                "The tenant's key was shredded.".to_owned(),
            ),
            Shred::Blob { version } => (
                Intent::ShredVersion(version),
                format!("The blob of version {version} was shredded."),
            ),
        };
        shared.settle(Screen::Keys, &intent, result, || done)
    }

    /// Home's alert: a failed rotation.
    pub fn alerts(&self) -> Vec<Alert> {
        let rotation = self.status.as_ref().and_then(|s| s.rotation.as_ref());
        match rotation {
            Some(r) if r.state == RotationState::Failed => vec![Alert {
                source: Screen::Keys,
                text: format!("Key rotation to version {} failed", r.to_version),
                open: vec![RootAction::Show(Screen::Keys.id())],
            }],
            _ => Vec::new(),
        }
    }
}

pub fn update(state: &mut State, shared: &mut Shared, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Loaded { request, result } if state.load.accept(request) => state.loaded(result),
        Msg::Loaded { .. } => Vec::new(),
        Msg::Rotated(result) => {
            let mut cmds = state.rotated(shared, result);
            // A running rotation refreshes faster.
            state.poll.restart();
            cmds.extend(state.load());
            cmds
        }
        Msg::Shredded { shred, result } => State::shredded(shared, shred, &result),
    }
}

/// A typed ID, or the field's error.
fn parse_id(value: &str) -> Result<Uuid, &'static str> {
    value
        .parse()
        .map_err(|_| "Not an ID: expected the form 7e0a0000-0000-4000-8000-0000000000aa.")
}

impl Panel for State {
    fn shown(&mut self, _shared: &mut Shared) -> Vec<RootCmd> {
        self.poll.restart();
        self.load()
    }

    fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd> {
        match action {
            RootAction::Admin(Action::Reload) => {
                self.poll.restart();
                let mut cmds = self.load();
                cmds.push(RootCmd::Login(crate::screens::login::Cmd::Identify));
                cmds
            }
            RootAction::Admin(Action::Rotate) => self.rotate(shared),
            RootAction::Admin(Action::ShredTenant) => self.shred_tenant(shared),
            RootAction::Admin(Action::ShredBlob) => Self::shred_blob(shared),
            _ => Vec::new(),
        }
    }

    fn submit(&mut self, shared: &mut Shared, intent: Intent, values: Vec<String>) -> Vec<RootCmd> {
        let typed = values.into_iter().next().unwrap_or_default();
        match intent {
            Intent::Rotate => vec![cmd(Cmd::Rotate)],
            // The dialog already checked that the typed ID is the one shown; it is what is
            // sent, so the server checks it too.
            Intent::ShredTenant(_) => match parse_id(&typed) {
                Ok(confirm) => vec![cmd(Cmd::Shred(Shred::Tenant { confirm }))],
                Err(message) => refuse(shared, message),
            },
            Intent::ShredBlob => match parse_id(&typed) {
                Ok(version) => Self::confirm_blob(shared, version),
                Err(message) => refuse(shared, message),
            },
            Intent::ShredVersion(version) => vec![cmd(Cmd::Shred(Shred::Blob { version }))],
            _ => Vec::new(),
        }
    }

    fn resumed(&mut self) -> Vec<RootCmd> {
        match self.poll.resume() {
            Some(_) => self.load(),
            None => Vec::new(),
        }
    }

    fn poll(&mut self, generation: u64) -> Vec<RootCmd> {
        if self.poll.due(generation) {
            self.load()
        } else {
            Vec::new()
        }
    }

    fn interrupted(&mut self) {
        self.load.interrupted();
    }

    fn forget(&mut self) {
        let mut fresh = Self::default();
        fresh.load.request = self.load.request + 1;
        fresh.poll.generation = self.poll.generation + 1;
        *self = fresh;
    }

    fn view(&self, shared: &Shared) -> Node {
        let mut out = Lines::new(Screen::Keys.key_base());
        let refresh = if self.poll.stopped {
            "refresh stopped (press r to retry)".to_owned()
        } else {
            format!("refreshes every {} s", self.interval().as_secs())
        };
        top(&mut out, shared, Screen::Keys, &refresh, &self.load);
        out.blank();
        if let Some(status) = &self.status {
            panel(&mut out, status);
        }
        out.blank();
        out.spans(vec![
            span("o", Tone::Accent),
            span(" rotate   ", Tone::Muted),
            span("S", Tone::Bad),
            span(" shred the tenant   ", Tone::Muted),
            span("B", Tone::Bad),
            span(" shred one blob   ", Tone::Muted),
            span("r", Tone::Accent),
            span(" reload", Tone::Muted),
        ]);
        out.column()
    }
}

/// Shows a field error and keeps the dialog open.
fn refuse(shared: &mut Shared, message: &str) -> Vec<RootCmd> {
    if let Some(dialog) = shared.dialog.as_mut() {
        dialog.busy = false;
        dialog.field_error(0, message);
    }
    Vec::new()
}

fn row(out: &mut Lines, label: &str, value: String, tone: Tone) {
    out.spans(vec![
        span(format!("  {label:<16}"), Tone::Muted),
        span(value, tone),
    ]);
}

fn panel(out: &mut Lines, status: &KeyStatus) {
    row(out, "Tenant", status.tenant.to_string(), Tone::Plain);
    row(out, "Cipher", status.cipher.clone(), Tone::Strong);
    row(
        out,
        "Active KEK",
        format!("version {}", status.active_version),
        Tone::Strong,
    );
    let Some(rotation) = &status.rotation else {
        row(out, "Last rotation", "never".to_owned(), Tone::Muted);
        return;
    };
    let (word, tone) = match rotation.state {
        RotationState::Running => ("running", Tone::Warn),
        RotationState::Completed => ("completed", Tone::Ok),
        RotationState::Failed => ("failed", Tone::Bad),
    };
    row(
        out,
        "Last rotation",
        format!(
            "{}   version {} → {}",
            badge(word, tone),
            rotation.from_version,
            rotation.to_version
        ),
        tone,
    );
    let rewrapped = if rotation.state == RotationState::Running {
        format!(
            "{} so far (the server reports no total)",
            rotation.rewrapped
        )
    } else {
        rotation.rewrapped.to_string()
    };
    row(out, "Keys re-wrapped", rewrapped, Tone::Plain);
    row(out, "Started", when(rotation.started_at), Tone::Muted);
    row(out, "Finished", maybe(rotation.finished_at), Tone::Muted);
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Msg {
    match cmd {
        Cmd::Load { request, tenant } => Msg::Loaded {
            request,
            result: remote.key_status(tenant).await,
        },
        Cmd::Rotate => Msg::Rotated(remote.rotate_keys().await),
        Cmd::Shred(shred) => Msg::Shredded {
            shred,
            result: remote.shred(shred).await,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Action as Root;
    use crate::screens::admin::Action as Admin;
    use crate::screens::admin::kit::dialog::Outcome;

    fn loaded() -> (State, Shared) {
        let mut state = State::default();
        let mut shared = Shared::default();
        state.shown(&mut shared);
        let status = crate::remote::admin::fake::demo_keys();
        update(
            &mut state,
            &mut shared,
            Msg::Loaded {
                request: 1,
                result: Ok(status),
            },
        );
        (state, shared)
    }

    fn type_into(shared: &mut Shared, text: &str) {
        for c in text.chars() {
            shared.dialog.as_mut().unwrap().on_action(Root::Type(c));
        }
    }

    #[test]
    fn a_mistyped_tenant_id_sends_nothing() {
        let (mut state, mut shared) = loaded();
        let cmds = state.on_action(&mut shared, Root::Admin(Admin::ShredTenant));
        assert!(
            cmds.contains(&RootCmd::Admin(AdminCmd::Expire { generation: 1 })),
            "the 60 s timer starts with the dialog"
        );
        type_into(&mut shared, "7e0a0000-0000-4000-8000-0000000000ab");
        let outcome = shared.dialog.as_mut().unwrap().on_action(Root::Submit);
        assert_eq!(outcome, Outcome::Nothing, "nothing to send");
        let dialog = shared.dialog.as_ref().unwrap();
        let crate::screens::admin::kit::dialog::Kind::Form(form) = &dialog.kind else {
            panic!("a form")
        };
        assert!(form.fields[0].error.is_some());
    }

    #[test]
    fn the_typed_tenant_id_is_sent_as_the_confirmation() {
        let (mut state, mut shared) = loaded();
        state.on_action(&mut shared, Root::Admin(Admin::ShredTenant));
        let tenant = state.status.as_ref().unwrap().tenant;
        type_into(&mut shared, &tenant.to_string());
        let Outcome::Submit(values) = shared.dialog.as_mut().unwrap().on_action(Root::Submit)
        else {
            panic!("submitted")
        };
        let intent = shared.dialog.as_ref().unwrap().intent.clone();
        let cmds = state.submit(&mut shared, intent, values);
        assert_eq!(cmds, [cmd(Cmd::Shred(Shred::Tenant { confirm: tenant }))]);
    }

    #[test]
    fn a_blob_shred_asks_for_the_version_then_its_retyping() {
        let (mut state, mut shared) = loaded();
        state.on_action(&mut shared, Root::Admin(Admin::ShredBlob));
        let cmds = state.submit(&mut shared, Intent::ShredBlob, vec!["not an id".into()]);
        assert_eq!(cmds, Vec::<RootCmd>::new());
        assert!(shared.dialog.as_ref().unwrap().error.is_none());
        let version = Uuid::from_u128(42);
        let cmds = state.submit(&mut shared, Intent::ShredBlob, vec![version.to_string()]);
        assert_eq!(cmds, [RootCmd::Admin(AdminCmd::Expire { generation: 1 })]);
        assert_eq!(
            shared.dialog.as_ref().unwrap().intent,
            Intent::ShredVersion(version)
        );
        let cmds = state.submit(
            &mut shared,
            Intent::ShredVersion(version),
            vec![version.to_string()],
        );
        assert_eq!(cmds, [cmd(Cmd::Shred(Shred::Blob { version }))]);
    }

    #[test]
    fn a_running_rotation_refreshes_faster_and_a_failed_one_alerts() {
        let (mut state, _) = loaded();
        assert_eq!(state.interval(), IDLE);
        let status = state.status.as_mut().unwrap();
        let rotation = status.rotation.as_mut().unwrap();
        rotation.state = RotationState::Running;
        assert_eq!(state.interval(), RUNNING);
        state
            .status
            .as_mut()
            .unwrap()
            .rotation
            .as_mut()
            .unwrap()
            .state = RotationState::Failed;
        assert_eq!(state.alerts().len(), 1);
    }
}
