//! The policies half: every scope with a policy, what applies there and where it comes from.
//! `e` changes the selected policy and `a` a folder's by its ID; both show a preview first, and
//! nothing is saved before it is confirmed. `x` cancels a change that waits for its time.

use super::super::kit::dialog::{Dialog, Field, Intent, Line};
use super::super::kit::fmt;
use super::super::kit::list::{Cell, Column, Row, column};
use super::super::kit::load::Load;
use super::super::kit::paged::{Handled, Paged};
use super::super::kit::style::{self, Lines, Tone, span};
use super::super::kit::{Shared, failure};
use super::super::{Action, Screen};
use super::{Cmd as RetentionCmd, cmd, refuse};
use crate::cmd::Cmd as RootCmd;
use crate::keys::Action as RootAction;
use crate::remote::admin::types::{
    Applied, Due, Page, Policy, PolicyChange, PolicyOutcome, PolicyPreview, PolicyScope, Rules,
    Source, TrashPeriod, Waiting,
};
use crate::remote::{Remote, RemoteError, RemoteResult};

const COLUMNS: &[Column] = &[
    column("Policy of", 36),
    column("Trash", 9),
    column("Versions", 8),
    column("Kept for", 10),
    column("Changes on", 11),
];

/// Rows of the table; the selected policy's rules are below it.
const HEIGHT: usize = 6;

const NOT_SET: &str = "not set";
const TRASH: &str = "Trash period";
const KEEP_LAST: &str = "Newest versions kept";
const KEEP_DAYS: &str = "Days a version is kept";

fn period(period: TrashPeriod) -> String {
    match period {
        TrashPeriod::Days(days) => days_text(days),
        TrashPeriod::Forever => "forever".to_owned(),
    }
}

fn days_text(days: u32) -> String {
    match days {
        1 => "1 day".to_owned(),
        days => format!("{days} days"),
    }
}

/// A policy's rules as text, in the order every list here uses.
fn texts(rules: Rules) -> [Option<String>; 3] {
    [
        rules.trash.map(period),
        rules.keep_last.map(|count| count.to_string()),
        rules.keep_days.map(days_text),
    ]
}

/// What applies, as text, with its source.
fn applied(policy: &Policy) -> [Option<(String, Source)>; 3] {
    let effective = policy.effective;
    let number = |rule: Option<Applied<u32>>, text: fn(u32) -> String| {
        rule.map(|rule| (text(rule.value), rule.source))
    };
    [
        Some((period(effective.trash.value), effective.trash.source)),
        number(effective.keep_last, |count| count.to_string()),
        number(effective.keep_days, days_text),
    ]
}

impl Row for Policy {
    /// The values that apply; those that come from elsewhere are muted.
    fn cells(&self) -> Vec<Cell> {
        let name = match self.scope {
            PolicyScope::Organization => "The whole organization".to_owned(),
            PolicyScope::Folder(id) => id.to_string(),
        };
        let effective = self.effective;
        let trash = match effective.trash.value {
            TrashPeriod::Days(days) => days,
            TrashPeriod::Forever => u32::MAX,
        };
        let numbers = [
            Some(trash),
            effective.keep_last.map(|rule| rule.value),
            effective.keep_days.map(|rule| rule.value),
        ];
        let mut cells = vec![Cell::toned(name, Tone::Strong)];
        for (value, number) in applied(self).into_iter().zip(numbers) {
            let Some((text, source)) = value else {
                cells.push(Cell::muted(NOT_SET));
                continue;
            };
            let here = source == Source::Policy(self.scope);
            cells.push(Cell {
                tone: if here { Tone::Plain } else { Tone::Muted },
                ..Cell::number(text, number.unwrap_or_default())
            });
        }
        cells.push(match &self.waiting {
            Some(change) => Cell::toned(fmt::stamp(change.effective_at), Tone::Warn),
            None => Cell::muted("—"),
        });
        cells
    }

