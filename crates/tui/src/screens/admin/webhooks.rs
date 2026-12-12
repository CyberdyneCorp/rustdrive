//! Admin → Webhooks (K9): subscriptions above the selected one's deliveries (newest first,
//! refreshed every 15 s while visible). `Tab` moves between them. `a` creates a webhook and
//! shows its signing secret once, with a copy key; closing that dialog drops the secret. `e`
//! edits (target, event kinds, on or off), `x` deletes, `p` replays from the selected delivery's
//! cursor and `Enter` shows a delivery in full.

use std::time::Duration;

use termite::Node;
use uuid::Uuid;

use super::kit::dialog::{Dialog, Field, Intent, Line};
use super::kit::fmt::{self, stamp};
use super::kit::list::{Cell, Column, List, Moved, Row, column};
use super::kit::load::Load;
use super::kit::poll::Poll;
use super::kit::style::{Lines, Tone, badge, span};
use super::kit::{Shared, failure, top};
use super::{Action, Alert, Cmd as AdminCmd, Panel, Screen, needs, screen_key, wait};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key};
use crate::remote::admin::types::{CreatedWebhook, Delivery, Page, Webhook, WebhookForm};
use crate::remote::{Remote, RemoteResult};
use crate::screens::ScreenId;

/// How often the visible screen refreshes the selected webhook's deliveries.
pub const INTERVAL: Duration = Duration::from_secs(15);

const HERE: &[ScreenId] = &[Screen::Webhooks.id()];

pub const BINDINGS: &[Binding] = &[
    screen_key(
        Action::SwitchPane,
        "Webhooks or deliveries",
        &[&[Key::Tab]],
        HERE,
        needs::WEBHOOKS,
    ),
    screen_key(
        Action::Add,
        "Create a webhook",
        &[&[Key::Char('a')]],
        HERE,
        needs::WEBHOOKS,
    ),
    screen_key(
        Action::Edit,
        "Edit the webhook",
        &[&[Key::Char('e')]],
        HERE,
        needs::WEBHOOKS,
    ),
    screen_key(
        Action::Remove,
        "Delete the webhook",
        &[&[Key::Char('x')]],
        HERE,
        needs::WEBHOOKS,
    ),
    screen_key(
        Action::Replay,
        "Replay from the selected delivery",
        &[&[Key::Char('p')]],
        HERE,
        needs::WEBHOOKS,
    ),
    screen_key(
        Action::Open,
        "Show the delivery",
        &[&[Key::Enter]],
        HERE,
        needs::WEBHOOKS,
    ),
];

const HOOK_COLUMNS: &[Column] = &[
    column("Target", 36),
    column("Events", 18),
    column("Status", 24),
    column("Owner", 8),
];
const DELIVERY_COLUMNS: &[Column] = &[
    column("When", 12),
    column("Event", 22),
    column("Result", 18),
    column("Try", 4),
    column("Code", 5),
    column("Error", 30),
];

impl Row for Webhook {
    fn cells(&self) -> Vec<Cell> {
        let events = if self.kinds.is_empty() {
            "every event".to_owned()
        } else {
            self.kinds.join(", ")
        };
        vec![
            Cell::link(fmt::clip(&self.target_url, 36), &self.target_url),
            Cell::muted(events),
            status(self),
            Cell::muted(&self.owner),
        ]
    }

    fn id(&self) -> String {
        self.id.to_string()
    }
}

fn status(webhook: &Webhook) -> Cell {
    match (&webhook.disabled_reason, webhook.failing_since) {
        (Some(reason), _) if reason == "delivery_failures" => {
            Cell::toned(badge("disabled: failures", Tone::Bad), Tone::Bad)
        }
        (Some(_), _) => Cell::toned(badge("disabled", Tone::Muted), Tone::Muted),
        (None, Some(since)) => Cell::toned(
            badge(&format!("failing {}", stamp(since)), Tone::Warn),
            Tone::Warn,
        ),
        (None, None) => Cell::toned(badge("active", Tone::Ok), Tone::Ok),
    }
}

