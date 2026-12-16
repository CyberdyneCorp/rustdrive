//! The Admin section (`4`, decision K9): one module per tenant-admin screen, `screens/admin/
//! <name>.rs`. This file is the section's only link to the root, so screens are added here and
//! nowhere else:
//!
//! 1. a [`Screen`] variant, listed in [`Screen::ALL`] and in the `match`es of its methods;
//! 2. its sub-tab in [`TABS`], with the [`crate::caps::Need`] that shows it;
//! 3. its bindings: a `pub const BINDINGS: &[Binding]` in the screen's module, listed in
//!    [`BINDINGS`] (actions of its own are [`Action`] variants, wrapped as
//!    [`crate::keys::Action::Admin`]);
//! 4. a field in [`State`], a variant in [`Msg`] and in [`Cmd`], and an arm in the
//!    [`panel!`] dispatch and in [`run`].
//!
//! Each screen implements [`Panel`]. What they share is in [`kit`]: the table, loading and
//! polling state, the dialog (the section's one modal: [`Screen::Confirm`], [`Screen::Form`] and
//! [`Screen::Detail`]), colors and formats. Remote calls are [`crate::remote::AdminRemote`]
//! methods (`remote/admin/`). Admin data stays in memory (K9).

pub mod access_keys;
pub mod audit;
pub mod buckets;
pub mod credits;
pub mod egress;
pub mod groups;
pub mod hooks;
pub mod ipfs;
pub mod jobs;
pub mod keys;
pub mod kit;
pub mod retention;
pub mod sites;
pub mod usage;
pub mod webhooks;

use std::pin::Pin;
use std::time::Duration;

use termite::Node;

use self::kit::Shared;
use self::kit::dialog::{Dialog, IDLE_TICKS, Intent, Outcome, TICK};
use self::kit::style::Tone;
use super::{AREA_SCREEN_KEYS, Delivery, ScreenId};
use crate::caps::{Capabilities, Need};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key, Scope, bind, bind_needing};
use crate::msg::Msg as RootMsg;
use crate::nav::SubTab;
use crate::remote::Remote;

/// Node keys of the admin screens start here; each screen owns [`AREA_SCREEN_KEYS`] of them.
const KEYS: u64 = 1_000_000;

/// A manual refresh (`r`) runs at most this often (K7).
pub const COOLDOWN: Duration = Duration::from_secs(1);

/// Every admin screen: sub-tabs, and the modals they open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Screen {
    Jobs,
    Keys,
    Groups,
    Audit,
    Egress,
    Webhooks,
    Hooks,
    Credits,
    Ipfs,
    Buckets,
    AccessKeys,
    Sites,
    Usage,
    Retention,
    /// A `y`/`n` confirmation naming its target.
    Confirm,
    /// A form, or a typed confirmation.
    Form,
    /// Read-only detail, or a secret shown once.
    Detail,
}

impl Screen {
    pub const ALL: [Self; 17] = [
        Self::Jobs,
        Self::Keys,
        Self::Groups,
        Self::Audit,
        Self::Egress,
        Self::Webhooks,
        Self::Hooks,
        Self::Credits,
        Self::Ipfs,
        Self::Buckets,
        Self::AccessKeys,
        Self::Sites,
        Self::Usage,
        Self::Retention,
        Self::Confirm,
        Self::Form,
        Self::Detail,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Jobs => "Jobs",
            Self::Keys => "Keys",
            Self::Groups => "Groups",
            Self::Audit => "Audit",
            Self::Egress => "Egress",
            Self::Webhooks => "Webhooks",
            Self::Hooks => "Hooks",
            Self::Credits => "Credits",
            Self::Ipfs => "IPFS",
            Self::Buckets => "Buckets",
            Self::AccessKeys => "Access keys",
            Self::Sites => "Sites",
            Self::Usage => "Usage",
            Self::Retention => "Retention",
            Self::Confirm => "Confirm",
            Self::Form => "Edit",
            Self::Detail => "Details",
        }
    }

    /// Screens with a table, where the shared list keys (`j`/`k`, `g g`/`G`) apply.
    pub fn is_list(self) -> bool {
        !matches!(
            self,
            Self::Keys | Self::Ipfs | Self::Confirm | Self::Form | Self::Detail
        )
    }

    /// Screens with a form, where `Enter`, `Tab` and `Backspace` edit it.
    pub fn is_form(self) -> bool {
        self == Self::Form
    }

    /// Screens where plain characters are text, not key bindings.
    pub fn takes_text(self) -> bool {
        self == Self::Form
    }

    pub fn is_modal(self) -> bool {
        matches!(self, Self::Confirm | Self::Form | Self::Detail)
    }

    pub fn key_base(self) -> u64 {
        let index = Self::ALL.iter().position(|s| *s == self).unwrap_or(0);
        KEYS + index as u64 * AREA_SCREEN_KEYS
    }

    pub const fn id(self) -> ScreenId {
        ScreenId::Admin(self)
    }
}