    fn id(&self) -> String {
        self.scope.to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub table: Paged<Policy>,
    /// The last look-up or preview asked for; an answer to an older one is dropped.
    asked: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            table: Paged::new(COLUMNS),
            asked: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Loaded {
        request: u64,
        result: RemoteResult<Vec<Policy>>,
    },
    Found {
        asked: u64,
        result: RemoteResult<Box<Policy>>,
    },
    Previewed {
        asked: u64,
        scope: PolicyScope,
        rules: Rules,
        again: bool,
        result: RemoteResult<Box<PolicyPreview>>,
    },
    Put {
        change: PolicyChange,
        result: RemoteResult<PolicyOutcome>,
    },
    Cancelled {
        scope: PolicyScope,
        result: RemoteResult<()>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load {
        request: u64,
    },
    Find {
        asked: u64,
        scope: PolicyScope,
    },
    Preview {
        asked: u64,
        scope: PolicyScope,
        rules: Rules,
        /// The last preview was no longer valid when it was confirmed.
        again: bool,
    },
    Put(PolicyChange),
    Cancel(PolicyScope),
}

fn send(policies: Cmd) -> Vec<RootCmd> {
    vec![cmd(RetentionCmd::Policies(policies))]
}

fn utc(at: time::OffsetDateTime) -> String {
    format!("{} UTC", fmt::when(at))
}

impl State {
    pub fn load(&mut self) -> Vec<RootCmd> {
        let request = self.table.load.restart();
        request.map_or_else(Vec::new, |request| send(Cmd::Load { request }))
    }

    pub fn interrupted(&mut self) {
        self.table.load.interrupted();
    }

    pub fn forget(&mut self) {
        self.table.forget();
        self.asked += 1;
    }

    pub fn heading(&self) -> (&'static str, &Load) {
        let keys = "e changes a policy, a sets a folder's, x cancels a waiting change";
        (keys, &self.table.load)
    }

    pub fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd> {
        // The whole list is one answer, so there is never a next page.
        if let Handled::Yes(cmds) = self.table.on_action(shared, Screen::Retention, &action) {
            return cmds;
        }
        match action {
            RootAction::Admin(Action::Edit) => match self.table.list.selected() {
                Some(policy) => edit(shared, policy.clone()),
                None => Vec::new(),
            },
            RootAction::Admin(Action::Add) => find(shared),
            RootAction::Admin(Action::Remove) => self.cancel(shared),
            _ => Vec::new(),
        }
    }

    pub fn submit(
        &mut self,
        shared: &mut Shared,
        intent: Intent,
        values: &[String],
    ) -> Vec<RootCmd> {
        match intent {
            Intent::Filter(_) => self.table.filtered(shared, values),
            Intent::FindPolicy => {
                let id = values.first().map_or("", String::as_str);
                match id.parse() {
                    Ok(id) => {
                        let scope = PolicyScope::Folder(id);
                        let asked = self.ask();
                        send(Cmd::Find { asked, scope })
                    }
                    Err(_) => refuse(shared, 0, "This is not an ID."),
                }
            }
            Intent::EditPolicy(policy) => match parse(values) {
                Err((field, problem)) => refuse(shared, field, problem),
                Ok(rules) if rules == policy.rules && policy.waiting.is_none() => {
                    refuse(shared, 0, "These are the rules in force. Change one first.")
                }
                Ok(rules) => self.preview(policy.scope, rules, false),
            },
            Intent::SetPolicy(change) => send(Cmd::Put(*change)),
            Intent::CancelPolicyChange(scope) => send(Cmd::Cancel(scope)),
            _ => Vec::new(),
        }
    }

    fn ask(&mut self) -> u64 {
        self.asked += 1;
        self.asked
    }

    fn preview(&mut self, scope: PolicyScope, rules: Rules, again: bool) -> Vec<RootCmd> {
        let asked = self.ask();
        send(Cmd::Preview {
            asked,
            scope,
            rules,
            again,
        })
    }

    fn cancel(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let selected = self.table.list.selected();
        let Some((policy, change)) = selected.and_then(|p| Some((p, p.waiting.as_ref()?))) else {
            shared.flash(Screen::Retention, Tone::Warn, "No change waits here.");
            return Vec::new();
        };
        let body = vec![
            Line::plain(format!("Cancel the waiting change of {}?", policy.scope)),
            Line::plain(format!(
                "It would take effect on {}.",
                utc(change.effective_at)
            )),
            Line::new("The rules in force stay.", Tone::Muted),
        ];
        shared.open(Dialog::confirm(
            Screen::Retention,
            "Cancel a waiting change",
            Intent::CancelPolicyChange(policy.scope),
            body,
        ))
    }

    fn loaded(&mut self, request: u64, result: RemoteResult<Vec<Policy>>) -> Vec<RootCmd> {
        if self.table.superseded(request) {
            return self.load();
        }
        let page = result.map(Page::last);
        self.table.loaded(Screen::Retention, request, false, page)
    }

    /// The folder's policy was read: its rules open in the form.
    fn found(
        &self,
        shared: &mut Shared,
        asked: u64,
        result: RemoteResult<Box<Policy>>,
    ) -> Vec<RootCmd> {
        let waits = asked == self.asked && awaits(shared, |i| *i == Intent::FindPolicy);
        match result {
            Ok(policy) if waits => edit(shared, *policy),
            Ok(_) => Vec::new(),
            Err(RemoteError::NotFound) if waits => {
                refuse(shared, 0, "The organization has no folder with this ID.")
            }
            Err(error) => refused(shared, waits, error),
        }
    }

    fn previewed(
        &self,
        shared: &mut Shared,
        asked: u64,
        (scope, rules, again): (PolicyScope, Rules, bool),
        result: RemoteResult<Box<PolicyPreview>>,
    ) -> Vec<RootCmd> {
        let waits = asked == self.asked
            && awaits(shared, |intent| match intent {
                Intent::EditPolicy(policy) => policy.scope == scope,
                Intent::SetPolicy(change) => change.scope == scope,
                _ => false,
            });
        match result {
            Ok(preview) if waits => {
                let body = preview_lines(rules, &preview, again);
                let change = PolicyChange {
                    scope,
                    rules,
                    token: preview.token,
                };
                shared.open(Dialog::confirm(
                    Screen::Retention,
                    "Preview of the change",
                    Intent::SetPolicy(Box::new(change)),
                    body,
                ))
            }
            // The form was closed meanwhile.
            Ok(_) => Vec::new(),
            Err(error) => refused(shared, waits, error),
        }
    }

    fn put(
        &mut self,
        shared: &mut Shared,
        change: PolicyChange,
        result: RemoteResult<PolicyOutcome>,
    ) -> Vec<RootCmd> {
        let PolicyChange { scope, rules, .. } = change;
        let intent = Intent::SetPolicy(Box::new(change));
        let stored = match result {
            Ok(PolicyOutcome::Stored(policy)) => Ok(policy),
            Ok(PolicyOutcome::PreviewAgain) if shared.dialog_for(&intent).is_some() => {
                return self.preview(scope, rules, true);
            }
            Ok(PolicyOutcome::PreviewAgain) => {
                let text = "Nothing was saved: the preview was no longer valid. Change it again.";
                shared.flash(Screen::Retention, Tone::Warn, text);
                return Vec::new();
            }
            Err(error) => Err(error),
        };
        let mut cmds = shared.settle(Screen::Retention, &intent, &stored, || {
            let waiting = stored.as_ref().ok().and_then(|p| p.waiting.as_ref());
            match waiting {
                Some(Waiting { effective_at, .. }) => {
                    format!("Saved. It takes effect on {}.", utc(*effective_at))
                }
                None => "Saved. It applies now.".to_owned(),
            }
        });
        if stored.is_ok() {
            // Folders inherit from this scope, so their values may have changed too.
            cmds.extend(self.load());
        }
        cmds
    }

    fn cancelled(
        &mut self,
        shared: &mut Shared,
        scope: PolicyScope,
        result: &RemoteResult<()>,
    ) -> Vec<RootCmd> {
        let intent = Intent::CancelPolicyChange(scope);
        if *result == Err(RemoteError::NotFound) {
            let mut cmds = match shared.dialog_for(&intent) {
                Some(_) => shared.close(),
                None => Vec::new(),
            };
            let text = "No change waits here any more: it took effect or was cancelled.";
            shared.flash(Screen::Retention, Tone::Warn, text);
            cmds.extend(self.load());
            return cmds;
        }
        let mut cmds = shared.settle(Screen::Retention, &intent, result, || {
            "Cancelled the waiting change. The rules in force stay.".to_owned()
        });
        if result.is_ok() {
            cmds.extend(self.load());
        }
        cmds
    }

    pub fn view(&self, out: &mut Lines) {
        self.table.view(out, HEIGHT, "No policies.");
        out.blank();
        if let Some(policy) = self.table.list.selected() {
            details(out, policy);
        }
    }
}

/// Whether the open dialog waits for an answer and does what `does` accepts.
fn awaits(shared: &Shared, does: impl Fn(&Intent) -> bool) -> bool {
    let dialog = shared.dialog.as_ref();
    dialog.is_some_and(|d| d.busy && does(&d.intent))
}

/// A failed look-up or preview: the form stays open with the reason, if it still waits.
fn refused(shared: &mut Shared, waits: bool, error: RemoteError) -> Vec<RootCmd> {
    if let Some(dialog) = shared.dialog.as_mut().filter(|_| waits) {
        dialog.refused(error.to_string());
    }
    failure(Screen::Retention, error)
}

/// Asks for the folder whose policy to change.
fn find(shared: &mut Shared) -> Vec<RootCmd> {
    let id = Field::text("Folder ID", "").hint("for a drive: the ID of its root folder");
    let dialog = Dialog::form(
        Screen::Retention,
        "Set a folder's policy",
        Intent::FindPolicy,
        vec![id],
    );
    shared.open(dialog.with_body(vec![Line::plain(
        "A folder's policy also applies to everything below it.",
    )]))
}

/// The form with all three rules of `policy`.
fn edit(shared: &mut Shared, policy: Policy) -> Vec<RootCmd> {
    let rules = policy.rules;
    let number = |value: Option<u32>| value.map(|n| n.to_string()).unwrap_or_default();
    let trash = match rules.trash {
        Some(TrashPeriod::Days(days)) => days.to_string(),
        Some(TrashPeriod::Forever) => "forever".to_owned(),
        None => String::new(),
    };
    let fields = vec![
        Field::text(TRASH, trash).hint("1 to 3650 days, or forever"),
        Field::text(KEEP_LAST, number(rules.keep_last)).hint("1 or more, the current one included"),
        Field::text(KEEP_DAYS, number(rules.keep_days))
            .hint("1 to 36500 days after it stopped being current"),
    ];
    let mut body = vec![
        Line::plain(format!("The policy of {}.", policy.scope)),
        Line::new(
            "A rule left empty is not set here: the next policy above applies.",
            Tone::Muted,
        ),
        Line::new("Enter shows a preview. Nothing is saved yet.", Tone::Muted),
    ];
    if let Some(change) = &policy.waiting {
        let at = utc(change.effective_at);
        let text = format!("A change waits until {at}. A new one replaces it.");
        body.push(Line::new(text, Tone::Warn));
    }
    let intent = Intent::EditPolicy(Box::new(policy));
    let dialog = Dialog::form(Screen::Retention, "Change a policy", intent, fields);
    shared.open(dialog.with_body(body))
}

/// The form's three rules, or the field that is wrong and why. Empty is not set.
fn parse(values: &[String]) -> Result<Rules, (usize, &'static str)> {
    let value = |index: usize| values.get(index).map_or("", String::as_str);
    let number = |index: usize, max: u32, problem: &'static str| match value(index) {
        "" => Ok(None),
        text => match text.parse::<u32>() {
            Ok(number) if (1..=max).contains(&number) => Ok(Some(number)),
            _ => Err((index, problem)),
        },
    };
    let trash = if value(0).eq_ignore_ascii_case("forever") {
        Some(TrashPeriod::Forever)
    } else {
        number(0, 3650, "1 to 3650 days, or forever.")?.map(TrashPeriod::Days)
    };
    Ok(Rules {
        trash,
        keep_last: number(1, u32::MAX, "A whole number, 1 or more.")?,
        keep_days: number(2, 36_500, "1 to 36500 days.")?,
    })
}

/// What the change does, for the person who confirms it.
fn preview_lines(rules: Rules, preview: &PolicyPreview, again: bool) -> Vec<Line> {
    let mut lines = Vec::new();
    if again {
        lines.push(Line::new(
            "The last preview was no longer valid. Nothing was saved. This is a new one.",
            Tone::Warn,
        ));
    }
    lines.push(Line::plain(format!(
        "The policy of {}.",
        preview.current.scope
    )));
    let names = [TRASH, KEEP_LAST, KEEP_DAYS];
    let before = texts(preview.current.rules);
    for ((name, before), after) in names.into_iter().zip(before).zip(texts(rules)) {
        let shown = |text: Option<String>| text.unwrap_or_else(|| NOT_SET.to_owned());
        lines.push(if before == after {
            Line::new(format!("  {name:<24}{}", shown(after)), Tone::Muted)
        } else {
            let text = format!("  {name:<24}{} → {}", shown(before), shown(after));
            Line::new(text, Tone::Strong)
        });
    }
    if preview.shortens {
        lines.extend(shortening(preview));
    } else {
        lines.push(Line::new(
            "Nothing is deleted sooner. The change applies at once.",
            Tone::Ok,
        ));
    }
    lines
}

fn shortening(preview: &PolicyPreview) -> Vec<Line> {
    let Due {
        trashed_items,
        trashed_bytes,
        versions,
        version_bytes,
    } = preview.due;
    let counted = |what: &str, count: u64, bytes: u64| {
        let text = format!("  {what:<24}{count} ({})", fmt::size(bytes));
        Line::new(text, Tone::Warn)
    };
    let mut lines = vec![
        Line::new(
            "This change can delete content sooner. Due now by the new rules:",
            Tone::Bad,
        ),
        counted("Trashed items", trashed_items, trashed_bytes),
        counted("Old versions", versions, version_bytes),
        Line::new(
            "This is an upper bound: it also counts content the organization must keep.",
            Tone::Muted,
        ),
        Line::plain(format!(
            "It takes effect on {}. Until then the rules in force apply",
            utc(preview.effective_at)
        )),
        Line::plain("and you can cancel the change."),
    ];
    if let Some(at) = preview.expires_at {
        let text = format!("Confirm this preview before {}.", utc(at));
        lines.push(Line::new(text, Tone::Muted));
    }
    lines
}

/// The selected policy rule by rule: set here, what applies, from where, and what waits.
fn details(out: &mut Lines, policy: &Policy) {
    let waiting = policy.waiting.as_ref();
    let next = waiting.map(|change| texts(change.rules));
    let heads = [
        "Set here",
        "Applies",
        if next.is_some() { "Waiting" } else { "" },
    ];
    let mut head = vec![span(format!("{:<24}", "Rule"), Tone::Strong)];
    head.extend(heads.map(|title| span(format!("{title:<12}"), Tone::Strong)));
    head.push(span("From", Tone::Strong));
    out.spans(head);
    let names = [TRASH, KEEP_LAST, KEEP_DAYS];
    let rows = names
        .into_iter()
        .zip(texts(policy.rules))
        .zip(applied(policy));
    for (index, ((name, here), applied)) in rows.enumerate() {
        let next = next.as_ref().map(|texts| cell(texts[index].as_deref()));
        let (value, source) = applied.unzip();
        out.spans(vec![
            span(format!("{name:<24}"), Tone::Plain),
            span(cell(here.as_deref()), Tone::Muted),
            span(cell(value.as_deref()), Tone::Strong),
            span(next.unwrap_or_else(|| " ".repeat(12)), Tone::Warn),
            span(source_text(source, policy.scope), Tone::Muted),
        ]);
    }
    if let Some(Waiting {
        effective_at, by, ..
    }) = waiting
    {
        let text = format!("A change by {by} waits until {}.", utc(*effective_at));
        out.text(style::badge(&text, Tone::Warn), Tone::Warn);
    } else if policy.effective.keep_last.is_none() && policy.effective.keep_days.is_none() {
        out.text("No version is deleted automatically.", Tone::Muted);
    }
}

fn cell(text: Option<&str>) -> String {
    format!("{:<12}", text.unwrap_or(NOT_SET))
}

/// Where a value comes from, cut to what is left of the line.
fn source_text(source: Option<Source>, here: PolicyScope) -> String {
    const BEFORE: u16 = 24 + 3 * 12;
    let text = match source {
        None => "—".to_owned(),
        Some(Source::Installation) => "the installation".to_owned(),
        Some(Source::Policy(scope)) if scope == here => "this policy".to_owned(),
        Some(Source::Policy(PolicyScope::Organization)) => "the organization".to_owned(),
        Some(Source::Policy(scope)) => scope.to_string(),
    };
    let room = style::width().map_or(usize::MAX, |width| {
        usize::from(width.saturating_sub(BEFORE))
    });
    fmt::clip(&text, room)
}

pub fn update(state: &mut State, shared: &mut Shared, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Loaded { request, result } => state.loaded(request, result),
        Msg::Found { asked, result } => state.found(shared, asked, result),
        Msg::Previewed {
            asked,
            scope,
            rules,
            again,
            result,
        } => state.previewed(shared, asked, (scope, rules, again), result),
        Msg::Put { change, result } => state.put(shared, change, result),
        Msg::Cancelled { scope, result } => state.cancelled(shared, scope, &result),
    }
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Msg {
    match cmd {
        Cmd::Load { request } => Msg::Loaded {
            request,
            result: remote.list_policies().await,
        },
        Cmd::Find { asked, scope } => Msg::Found {
            asked,
            result: remote.policy(scope).await.map(Box::new),
        },
        Cmd::Preview {
            asked,
            scope,
            rules,
            again,
        } => Msg::Previewed {
            asked,
            scope,
            rules,
            again,
            result: remote.preview_policy(scope, rules).await.map(Box::new),
        },
        Cmd::Put(change) => Msg::Put {
            result: remote.put_policy(change.clone()).await,
            change,
        },
        Cmd::Cancel(scope) => Msg::Cancelled {
            scope,
            result: remote.cancel_policy_change(scope).await,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(values: [&str; 3]) -> Vec<String> {
        values.map(str::to_owned).to_vec()
    }

    #[test]
    fn the_form_reads_all_three_rules_and_an_empty_one_is_not_set() {
        assert_eq!(parse(&values(["", "", ""])), Ok(Rules::default()));
        let all = Rules {
            trash: Some(TrashPeriod::Forever),
            keep_last: Some(5),
            keep_days: Some(30),
        };
        assert_eq!(parse(&values(["Forever", "5", "30"])), Ok(all));
        let days = parse(&values(["3650", "", "36500"])).map(|rules| rules.trash);
        assert_eq!(days, Ok(Some(TrashPeriod::Days(3650))));
    }

    #[test]
    fn a_value_out_of_bounds_names_its_field() {
        for (form, field) in [
            (["0", "", ""], 0),
            (["3651", "", ""], 0),
            (["never", "", ""], 0),
            (["", "0", ""], 1),
            (["", "-1", ""], 1),
            (["", "", "36501"], 2),
            (["", "", "30 days"], 2),
        ] {
            let refused = parse(&values(form)).map_err(|(field, _)| field);
            assert_eq!(refused, Err(field), "{form:?}");
        }
    }
}
