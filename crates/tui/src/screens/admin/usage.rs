//! Admin → Usage (quotas Q19): the organization's stored bytes against its limit, its plan and
//! how that was resolved, the operator's override (read-only), and the users with their caps.
//! `e` sets the selected user's cap, `x` clears it and `p` asks for a plan sync.

use termite::Node;

use super::kit::dialog::{Dialog, Field, Intent, Line};
use super::kit::fmt::{self, maybe};
use super::kit::list::{Cell, Column, Row, column};
use super::kit::paged::{Handled, Paged};
use super::kit::style::{Lines, Tone, span};
use super::kit::{ROWS, Shared, failure, top};
use super::{Action, Cmd as AdminCmd, Panel, Screen, needs, screen_key};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key};
use crate::remote::admin::types::{Page, UsageOverview, UserUsage};
use crate::remote::{Remote, RemoteResult};
use crate::screens::ScreenId;

const HERE: &[ScreenId] = &[Screen::Usage.id()];

pub const BINDINGS: &[Binding] = &[
    screen_key(
        Action::Edit,
        "Set the user's storage cap",
        &[&[Key::Char('e')]],
        HERE,
        needs::SET_CAPS,
    ),
    screen_key(
        Action::Remove,
        "Clear the user's storage cap",
        &[&[Key::Char('x')]],
        HERE,
        needs::SET_CAPS,
    ),
    screen_key(
        Action::RefreshPlan,
        "Refresh the plan",
        &[&[Key::Char('p')]],
        HERE,
        needs::QUOTAS,
    ),
];

const COLUMNS: &[Column] = &[
    column("User", 28),
    column("Used", 12),
    column("Pending", 12),
    column("Cap", 12),
    column("Level", 12),
];

/// Lines between the status line and the table.
const HEADER: usize = 4;

/// The color of a level: green, amber from the first warning level, red at the limit.
fn tone(level: u8) -> Tone {
    match level {
        0 => Tone::Ok,
        100.. => Tone::Bad,
        _ => Tone::Warn,
    }
}

fn level_word(level: u8) -> String {
    match level {
        0 => "ok".to_owned(),
        100.. => "exceeded".to_owned(),
        level => format!("over {level} %"),
    }
}

impl Row for UserUsage {
    fn cells(&self) -> Vec<Cell> {
        let cap = match self.cap {
            Some(cap) => Cell::number(fmt::size(cap), cap),
            None => Cell::muted("none"),
        };
        vec![
            Cell::toned(&self.subject, Tone::Strong),
            Cell::number(fmt::size(self.used), self.used),
            Cell::number(fmt::size(self.pending), self.pending),
            cap,
            Cell::toned(level_word(self.level), tone(self.level)),
        ]
    }

    fn id(&self) -> String {
        self.subject.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub overview: Option<UsageOverview>,
    pub users: Paged<UserUsage>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            overview: None,
            users: Paged::new(COLUMNS),
        }
    }
}

/// An answer of [`Cmd::Load`]: the overview comes with the first page only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub overview: Option<UsageOverview>,
    pub users: Page<UserUsage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Loaded {
        request: u64,
        more: bool,
        result: RemoteResult<Box<Loaded>>,
    },
    CapSet {
        subject: String,
        result: RemoteResult<UserUsage>,
    },
    CapCleared {
        subject: String,
        result: RemoteResult<()>,
    },
    PlanQueued(RemoteResult<()>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load { request: u64, page: Option<String> },
    SetCap { subject: String, bytes: u64 },
    ClearCap(String),
    RefreshPlan,
}

fn cmd(cmd: Cmd) -> RootCmd {
    RootCmd::Admin(AdminCmd::Usage(cmd))
}

/// A size as people type it: a whole or decimal number and a unit (`20 GB`, `1.5 TiB`, `500
/// MiB`). `GB` is 10^9 bytes and `GiB` 2^30, as the server counts them.
pub fn parse_size(text: &str) -> Result<u64, &'static str> {
    const PROBLEM: &str = "A size with its unit, such as 20 GB or 500 MiB.";
    let text = text.trim();
    let split = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .ok_or(PROBLEM)?;
    let (number, unit) = text.split_at(split);
    let unit = unit_bytes(unit.trim()).ok_or(PROBLEM)?;
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    // Integers, so a cap is exact; more than nine decimals would change no shown digit.
    if fraction.len() > 9 {
        return Err(PROBLEM);
    }
    let digits: u128 = format!("{whole}{fraction}").parse().map_err(|_| PROBLEM)?;
    let scale = 10_u128.pow(u32::try_from(fraction.len()).unwrap_or(0));
    let bytes = digits.checked_mul(unit).ok_or("That is too large.")? / scale;
    // The server stores signed 64-bit byte counts.
    i64::try_from(bytes)
        .ok()
        .and_then(|bytes| u64::try_from(bytes).ok())
        .ok_or("That is too large.")
}