/// Permissions, roles and scopes the admin screens need (the server enforces them all).
///
/// The routes behind jobs, keys, groups, audit, hooks and the admin-role screens also require
/// the `rustdrive:admin` token scope, so those needs include it: a caller missing only that
/// scope sees the screen disabled with how to sign in again, not hidden (K8). Webhooks, sites
/// and access keys are served on the read and write scopes.
pub mod needs {
    use crate::caps::{ADMIN_SCOPE, Need};

    const SCOPE: Need = Need::Scope(ADMIN_SCOPE);
    const RETENTION_PERMISSION: &str = "drive.admin.retention";
    const LEGAL_HOLD_PERMISSION: &str = "drive.admin.legal_hold";

    pub const JOBS: Need = Need::All(&[Need::Permission("drive.admin.jobs"), SCOPE]);
    pub const KEYS: Need = Need::All(&[Need::Permission("drive.admin.keys"), SCOPE]);
    pub const GROUPS: Need = Need::All(&[Need::Permission("drive.admin.groups"), SCOPE]);
    pub const AUDIT: Need = Need::All(&[Need::Permission("drive.admin.audit"), SCOPE]);
    pub const WEBHOOKS: Need = Need::Permission("drive.webhooks.manage");
    pub const HOOKS: Need = Need::All(&[Need::Permission("drive.admin.hooks"), SCOPE]);
    pub const SITES: Need = Need::Permission("drive.site.publish");
    /// The usage screen: the plan and every user's figures.
    pub const QUOTAS: Need = Need::All(&[Need::Permission("drive.admin.quotas"), SCOPE]);
    /// Setting and clearing caps also writes.
    pub const SET_CAPS: Need = Need::All(&[
        Need::Permission("drive.admin.quotas"),
        SCOPE,
        Need::Scope("rustdrive:write"),
    ]);
    /// Reading retention policies and previewing a change.
    pub const RETENTION: Need = Need::All(&[Need::Permission(RETENTION_PERMISSION), SCOPE]);
    /// Changing a policy also writes.
    pub const SET_RETENTION: Need = Need::All(&[
        Need::Permission(RETENTION_PERMISSION),
        SCOPE,
        Need::Scope("rustdrive:write"),
    ]);
    /// Legal holds: the admin role does not imply this permission.
    pub const LEGAL_HOLD: Need = Need::All(&[Need::Permission(LEGAL_HOLD_PERMISSION), SCOPE]);
    /// The retention screen: either half of it.
    pub const RETENTION_OR_HOLDS: Need = Need::All(&[
        Need::Any(&[
            Need::Permission(RETENTION_PERMISSION),
            Need::Permission(LEGAL_HOLD_PERMISSION),
        ]),
        SCOPE,
    ]);
    /// Both halves, to switch between them.
    pub const RETENTION_AND_HOLDS: Need = Need::All(&[
        Need::Permission(RETENTION_PERMISSION),
        Need::Permission(LEGAL_HOLD_PERMISSION),
        SCOPE,
    ]);
    /// Egress, credits, remote pinning, bucket aliases and anchoring check the tenant admin
    /// role, not a permission (K8).
    pub const ADMIN_ROLE: Need = Need::All(&[Need::Role("admin"), SCOPE]);
    /// Listing access keys: any caller who can read (the server checks `rustdrive:read`).
    pub const READ: Need = Need::Scope("rustdrive:read");
    /// Creating and revoking access keys: `rustdrive:write` (the server also refuses guests).
    pub const WRITE: Need = Need::Scope("rustdrive:write");
}