impl Row for Delivery {
    fn cells(&self) -> Vec<Cell> {
        let tone = match self.status.as_str() {
            "succeeded" => Tone::Ok,
            "failed" => Tone::Bad,
            _ => Tone::Warn,
        };
        vec![
            Cell::muted(stamp(self.at)),
            Cell::text(&self.kind),
            Cell::toned(badge(&self.status, tone), tone),
            Cell::number(self.attempt.to_string(), self.attempt),
            Cell::text(
                self.response_code
                    .map_or_else(|| "—".into(), |c| c.to_string()),
            ),
            Cell::toned(self.error.clone().unwrap_or_default(), Tone::Muted),
        ]
    }

    fn id(&self) -> String {
        format!(
            "{}#{}",
            self.cursor.as_deref().unwrap_or_default(),
            self.attempt
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pane {
    #[default]
    Webhooks,
    Deliveries,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub webhooks: List<Webhook>,
    pub deliveries: List<Delivery>,
    pub focus: Pane,
    pub load: Load,
    pub deliveries_load: Load,
    pub poll: Poll,
    /// The webhook whose deliveries are shown.
    pub showing: Option<Uuid>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            webhooks: List::new(HOOK_COLUMNS),
            deliveries: List::new(DELIVERY_COLUMNS),
            focus: Pane::Webhooks,
            load: Load::default(),
            deliveries_load: Load::default(),
            poll: Poll::default(),
            showing: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Loaded {
        request: u64,
        more: bool,
        result: RemoteResult<Page<Webhook>>,
    },
    Deliveries {
        request: u64,
        webhook: Uuid,
        more: bool,
        result: RemoteResult<Page<Delivery>>,
    },
    Created(RemoteResult<CreatedWebhook>),
    Updated {
        id: Uuid,
        result: RemoteResult<Webhook>,
    },
    Deleted {
        id: Uuid,
        result: RemoteResult<()>,
    },
    Replayed {
        id: Uuid,
        from: String,
        result: RemoteResult<()>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load {
        request: u64,
        page: Option<String>,
    },
    Deliveries {
        request: u64,
        webhook: Uuid,
        page: Option<String>,
    },
    Create(WebhookForm),
    Update {
        id: Uuid,
        form: WebhookForm,
    },
    Delete(Uuid),
    Replay {
        id: Uuid,
        from: String,
    },
}

fn cmd(cmd: Cmd) -> RootCmd {
    RootCmd::Admin(AdminCmd::Webhooks(cmd))
}

/// The form's event kinds: comma or space separated.
fn kinds(text: &str) -> Vec<String> {
    let words = text
        .split([',', ' '])
        .map(str::trim)
        .filter(|w| !w.is_empty());
    words.map(str::to_owned).collect()
}

/// The server's rule for a target: an absolute `https` URL.
pub fn check_url(url: &str) -> Result<(), &'static str> {
    match url.strip_prefix("https://") {
        Some(rest) if !rest.is_empty() && !rest.contains(char::is_whitespace) => Ok(()),
        Some(_) => Err("A full URL, such as https://hooks.example.com/rustdrive."),
        None => Err("Webhooks are delivered over https only."),
    }
}

impl State {
    fn load(&mut self, more: bool) -> Vec<RootCmd> {
        let page = if more {
            self.webhooks.next.clone()
        } else {
            None
        };
        let Some(request) = self.load.begin() else {
            return Vec::new();
        };
        vec![cmd(Cmd::Load { request, page })]
    }

    /// Loads the selected webhook's deliveries (the first page, or the next).
    fn load_deliveries(&mut self, more: bool) -> Vec<RootCmd> {
        let Some(webhook) = self.webhooks.selected().map(|w| w.id) else {
            self.showing = None;
            self.deliveries.replace(Vec::new(), None);
            return Vec::new();
        };
        if self.showing != Some(webhook) {
            self.deliveries.replace(Vec::new(), None);
            self.deliveries.cursor = 0;
        }
        self.showing = Some(webhook);
        let page = if more {
            self.deliveries.next.clone()
        } else {
            None
        };
        let Some(request) = self.deliveries_load.begin() else {
            return Vec::new();
        };
        vec![cmd(Cmd::Deliveries {
            request,
            webhook,
            page,
        })]
    }

    fn selected(&self) -> Option<&Webhook> {
        self.webhooks.selected()
    }

    fn form(
        shared: &mut Shared,
        title: &str,
        intent: Intent,
        webhook: Option<&Webhook>,
    ) -> Vec<RootCmd> {
        let mut fields = vec![
            Field::text(
                "Target URL",
                webhook.map(|w| w.target_url.clone()).unwrap_or_default(),
            )
            .hint("https only; the host must be on the egress allowlist"),
            Field::text(
                "Event kinds",
                webhook.map(|w| w.kinds.join(", ")).unwrap_or_default(),
            )
            .hint("comma separated, such as file.created; empty: every event"),
        ];
        if let Some(webhook) = webhook {
            fields.push(Field::toggle("Active", webhook.active));
        }
        shared.open(Dialog::form(Screen::Webhooks, title, intent, fields))
    }

    fn replay(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let (Some(webhook), Some(delivery)) = (self.selected(), self.deliveries.selected()) else {
            return Vec::new();
        };
        if self.focus != Pane::Deliveries {
            shared.flash(
                Screen::Webhooks,
                Tone::Muted,
                "Select a delivery (Tab) to replay from it.",
            );
            return Vec::new();
        }
        let Some(cursor) = delivery.cursor.clone() else {
            shared.flash(
                Screen::Webhooks,
                Tone::Warn,
                "This delivery has no cursor to replay from.",
            );
            return Vec::new();
        };
        let body = vec![
            Line::plain(format!(
                "Deliver again every matching event after {}?",
                stamp(delivery.at)
            )),
            Line::new(format!("To {}", webhook.target_url), Tone::Muted),
        ];
        shared.open(Dialog::confirm(
            Screen::Webhooks,
            "Replay deliveries",
            Intent::Replay(webhook.id, cursor),
            body,
        ))
    }

    fn open(&mut self, shared: &mut Shared) -> Vec<RootCmd> {
        if self.focus == Pane::Webhooks {
            self.focus = Pane::Deliveries;
            return Vec::new();
        }
        let Some(delivery) = self.deliveries.selected() else {
            return Vec::new();
        };
        let body = vec![
            Line::plain(format!("When      {}", fmt::when(delivery.at))),
            Line::plain(format!("Event     {}", delivery.kind)),
            Line::plain(format!("Result    {}", delivery.status)),
            Line::plain(format!("Attempt   {}", delivery.attempt)),
            Line::plain(format!(
                "Response  {}",
                delivery
                    .response_code
                    .map_or_else(|| "none".to_owned(), |c| c.to_string())
            )),
            Line::new(
                delivery.error.clone().unwrap_or_else(|| "No error.".into()),
                Tone::Bad,
            ),
        ];
        shared.open(Dialog::detail(Screen::Webhooks, "Delivery", body, None))
    }

    fn remove(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let Some(webhook) = self.selected() else {
            return Vec::new();
        };
        let body = vec![
            Line::plain(format!("Delete the webhook to {}?", webhook.target_url)),
            Line::new("Its delivery log goes with it.", Tone::Warn),
        ];
        shared.open(Dialog::confirm(
            Screen::Webhooks,
            "Delete a webhook",
            Intent::DeleteWebhook(webhook.id),
            body,
        ))
    }

    fn on_admin(&mut self, shared: &mut Shared, action: Action) -> Vec<RootCmd> {
        match action {
            Action::Reload => {
                self.poll.restart();
                let mut cmds = self.load(false);
                cmds.push(RootCmd::Login(crate::screens::login::Cmd::Identify));
                cmds
            }
            Action::SwitchPane => {
                self.focus = match self.focus {
                    Pane::Webhooks => Pane::Deliveries,
                    Pane::Deliveries => Pane::Webhooks,
                };
                Vec::new()
            }
            Action::Sort => {
                self.focused_list().cycle_sort();
                self.follow()
            }
            Action::Filter => shared.open(Dialog::form(
                Screen::Webhooks,
                "Filter",
                Intent::Filter(Screen::Webhooks),
                vec![Field::text("Contains", self.focused_list_filter())],
            )),
            Action::Add => Self::form(shared, "New webhook", Intent::CreateWebhook, None),
            Action::Edit => match self.selected() {
                Some(webhook) => Self::form(
                    shared,
                    "Edit the webhook",
                    Intent::EditWebhook(webhook.id),
                    Some(webhook),
                ),
                None => Vec::new(),
            },
            Action::Remove => self.remove(shared),
            Action::Replay => self.replay(shared),
            Action::Open => self.open(shared),
            _ => Vec::new(),
        }
    }

    fn focused_list(&mut self) -> &mut dyn Sortable {
        match self.focus {
            Pane::Webhooks => &mut self.webhooks,
            Pane::Deliveries => &mut self.deliveries,
        }
    }

    fn focused_list_filter(&self) -> String {
        match self.focus {
            Pane::Webhooks => self.webhooks.filter.clone(),
            Pane::Deliveries => self.deliveries.filter.clone(),
        }
    }

    /// The deliveries follow the selected webhook.
    fn follow(&mut self) -> Vec<RootCmd> {
        let selected = self.selected().map(|w| w.id);
        if selected == self.showing {
            return Vec::new();
        }
        // A request in flight for another webhook is not doubled: its reply is dropped and
        // this one sent then (`deliveries_loaded`).
        self.load_deliveries(false)
    }

    fn list_action(&mut self, action: RootAction) -> Vec<RootCmd> {
        match self.focus {
            Pane::Webhooks => match self.webhooks.on_action(action) {
                Moved::LoadMore => {
                    let mut cmds = self.load(true);
                    cmds.extend(self.follow());
                    cmds
                }
                Moved::Moved => self.follow(),
                Moved::Ignored => Vec::new(),
            },
            Pane::Deliveries => match self.deliveries.on_action(action) {
                Moved::LoadMore => self.load_deliveries(true),
                Moved::Moved | Moved::Ignored => Vec::new(),
            },
        }
    }

    fn submit_form(shared: &mut Shared, intent: &Intent, values: &[String]) -> Vec<RootCmd> {
        let url = values.first().cloned().unwrap_or_default();
        if let Err(problem) = check_url(&url) {
            if let Some(dialog) = shared.dialog.as_mut() {
                dialog.busy = false;
                dialog.field_error(0, problem);
            }
            return Vec::new();
        }
        let form = WebhookForm {
            target_url: url,
            kinds: kinds(values.get(1).map_or("", String::as_str)),
            active: values.get(2).map(|v| v == "on"),
        };
        match intent {
            Intent::EditWebhook(id) => vec![cmd(Cmd::Update { id: *id, form })],
            _ => vec![cmd(Cmd::Create(form))],
        }
    }

    fn loaded(&mut self, more: bool, result: RemoteResult<Page<Webhook>>) -> Vec<RootCmd> {
        match result {
            Ok(page) => {
                if more {
                    self.webhooks.append(page.rows, page.next);
                } else {
                    self.webhooks.replace(page.rows, page.next);
                }
                self.load.succeeded();
                self.load_deliveries(false)
            }
            Err(error) => {
                self.load.failed(&error);
                failure(Screen::Webhooks, error)
            }
        }
    }

    fn deliveries_loaded(
        &mut self,
        webhook: Uuid,
        more: bool,
        result: RemoteResult<Page<Delivery>>,
    ) -> Vec<RootCmd> {
        if self.showing != Some(webhook) {
            return self.load_deliveries(false);
        }
        let mut cmds = match result {
            Ok(page) => {
                if more {
                    self.deliveries.append(page.rows, page.next);
                } else {
                    self.deliveries.replace(page.rows, page.next);
                }
                self.deliveries_load.succeeded();
                self.poll.succeeded();
                self.poll.pages(more);
                Vec::new()
            }
            Err(error) => {
                self.deliveries_load.failed(&error);
                self.poll.failed(&error);
                failure(Screen::Webhooks, error)
            }
        };
        cmds.extend(wait(Screen::Webhooks, &mut self.poll, INTERVAL));
        cmds
    }

    fn created(
        &mut self,
        shared: &mut Shared,
        result: RemoteResult<CreatedWebhook>,
    ) -> Vec<RootCmd> {
        let Ok(created) = result else {
            let failed: RemoteResult<()> = result.map(drop);
            return shared.settle(
                Screen::Webhooks,
                &Intent::CreateWebhook,
                &failed,
                String::new,
            );
        };
        let target = created.webhook.target_url.clone();
        self.webhooks.insert(created.webhook);
        self.focus = Pane::Webhooks;
        let mut cmds = self.follow();
        if shared.dialog_for(&Intent::CreateWebhook).is_none() {
            // The dialog was closed before the answer: the secret cannot be shown safely later.
            shared.flash(Screen::Webhooks, Tone::Warn, "Created; its secret was not shown. Delete it and create it again if you need the secret.");
            return cmds;
        }
        let body = vec![
            Line::plain(format!("Created the webhook to {target}.")),
            Line::new(
                "Deliveries are signed with this secret (Standard Webhooks).",
                Tone::Muted,
            ),
        ];
        let detail = Dialog::detail(
            Screen::Webhooks,
            "Webhook created",
            body,
            Some(created.secret),
        );
        cmds.extend(shared.open(detail));
        shared.flash(
            Screen::Webhooks,
            Tone::Ok,
            format!("Created the webhook to {target}."),
        );
        cmds
    }

    /// Home's alert: a webhook the server disabled after failed deliveries.
    pub fn alerts(&self) -> Vec<Alert> {
        let disabled = self
            .webhooks
            .rows()
            .iter()
            .filter(|w| w.disabled_reason.as_deref() == Some("delivery_failures"));
        disabled
            .map(|w| Alert {
                source: Screen::Webhooks,
                text: format!(
                    "Webhook to {} disabled after failed deliveries",
                    w.target_url
                ),
                open: vec![RootAction::Show(Screen::Webhooks.id())],
            })
            .collect()
    }
}

/// The parts of a list `s` and `f` use, whatever its rows.
trait Sortable {
    fn cycle_sort(&mut self);
    fn set_filter(&mut self, filter: &str);
}

impl<R: Row> Sortable for List<R> {
    fn cycle_sort(&mut self) {
        List::cycle_sort(self);
    }
    fn set_filter(&mut self, filter: &str) {
        List::set_filter(self, filter);
    }
}

pub fn update(state: &mut State, shared: &mut Shared, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Loaded {
            request,
            more,
            result,
        } if state.load.accept(request) => state.loaded(more, result),
        Msg::Deliveries {
            request,
            webhook,
            more,
            result,
        } if state.deliveries_load.accept(request) => {
            state.deliveries_loaded(webhook, more, result)
        }
        Msg::Loaded { .. } | Msg::Deliveries { .. } => Vec::new(),
        Msg::Created(result) => state.created(shared, result),
        Msg::Updated { id, result } => {
            let cmds = shared.settle(Screen::Webhooks, &Intent::EditWebhook(id), &result, || {
                "Saved the webhook.".to_owned()
            });
            if let Ok(webhook) = result {
                state.webhooks.update(&id.to_string(), webhook);
            }
            cmds
        }
        Msg::Deleted { id, result } => {
            let cmds = shared.settle(
                Screen::Webhooks,
                &Intent::DeleteWebhook(id),
                &result,
                || "Deleted the webhook.".to_owned(),
            );
            if result.is_ok() {
                state.webhooks.remove(&id.to_string());
                let mut cmds = cmds;
                cmds.extend(state.follow());
                return cmds;
            }
            cmds
        }
        Msg::Replayed { id, from, result } => {
            shared.settle(Screen::Webhooks, &Intent::Replay(id, from), &result, || {
                "Replay queued: deliveries arrive shortly.".to_owned()
            })
        }
    }
}

impl Panel for State {
    fn shown(&mut self, _shared: &mut Shared) -> Vec<RootCmd> {
        self.poll.restart();
        self.load(false)
    }

    fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd> {
        match action {
            RootAction::Admin(action) => self.on_admin(shared, action),
            other => self.list_action(other),
        }
    }

    fn submit(&mut self, shared: &mut Shared, intent: Intent, values: Vec<String>) -> Vec<RootCmd> {
        match intent {
            Intent::CreateWebhook | Intent::EditWebhook(_) => {
                Self::submit_form(shared, &intent, &values)
            }
            Intent::DeleteWebhook(id) => vec![cmd(Cmd::Delete(id))],
            Intent::Replay(id, from) => vec![cmd(Cmd::Replay { id, from })],
            Intent::Filter(_) => {
                let filter = values.into_iter().next().unwrap_or_default();
                self.focused_list().set_filter(&filter);
                let mut cmds = shared.close();
                cmds.extend(self.follow());
                cmds
            }
            _ => Vec::new(),
        }
    }

    fn resumed(&mut self) -> Vec<RootCmd> {
        match self.poll.resume() {
            Some(_) => self.load_deliveries(false),
            None => Vec::new(),
        }
    }

    fn poll(&mut self, generation: u64) -> Vec<RootCmd> {
        if self.poll.due(generation) {
            self.load_deliveries(false)
        } else {
            Vec::new()
        }
    }

    fn interrupted(&mut self) {
        self.load.interrupted();
        self.deliveries_load.interrupted();
    }

    fn forget(&mut self) {
        let mut fresh = Self::default();
        fresh.load.request = self.load.request + 1;
        fresh.deliveries_load.request = self.deliveries_load.request + 1;
        fresh.poll.generation = self.poll.generation + 1;
        *self = fresh;
    }

    fn view(&self, shared: &Shared) -> Node {
        let mut out = Lines::new(Screen::Webhooks.key_base());
        let refresh = if self.poll.stopped {
            "deliveries refresh stopped (r retries)".to_owned()
        } else if self.poll.paused {
            "deliveries paused: older pages loaded (r refreshes)".to_owned()
        } else {
            format!("deliveries refresh every {} s", INTERVAL.as_secs())
        };
        let detail = format!(
            "{} subscriptions · {refresh} · Tab switches tables",
            self.webhooks.rows().len(),
        );
        top(&mut out, shared, Screen::Webhooks, &detail, &self.load);
        title(&mut out, "Subscriptions", self.focus == Pane::Webhooks);
        out.node(|key| self.webhooks.view(key, 4, self.focus == Pane::Webhooks));
        out.text(self.webhooks.status(), Tone::Muted);
        let target = self.selected().map_or_else(String::new, |w| {
            format!(" to {}", fmt::clip(&w.target_url, 40))
        });
        title(
            &mut out,
            &format!("Deliveries{target}, newest first"),
            self.focus == Pane::Deliveries,
        );
        out.node(|key| self.deliveries.view(key, 6, self.focus == Pane::Deliveries));
        let status = if self.deliveries.is_empty() && self.deliveries_load.loaded {
            "No deliveries yet.".to_owned()
        } else {
            self.deliveries.status()
        };
        out.text(status, Tone::Muted);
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
                result: remote.list_webhooks(page).await,
            }
        }
        Cmd::Deliveries {
            request,
            webhook,
            page,
        } => {
            let more = page.is_some();
            Msg::Deliveries {
                request,
                webhook,
                more,
                result: remote.deliveries(webhook, page).await,
            }
        }
        Cmd::Create(form) => Msg::Created(remote.create_webhook(form).await),
        Cmd::Update { id, form } => Msg::Updated {
            id,
            result: remote.update_webhook(id, form).await,
        },
        Cmd::Delete(id) => Msg::Deleted {
            id,
            result: remote.delete_webhook(id).await,
        },
        Cmd::Replay { id, from } => {
            let result = remote.replay_webhook(id, from.clone()).await;
            Msg::Replayed { id, from, result }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_and_kinds_are_checked_before_sending() {
        assert!(check_url("https://hooks.example.com/x").is_ok());
        assert!(check_url("http://hooks.example.com").is_err());
        assert!(check_url("https://").is_err());
        assert_eq!(
            kinds("file.created, file.deleted  x"),
            ["file.created", "file.deleted", "x"]
        );
        assert_eq!(kinds(" , "), Vec::<String>::new());
    }
}