fn unit_bytes(unit: &str) -> Option<u128> {
    Some(match unit.to_ascii_lowercase().as_str() {
        "b" => 1,
        "kb" => 1_000,
        "mb" => 1_000_000,
        "gb" => 1_000_000_000,
        "tb" => 1_000_000_000_000,
        "kib" => 1 << 10,
        "mib" => 1 << 20,
        "gib" => 1 << 30,
        "tib" => 1 << 40,
        _ => return None,
    })
}

impl State {
    fn load(&mut self, more: bool) -> Vec<RootCmd> {
        let begun = self.users.begin(more);
        begun
            .map(|(request, page)| cmd(Cmd::Load { request, page }))
            .into_iter()
            .collect()
    }

    fn edit(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let Some(user) = self.users.list.selected() else {
            return Vec::new();
        };
        let current = match user.cap {
            Some(cap) => format!(
                "{} uses {}, capped at {}.",
                user.subject,
                fmt::size(user.used),
                fmt::size(cap)
            ),
            None => format!(
                "{} uses {}, without a cap.",
                user.subject,
                fmt::size(user.used)
            ),
        };
        let cap = Field::text("Cap", "").hint("such as 20 GB or 500 MiB");
        let dialog = Dialog::form(
            Screen::Usage,
            "Set a storage cap",
            Intent::SetCap(user.subject.clone()),
            vec![cap],
        );
        shared.open(dialog.with_body(vec![
            Line::plain(current),
            Line::new(
                "Below the current usage, new uploads are refused; nothing is deleted.",
                Tone::Muted,
            ),
        ]))
    }

    fn clear(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let capped = self.users.list.selected().filter(|user| user.cap.is_some());
        let Some(user) = capped else {
            return Vec::new();
        };
        shared.open(Dialog::confirm(
            Screen::Usage,
            "Clear a storage cap",
            Intent::ClearCap(user.subject.clone()),
            vec![Line::plain(format!(
                "Clear the cap of {}? Only the organization's limit applies then.",
                user.subject
            ))],
        ))
    }

    fn set(shared: &mut Shared, subject: String, values: &[String]) -> Vec<RootCmd> {
        match parse_size(values.first().map_or("", String::as_str)) {
            Ok(bytes) => vec![cmd(Cmd::SetCap { subject, bytes })],
            Err(problem) => {
                if let Some(dialog) = shared.dialog.as_mut() {
                    dialog.busy = false;
                    dialog.field_error(0, problem);
                }
                Vec::new()
            }
        }
    }

    fn loaded(
        &mut self,
        request: u64,
        more: bool,
        result: RemoteResult<Box<Loaded>>,
    ) -> Vec<RootCmd> {
        let current = self.users.load.request == request;
        let users = result.map(|loaded| {
            if current && loaded.overview.is_some() {
                self.overview = loaded.overview;
            }
            loaded.users
        });
        self.users.loaded(Screen::Usage, request, more, users)
    }

    fn cap_cleared(&mut self, subject: &str) {
        let row = self.users.list.rows().iter().find(|u| u.subject == subject);
        if let Some(row) = row.cloned() {
            let row = UserUsage {
                cap: None,
                level: 0,
                ..row
            };
            self.users.list.update(subject, row);
        }
    }
}

pub fn update(state: &mut State, shared: &mut Shared, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Loaded {
            request,
            more,
            result,
        } => state.loaded(request, more, result),
        Msg::CapSet { subject, result } => {
            let intent = Intent::SetCap(subject.clone());
            let cmds = shared.settle(Screen::Usage, &intent, &result, || {
                format!("Set the cap of {subject}.")
            });
            if let Ok(user) = result {
                state.users.list.update(&subject, user);
            }
            cmds
        }
        Msg::CapCleared { subject, result } => {
            let intent = Intent::ClearCap(subject.clone());
            let cmds = shared.settle(Screen::Usage, &intent, &result, || {
                format!("Cleared the cap of {subject}.")
            });
            if result.is_ok() {
                state.cap_cleared(&subject);
            }
            cmds
        }
        Msg::PlanQueued(Ok(())) => {
            let text = "Plan sync queued; r shows its outcome.";
            shared.flash(Screen::Usage, Tone::Ok, text);
            Vec::new()
        }
        Msg::PlanQueued(Err(error)) => {
            shared.flash(Screen::Usage, Tone::Bad, error.to_string());
            failure(Screen::Usage, error)
        }
    }
}