/// The section's sub-tabs, in order.
pub const TABS: &[SubTab] = &[
    SubTab::needing("Jobs", Screen::Jobs.id(), needs::JOBS),
    SubTab::needing("Keys", Screen::Keys.id(), needs::KEYS),
    SubTab::needing("Groups", Screen::Groups.id(), needs::GROUPS),
    SubTab::needing("Audit", Screen::Audit.id(), needs::AUDIT),
    SubTab::needing("Egress", Screen::Egress.id(), needs::ADMIN_ROLE),
    SubTab::needing("Webhooks", Screen::Webhooks.id(), needs::WEBHOOKS),
    SubTab::needing("Hooks", Screen::Hooks.id(), needs::HOOKS),
    SubTab::needing("Credits", Screen::Credits.id(), needs::ADMIN_ROLE),
    SubTab::needing("IPFS", Screen::Ipfs.id(), needs::ADMIN_ROLE),
    SubTab::needing("Buckets", Screen::Buckets.id(), needs::ADMIN_ROLE),
    SubTab::needing("Access keys", Screen::AccessKeys.id(), needs::READ),
    SubTab::needing("Sites", Screen::Sites.id(), needs::SITES),
    SubTab::needing("Usage", Screen::Usage.id(), needs::QUOTAS),
    SubTab::needing(
        "Retention",
        Screen::Retention.id(),
        needs::RETENTION_OR_HOLDS,
    ),
];

/// Admin list screens with the shared reload, sort and filter keys.
const LISTS: &[ScreenId] = &[
    Screen::Groups.id(),
    Screen::Audit.id(),
    Screen::Egress.id(),
    Screen::Webhooks.id(),
    Screen::Hooks.id(),
    Screen::Credits.id(),
    Screen::Buckets.id(),
    Screen::AccessKeys.id(),
    Screen::Sites.id(),
    Screen::Usage.id(),
    Screen::Retention.id(),
];

/// Every admin screen that reloads with `r`.
const RELOADING: &[ScreenId] = &[
    Screen::Jobs.id(),
    Screen::Keys.id(),
    Screen::Groups.id(),
    Screen::Audit.id(),
    Screen::Egress.id(),
    Screen::Webhooks.id(),
    Screen::Hooks.id(),
    Screen::Credits.id(),
    Screen::Ipfs.id(),
    Screen::Buckets.id(),
    Screen::AccessKeys.id(),
    Screen::Sites.id(),
    Screen::Usage.id(),
    Screen::Retention.id(),
];

/// The keys every admin screen shares, and the dialog's.
pub const SHARED: &[Binding] = &[
    bind(
        RootAction::Admin(Action::Reload),
        "Reload",
        &[&[Key::Char('r')]],
        Scope::Screens(RELOADING),
    ),
    bind(
        RootAction::Admin(Action::Sort),
        "Sort by the next column",
        &[&[Key::Char('s')]],
        Scope::Screens(LISTS),
    ),
    bind(
        RootAction::Admin(Action::Filter),
        "Filter the rows",
        &[&[Key::Char('f')]],
        Scope::Screens(LISTS),
    ),
    bind(
        RootAction::Admin(Action::Confirm),
        "Confirm",
        &[&[Key::Char('y')]],
        Scope::Screens(&[Screen::Confirm.id()]),
    ),
    bind(
        RootAction::Admin(Action::Close),
        "Cancel or close",
        &[&[Key::Esc], &[Key::Char('n')]],
        Scope::Screens(&[Screen::Confirm.id()]),
    ),
    bind(
        RootAction::Admin(Action::Close),
        "Cancel or close",
        &[&[Key::Esc]],
        Scope::Screens(&[Screen::Form.id(), Screen::Detail.id()]),
    ),
    bind(
        RootAction::Admin(Action::Copy),
        "Copy the secret",
        &[&[Key::Char('c')]],
        Scope::Screens(&[Screen::Detail.id()]),
    ),
];

/// Each admin screen's bindings, after the shell's in the palette and `docs/tui.md`.
pub const BINDINGS: &[&[Binding]] = &[
    SHARED,
    jobs::BINDINGS,
    keys::BINDINGS,
    groups::BINDINGS,
    audit::BINDINGS,
    egress::BINDINGS,
    webhooks::BINDINGS,
    hooks::BINDINGS,
    ipfs::BINDINGS,
    buckets::BINDINGS,
    access_keys::BINDINGS,
    sites::BINDINGS,
    usage::BINDINGS,
    retention::BINDINGS,
];

/// A binding of one admin screen, offered with `need`.
pub(crate) const fn screen_key(
    action: Action,
    label: &'static str,
    keys: &'static [&'static [Key]],
    screens: &'static [ScreenId],
    need: Need,
) -> Binding {
    bind_needing(
        RootAction::Admin(action),
        label,
        keys,
        Scope::Screens(screens),
        need,
    )
}

/// Actions only admin screens handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    Reload,
    Sort,
    Filter,
    /// `Enter`: open the selected row's detail.
    Open,
    /// `Tab`: the other table of a split screen.
    SwitchPane,
    Add,
    Edit,
    Remove,
    Save,
    Requeue,
    /// Jobs: the next state filter.
    StateFilter,
    KindFilter,
    Rotate,
    ShredTenant,
    ShredBlob,
    Verify,
    VerifyFrom,
    Jump,
    Export,
    Anchoring,
    Replay,
    Test,
    Upload,
    ToggleEnabled,
    ToggleFailOpen,
    /// Usage: ask for a plan sync.
    RefreshPlan,
    /// Retention: place, extend and lift legal holds, leave a hold's targets, and list lifted
    /// holds too.
    PlaceHold,
    AddTargets,
    LiftHold,
    Leave,
    LiftedToo,
    Confirm,
    Close,
    Copy,
    /// Home's dead-jobs alert: Jobs filtered to dead jobs.
    ShowDeadJobs,
    /// A refresh timer of `screen`'s chain `generation` fired (see [`kit::poll`]).
    Poll(Screen, u64),
    /// A typed confirmation's 60 s timer of `generation` ran out.
    Expire(u64),
}

/// One sub-state per admin screen, and what they share.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    pub shared: Shared,
    pub jobs: jobs::State,
    pub keys: keys::State,
    pub groups: groups::State,
    pub audit: audit::State,
    pub egress: egress::State,
    pub webhooks: webhooks::State,
    pub hooks: hooks::State,
    pub credits: credits::State,
    pub ipfs: ipfs::State,
    pub buckets: buckets::State,
    pub access_keys: access_keys::State,
    pub sites: sites::State,
    pub usage: usage::State,
    pub retention: retention::State,
}

impl State {
    /// Drops what the ended session loaded, keeping each screen's request counter moving so
    /// no reply still in flight lands in the next session.
    pub fn forget(&mut self) {
        self.shared = Shared::default();
        for screen in Screen::ALL {
            if let Some(panel) = self.panel(screen) {
                panel.forget();
            }
        }
    }

    fn panel(&mut self, screen: Screen) -> Option<&mut dyn Panel> {
        Some(match screen {
            Screen::Jobs => &mut self.jobs,
            Screen::Keys => &mut self.keys,
            Screen::Groups => &mut self.groups,
            Screen::Audit => &mut self.audit,
            Screen::Egress => &mut self.egress,
            Screen::Webhooks => &mut self.webhooks,
            Screen::Hooks => &mut self.hooks,
            Screen::Credits => &mut self.credits,
            Screen::Ipfs => &mut self.ipfs,
            Screen::Buckets => &mut self.buckets,
            Screen::AccessKeys => &mut self.access_keys,
            Screen::Sites => &mut self.sites,
            Screen::Usage => &mut self.usage,
            Screen::Retention => &mut self.retention,
            Screen::Confirm | Screen::Form | Screen::Detail => return None,
        })
    }