/// The plan's lines above the table.
fn header(out: &mut Lines, overview: &UsageOverview) {
    let tenant = overview.usage.tenant;
    let mut storage = vec![
        span("Storage   ", Tone::Muted),
        span(tenant.text(), tone(tenant.level)),
    ];
    if tenant.limit.is_none() {
        storage.push(span(", no limit", Tone::Muted));
    }
    if tenant.level > 0 {
        storage.push(span(
            format!(" · {}", level_word(tenant.level)),
            tone(tenant.level),
        ));
    }
    if tenant.pending > 0 {
        storage.push(span(
            format!(" · {} pending", fmt::size(tenant.pending)),
            Tone::Muted,
        ));
    }
    out.spans(storage);

    let plan_tone = match overview.plan_status.as_str() {
        "unknown_plan" | "unauthorized" => Tone::Warn,
        _ => Tone::Muted,
    };
    let plan = overview.usage.plan.as_deref().unwrap_or("none");
    let status = overview.plan_status.replace('_', " ");
    let mut plan = vec![
        span("Plan      ", Tone::Muted),
        span(plan, Tone::Strong),
        span(format!(" · {status}"), plan_tone),
    ];
    if overview.expires_at.is_some() {
        plan.push(span(
            format!(" · expires {}", maybe(overview.expires_at)),
            Tone::Muted,
        ));
    }
    out.spans(plan);

    let mut sync = vec![
        span("Last sync ", Tone::Muted),
        span(maybe(overview.synced_at), Tone::Strong),
    ];
    if let Some(error) = &overview.sync_error {
        sync.push(span(format!(" · last try failed: {error}"), Tone::Warn));
    }
    out.spans(sync);

    let value = overview
        .override_bytes
        .map_or_else(|| "none".to_owned(), fmt::size);
    let reason = overview.override_reason.as_deref();
    let reason = reason.map_or_else(String::new, |reason| format!(" · {reason}"));
    out.spans(vec![
        span("Override  ", Tone::Muted),
        span(value, Tone::Strong),
        span(format!("{reason} · set by operators"), Tone::Muted),
    ]);
}

impl Panel for State {
    fn shown(&mut self, _shared: &mut Shared) -> Vec<RootCmd> {
        self.load(false)
    }

    fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd> {
        match self.users.on_action(shared, Screen::Usage, &action) {
            Handled::Yes(cmds) => return cmds,
            Handled::More => return self.load(true),
            Handled::No => {}
        }
        match action {
            RootAction::Admin(Action::Reload) => self.load(false),
            RootAction::Admin(Action::Edit) => self.edit(shared),
            RootAction::Admin(Action::Remove) => self.clear(shared),
            RootAction::Admin(Action::RefreshPlan) => vec![cmd(Cmd::RefreshPlan)],
            _ => Vec::new(),
        }
    }

    fn submit(&mut self, shared: &mut Shared, intent: Intent, values: Vec<String>) -> Vec<RootCmd> {
        match intent {
            Intent::SetCap(subject) => Self::set(shared, subject, &values),
            Intent::ClearCap(subject) => vec![cmd(Cmd::ClearCap(subject))],
            Intent::Filter(_) => self.users.filtered(shared, &values),
            _ => Vec::new(),
        }
    }

    fn interrupted(&mut self) {
        self.users.load.interrupted();
    }

    fn forget(&mut self) {
        self.overview = None;
        self.users.forget();
    }

    fn view(&self, shared: &Shared) -> Node {
        let mut out = Lines::new(Screen::Usage.key_base());
        top(
            &mut out,
            shared,
            Screen::Usage,
            "stored bytes and caps · e sets a cap, x clears it, p refreshes the plan",
            &self.users.load,
        );
        if let Some(overview) = &self.overview {
            header(&mut out, overview);
        }
        out.blank();
        self.users
            .view(&mut out, ROWS - HEADER, "No user has stored anything yet.");
        out.column()
    }
}

async fn load(page: Option<String>, remote: &dyn Remote) -> RemoteResult<Box<Loaded>> {
    let overview = match page {
        None => Some(remote.usage_overview().await?),
        Some(_) => None,
    };
    let users = remote.list_user_usage(page).await?;
    Ok(Box::new(Loaded { overview, users }))
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Msg {
    match cmd {
        Cmd::Load { request, page } => Msg::Loaded {
            request,
            more: page.is_some(),
            result: load(page, remote).await,
        },
        Cmd::SetCap { subject, bytes } => {
            let result = remote.set_cap(subject.clone(), bytes).await;
            Msg::CapSet { subject, result }
        }
        Cmd::ClearCap(subject) => {
            let result = remote.clear_cap(subject.clone()).await;
            Msg::CapCleared { subject, result }
        }
        Cmd::RefreshPlan => Msg::PlanQueued(remote.refresh_plan().await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_are_typed_with_a_decimal_or_a_binary_unit() {
        assert_eq!(parse_size("20 GB"), Ok(20_000_000_000));
        assert_eq!(parse_size(" 20gib "), Ok(20 << 30));
        assert_eq!(parse_size("1.5 TiB"), Ok(3 << 39));
        assert_eq!(parse_size("0 B"), Ok(0));
        for bad in [
            "",
            "20",
            "GB",
            "-1 GB",
            "1.2.3 GB",
            "20 parsecs",
            "1.0000000001 GB",
        ] {
            assert!(parse_size(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_size("99999999 TiB"), Err("That is too large."));
    }
}