    fn panel_ref(&self, screen: Screen) -> Option<&dyn Panel> {
        Some(match screen {
            Screen::Jobs => &self.jobs,
            Screen::Keys => &self.keys,
            Screen::Groups => &self.groups,
            Screen::Audit => &self.audit,
            Screen::Egress => &self.egress,
            Screen::Webhooks => &self.webhooks,
            Screen::Hooks => &self.hooks,
            Screen::Credits => &self.credits,
            Screen::Ipfs => &self.ipfs,
            Screen::Buckets => &self.buckets,
            Screen::AccessKeys => &self.access_keys,
            Screen::Sites => &self.sites,
            Screen::Usage => &self.usage,
            Screen::Retention => &self.retention,
            Screen::Confirm | Screen::Form | Screen::Detail => return None,
        })
    }

    /// Alerts from what the admin screens have loaded (K5): never invented, each naming its
    /// source and the screen that shows it. Home lists them.
    pub fn alerts(&self) -> Vec<Alert> {
        let mut alerts = self.jobs.alerts();
        alerts.extend(self.keys.alerts());
        alerts.extend(self.audit.alerts());
        alerts.extend(self.webhooks.alerts());
        alerts
    }
}

/// One alert for Home: what is wrong, from which screen, and the action that opens it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub source: Screen,
    pub text: String,
    /// The root actions that open the screen, in order.
    pub open: Vec<RootAction>,
}

/// What every admin screen does. `shared` is the section's dialog and status line.
pub trait Panel {
    /// The screen became visible: load it, and start polling where it polls.
    fn shown(&mut self, shared: &mut Shared) -> Vec<RootCmd>;
    /// A key or palette action on the screen.
    fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd>;
    /// The screen's dialog was submitted with `values`.
    fn submit(
        &mut self,
        _shared: &mut Shared,
        _intent: Intent,
        _values: Vec<String>,
    ) -> Vec<RootCmd> {
        Vec::new()
    }
    /// A timer of the screen's polling chain fired while it is visible.
    fn poll(&mut self, _generation: u64) -> Vec<RootCmd> {
        Vec::new()
    }
    /// A command stopped without an answer; the root has shown why.
    /// The screen is visible again after its dialog closed: a polled screen starts a new chain
    /// (the dialog hid it, so the old one ended), unless a 403 stopped it.
    fn resumed(&mut self) -> Vec<RootCmd> {
        Vec::new()
    }

    fn interrupted(&mut self);
    fn forget(&mut self);
    fn view(&self, shared: &Shared) -> Node;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Jobs(jobs::Msg),
    Keys(keys::Msg),
    Groups(groups::Msg),
    Audit(audit::Msg),
    Egress(egress::Msg),
    Webhooks(webhooks::Msg),
    Hooks(hooks::Msg),
    Credits(credits::Msg),
    Ipfs(ipfs::Msg),
    Buckets(buckets::Msg),
    AccessKeys(access_keys::Msg),
    Sites(sites::Msg),
    Usage(usage::Msg),
    Retention(retention::Msg),
    /// [`COOLDOWN`] passed since the last manual refresh.
    Cooled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Jobs(jobs::Cmd),
    Keys(keys::Cmd),
    Groups(groups::Cmd),
    Audit(audit::Cmd),
    Egress(egress::Cmd),
    Webhooks(webhooks::Cmd),
    Hooks(hooks::Cmd),
    Credits(credits::Cmd),
    Ipfs(ipfs::Cmd),
    Buckets(buckets::Cmd),
    AccessKeys(access_keys::Cmd),
    Sites(sites::Cmd),
    Usage(usage::Cmd),
    Retention(retention::Cmd),
    /// Sleep, then fire `screen`'s polling timer of chain `generation`.
    Wait {
        screen: Screen,
        generation: u64,
        after: Duration,
    },
    /// Sleep [`TICK`], then tick the typed confirmation timer `generation`.
    Expire {
        generation: u64,
    },
    /// Sleep [`COOLDOWN`], then allow the next manual refresh.
    Cooldown,
}

impl Cmd {
    /// The screen that receives this command's failure (a [`ScreenId::Admin`]).
    pub fn screen(&self) -> ScreenId {
        ScreenId::Admin(match self {
            Self::Jobs(_) => Screen::Jobs,
            Self::Keys(_) => Screen::Keys,
            Self::Groups(_) => Screen::Groups,
            Self::Audit(_) => Screen::Audit,
            Self::Egress(_) => Screen::Egress,
            Self::Webhooks(_) => Screen::Webhooks,
            Self::Hooks(_) => Screen::Hooks,
            Self::Credits(_) => Screen::Credits,
            Self::Ipfs(_) => Screen::Ipfs,
            Self::Buckets(_) => Screen::Buckets,
            Self::AccessKeys(_) => Screen::AccessKeys,
            Self::Sites(_) => Screen::Sites,
            Self::Usage(_) => Screen::Usage,
            Self::Retention(_) => Screen::Retention,
            Self::Wait { screen, .. } => *screen,
            Self::Expire { .. } | Self::Cooldown => Screen::Form,
        })
    }
}

/// The next polling timer of `screen`'s chain after an answer, unless one is pending, the
/// polling stopped or it is paused (see [`kit::poll::Poll::arm`]).
pub(crate) fn wait(screen: Screen, poll: &mut kit::poll::Poll, interval: Duration) -> Vec<RootCmd> {
    poll.arm(interval)
        .map(|(generation, after)| {
            RootCmd::Admin(Cmd::Wait {
                screen,
                generation,
                after,
            })
        })
        .into_iter()
        .collect()
}

pub fn update(state: &mut State, msg: Msg) -> Vec<RootCmd> {
    let shared = &mut state.shared;
    match msg {
        Msg::Jobs(msg) => jobs::update(&mut state.jobs, shared, msg),
        Msg::Keys(msg) => keys::update(&mut state.keys, shared, msg),
        Msg::Groups(msg) => groups::update(&mut state.groups, shared, msg),
        Msg::Audit(msg) => audit::update(&mut state.audit, shared, msg),
        Msg::Egress(msg) => egress::update(&mut state.egress, shared, msg),
        Msg::Webhooks(msg) => webhooks::update(&mut state.webhooks, shared, msg),
        Msg::Hooks(msg) => hooks::update(&mut state.hooks, shared, msg),
        Msg::Credits(msg) => credits::update(&mut state.credits, shared, msg),
        Msg::Ipfs(msg) => ipfs::update(&mut state.ipfs, shared, msg),
        Msg::Buckets(msg) => buckets::update(&mut state.buckets, shared, msg),
        Msg::AccessKeys(msg) => access_keys::update(&mut state.access_keys, shared, msg),
        Msg::Sites(msg) => sites::update(&mut state.sites, shared, msg),
        Msg::Usage(msg) => usage::update(&mut state.usage, shared, msg),
        Msg::Retention(msg) => retention::update(&mut state.retention, shared, msg),
        Msg::Cooled => {
            shared.cooling = false;
            Vec::new()
        }
    }
}

/// Hands a key or palette action, or a failure, to `screen`.
pub fn deliver(state: &mut State, screen: Screen, delivery: Delivery) -> Vec<RootCmd> {
    match delivery {
        Delivery::Failed(_reported) => {
            if let Some(panel) = state.panel(screen) {
                panel.interrupted();
            }
            Vec::new()
        }
        Delivery::Action(action) if screen.is_modal() => on_dialog(state, action),
        Delivery::Action(RootAction::Admin(Action::Reload)) => reload(state, screen),
        Delivery::Action(RootAction::Admin(Action::Poll(target, generation))) => {
            match state.panel(screen) {
                Some(panel) if target == screen => panel.poll(generation),
                _ => Vec::new(),
            }
        }
        Delivery::Action(action) => with_panel(state, screen, |panel, shared| {
            panel.on_action(shared, action)
        }),
    }
}

/// `r` on `screen`: a manual refresh, at most once per [`COOLDOWN`]; a press during the
/// cooldown does nothing.
fn reload(state: &mut State, screen: Screen) -> Vec<RootCmd> {
    if state.shared.cooling {
        return Vec::new();
    }
    let mut cmds = with_panel(state, screen, |panel, shared| {
        panel.on_action(shared, RootAction::Admin(Action::Reload))
    });
    if !cmds.is_empty() {
        state.shared.cooling = true;
        cmds.push(RootCmd::Admin(Cmd::Cooldown));
    }
    cmds
}

/// Runs `step` on `screen`'s panel with the shared state beside it.
fn with_panel(
    state: &mut State,
    screen: Screen,
    step: impl FnOnce(&mut dyn Panel, &mut Shared) -> Vec<RootCmd>,
) -> Vec<RootCmd> {
    let mut shared = std::mem::take(&mut state.shared);
    let cmds = state
        .panel(screen)
        .map(|panel| step(panel, &mut shared))
        .unwrap_or_default();
    state.shared = shared;
    cmds
}

/// A key on the open dialog.
fn on_dialog(state: &mut State, action: RootAction) -> Vec<RootCmd> {
    if let RootAction::Admin(Action::Expire(generation)) = action {
        return expire(state, generation);
    }
    let Some(dialog) = state.shared.dialog.as_mut() else {
        // The root's modal outlived the dialog: close it.
        return vec![RootCmd::Action(RootAction::Back)];
    };
    let owner = dialog.owner;
    match dialog.on_action(action) {
        Outcome::Nothing => Vec::new(),
        Outcome::Copy(secret) => {
            state
                .shared
                .flash(owner, Tone::Ok, "Copied to the clipboard.");
            vec![RootCmd::Copy(secret.expose().to_owned())]
        }
        Outcome::Close => {
            let mut cmds = state.shared.close();
            cmds.extend(resume(state, owner));
            cmds
        }
        Outcome::Submit(values) => {
            let intent = dialog.intent.clone();
            with_panel(state, owner, |panel, shared| {
                panel.submit(shared, intent, values)
            })
        }
    }
}

/// A dialog closed over `owner`: its polling chain, ended while the dialog had the keys,
/// starts again.
fn resume(state: &mut State, owner: Screen) -> Vec<RootCmd> {
    with_panel(state, owner, |panel, _| panel.resumed())
}

/// A tick of the typed confirmation timer `generation`: after [`IDLE_TICKS`] ticks without
/// input the confirmation closes and sends nothing. The chain ends with its dialog. While the
/// request is in flight the ticks are not counted, but the chain goes on: a refused request
/// leaves the confirmation open, and it must still close by itself.
fn expire(state: &mut State, generation: u64) -> Vec<RootCmd> {
    let busy = state.shared.dialog.as_ref().is_some_and(|d| d.busy);
    let current = state.shared.dialog.as_mut().and_then(Dialog::form_mut);
    let Some(form) = current.filter(|f| f.expect.is_some() && f.generation == generation) else {
        return Vec::new();
    };
    if busy {
        form.idle = 0;
        return vec![RootCmd::Admin(Cmd::Expire { generation })];
    }
    form.idle += 1;
    if form.idle < IDLE_TICKS {
        return vec![RootCmd::Admin(Cmd::Expire { generation })];
    }
    let owner = state
        .shared
        .dialog
        .as_ref()
        .map_or(Screen::Keys, |d| d.owner);
    let mut cmds = state.shared.close();
    state.shared.flash(
        owner,
        Tone::Warn,
        "Cancelled after 60 s without input; nothing was sent.",
    );
    cmds.extend(resume(state, owner));
    cmds
}

/// The root closed the modal itself (a section key, or another modal over it): the dialog is
/// gone too, with any secret it held.
pub fn closed(state: &mut State) {
    state.shared.dialog = None;
}

/// The console's clock moved to `now`. The admin screens poll through their own timer chains
/// (`kit/poll.rs`), which run only while their screen is shown, so the root's tick has nothing
/// to do here.
pub fn tick(
    _state: &mut State,
    _visible: Option<Screen>,
    _now: std::time::Duration,
) -> Vec<RootCmd> {
    Vec::new()
}

/// Takes the caller's permissions, for the screen whose halves need different ones. Says whether
/// they changed for it.
pub fn permit(state: &mut State, caps: &Capabilities) -> bool {
    state.retention.permit(caps)
}

/// `screen` became visible: start loading or polling it.
pub fn shown(state: &mut State, screen: Screen) -> Vec<RootCmd> {
    with_panel(state, screen, |panel, shared| panel.shown(shared))
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> RootMsg {
    if let Some((after, then)) = timer(&cmd) {
        tokio::time::sleep(after).await;
        return then;
    }
    RootMsg::Admin(run_screen(cmd, remote).await)
}

/// A timer command: how long it sleeps and what it posts then. A polling or confirmation timer
/// posts an action, which the root hands to the visible screen only.
fn timer(cmd: &Cmd) -> Option<(Duration, RootMsg)> {
    let action = |action| RootMsg::Action(RootAction::Admin(action));
    match *cmd {
        Cmd::Wait {
            screen,
            generation,
            after,
        } => Some((after, action(Action::Poll(screen, generation)))),
        Cmd::Expire { generation } => Some((TICK, action(Action::Expire(generation)))),
        Cmd::Cooldown => Some((COOLDOWN, RootMsg::Admin(Msg::Cooled))),
        _ => None,
    }
}

/// A screen's command on its way to its message. Boxed, so the dispatch stays one flat `match`.
type Answer<'a> = Pin<Box<dyn Future<Output = Msg> + Send + 'a>>;

fn answer<'a, T: 'a>(
    run: impl Future<Output = T> + Send + 'a,
    msg: impl FnOnce(T) -> Msg + Send + 'a,
) -> Answer<'a> {
    Box::pin(async move { msg(run.await) })
}

fn run_screen(cmd: Cmd, remote: &dyn Remote) -> Answer<'_> {
    match cmd {
        Cmd::Jobs(cmd) => answer(jobs::run(cmd, remote), Msg::Jobs),
        Cmd::Keys(cmd) => answer(keys::run(cmd, remote), Msg::Keys),
        Cmd::Groups(cmd) => answer(groups::run(cmd, remote), Msg::Groups),
        Cmd::Audit(cmd) => answer(audit::run(cmd, remote), Msg::Audit),
        Cmd::Egress(cmd) => answer(egress::run(cmd, remote), Msg::Egress),
        Cmd::Webhooks(cmd) => answer(webhooks::run(cmd, remote), Msg::Webhooks),
        Cmd::Hooks(cmd) => answer(hooks::run(cmd, remote), Msg::Hooks),
        Cmd::Credits(cmd) => answer(credits::run(cmd, remote), Msg::Credits),
        Cmd::Ipfs(cmd) => answer(ipfs::run(cmd, remote), Msg::Ipfs),
        Cmd::Buckets(cmd) => answer(buckets::run(cmd, remote), Msg::Buckets),
        Cmd::AccessKeys(cmd) => answer(access_keys::run(cmd, remote), Msg::AccessKeys),
        Cmd::Sites(cmd) => answer(sites::run(cmd, remote), Msg::Sites),
        Cmd::Usage(cmd) => answer(usage::run(cmd, remote), Msg::Usage),
        Cmd::Retention(cmd) => answer(retention::run(cmd, remote), Msg::Retention),
        // Timers never get here ([`run`] sleeps through them); this answer would only end a
        // manual-refresh cooldown early.
        Cmd::Wait { .. } | Cmd::Expire { .. } | Cmd::Cooldown => {
            Box::pin(std::future::ready(Msg::Cooled))
        }
    }
}

pub fn view(state: &State, screen: Screen) -> Node {
    if let Some(panel) = state.panel_ref(screen) {
        return panel.view(&state.shared);
    }
    match &state.shared.dialog {
        Some(dialog) => dialog.view(screen.key_base()),
        None => Node::label(screen.key_base(), ""),
    }
}

#[cfg(test)]
mod tests;
