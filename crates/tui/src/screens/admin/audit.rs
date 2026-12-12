//! Admin → Audit (K9): the audit log by sequence, verification, anchoring and export.
//!
//! - `J` jumps to a sequence; the end of the table loads the next page.
//! - `v` verifies from the start and `V` from the selected entry, with a busy line naming the
//!   chain head being checked (the request is one call, so there is no per-entry progress),
//!   then the verdict: entries and checkpoints checked, the first failed sequence, the anchors.
//! - The anchoring panel shows the setting and the latest anchors, linked to their Arweave
//!   transactions (OSC 8); `A` changes it (the tenant admin role).
//! - `E` exports the log to a new local file the user names (never overwriting one): the only
//!   admin data the console writes to disk.

use std::path::PathBuf;

use termite::Node;

use super::kit::dialog::{Dialog, Field, Intent};
use super::kit::fmt::{self, stamp};
use super::kit::list::{Cell, Column, List, Moved, Row, column};
use super::kit::load::Load;
use super::kit::style::{self, Lines, Tone, badge, span};
use super::kit::{Shared, failure, top};
use super::{Action, Alert, Cmd as AdminCmd, Panel, Screen, needs, screen_key};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key};
use crate::remote::admin::types::{Anchoring, AuditEntry, Exported, Page, Verdict};
use crate::remote::{Remote, RemoteError, RemoteResult};
use crate::screens::ScreenId;

const HERE: &[ScreenId] = &[Screen::Audit.id()];

/// Table rows: the verdict and anchoring panels share the screen.
const ROWS: usize = 8;

/// Where an Arweave transaction is shown.
const ARWEAVE: &str = "https://viewblock.io/arweave/tx/";

pub const BINDINGS: &[Binding] = &[
    screen_key(
        Action::Verify,
        "Verify the whole log",
        &[&[Key::Char('v')]],
        HERE,
        needs::AUDIT,
    ),
    screen_key(
        Action::VerifyFrom,
        "Verify from the selected entry",
        &[&[Key::Char('V')]],
        HERE,
        needs::AUDIT,
    ),
    screen_key(
        Action::Jump,
        "Jump to a sequence",
        &[&[Key::Char('J')]],
        HERE,
        needs::AUDIT,
    ),
    screen_key(
        Action::Export,
        "Export the log to a file",
        &[&[Key::Char('E')]],
        HERE,
        needs::AUDIT,
    ),
    screen_key(
        Action::Anchoring,
        "Change anchoring",
        &[&[Key::Char('A')]],
        HERE,
        needs::ADMIN_ROLE,
    ),
];

const COLUMNS: &[Column] = &[
    column("Seq", 7),
    column("When", 12),
    column("Actor", 10),
    column("Action", 20),
    column("Target", 24),
];

impl Row for AuditEntry {
    fn cells(&self) -> Vec<Cell> {
        vec![
            Cell::number(self.seq.to_string(), self.seq),
            Cell::muted(stamp(self.at)),
            Cell::text(self.actor.clone().unwrap_or_else(|| "system".to_owned())),
            Cell::toned(&self.action, Tone::Strong),
            Cell::muted(self.target.clone().unwrap_or_default()),
        ]
    }

    fn id(&self) -> String {
        self.seq.to_string()
    }
}

/// A verification: running from a sequence, or its verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verification {
    /// `elapsed`: whole seconds since it started, counted by [`Cmd::Tick`].
    Running {
        from: Option<i64>,
        request: u64,
        elapsed: u64,
    },
    Done {
        from: Option<i64>,
        verdict: Verdict,
    },
    Failed {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Export {
    Running(PathBuf),
    Done(Exported),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub list: List<AuditEntry>,
    pub load: Load,
    /// Where the table starts.
    pub from: Option<i64>,
    pub verification: Option<Verification>,
    verifications: u64,
    pub anchoring: Option<Anchoring>,
    pub anchoring_load: Load,
    /// The caller may not see anchoring (it needs the admin role): the panel is left out.
    pub anchoring_hidden: bool,
    pub export: Option<Export>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            list: List::new(COLUMNS),
            load: Load::default(),
            from: None,
            verification: None,
            verifications: 0,
            anchoring: None,
            anchoring_load: Load::default(),
            anchoring_hidden: false,
            export: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Loaded {
        request: u64,
        more: bool,
        result: RemoteResult<Page<AuditEntry>>,
    },
    Verified {
        request: u64,
        from: Option<i64>,
        result: RemoteResult<Verdict>,
    },
    Anchoring {
        request: u64,
        result: RemoteResult<Anchoring>,
    },
    AnchoringSet(RemoteResult<Anchoring>),
    Exported(RemoteResult<Exported>),
    /// A second of verification `request` passed.
    Tick {
        request: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load {
        request: u64,
        from: Option<i64>,
        page: Option<String>,
    },
    Verify {
        request: u64,
        from: Option<i64>,
    },
    Anchoring {
        request: u64,
    },
    SetAnchoring {
        enabled: bool,
        interval: u32,
    },
    Export(PathBuf),
    /// Sleep [`TICK`], then count a second of verification `request` (while it runs, shown or
    /// not; no request is sent).
    Tick {
        request: u64,
    },
}

/// The elapsed-time counter of a running verification ticks this often.
pub const TICK: std::time::Duration = std::time::Duration::from_secs(1);

fn cmd(cmd: Cmd) -> RootCmd {
    RootCmd::Admin(AdminCmd::Audit(cmd))
}

impl State {
    fn load(&mut self, more: bool) -> Vec<RootCmd> {
        let page = if more { self.list.next.clone() } else { None };
        let Some(request) = self.load.begin() else {
            return Vec::new();
        };
        vec![cmd(Cmd::Load {
            request,
            from: self.from,
            page,
        })]
    }

    fn load_anchoring(&mut self) -> Vec<RootCmd> {
        if self.anchoring_hidden {
            return Vec::new();
        }
        let request = self.anchoring_load.begin();
        request
            .map(|request| cmd(Cmd::Anchoring { request }))
            .into_iter()
            .collect()
    }

    fn verify(&mut self, from: Option<i64>) -> Vec<RootCmd> {
        if matches!(self.verification, Some(Verification::Running { .. })) {
            return Vec::new();
        }
        self.verifications += 1;
        let request = self.verifications;
        self.verification = Some(Verification::Running {
            from,
            request,
            elapsed: 0,
        });
        vec![
            cmd(Cmd::Verify { request, from }),
            cmd(Cmd::Tick { request }),
        ]
    }

    /// A second of the running verification passed: count it and wait for the next one. The
    /// chain ends with the verification.
    fn tick(&mut self, request: u64) -> Vec<RootCmd> {
        match &mut self.verification {
            Some(Verification::Running {
                request: running,
                elapsed,
                ..
            }) if *running == request => {
                *elapsed += 1;
                vec![cmd(Cmd::Tick { request })]
            }
            _ => Vec::new(),
        }
    }

    fn anchoring_form(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let (enabled, interval) = self
            .anchoring
            .as_ref()
            .map_or((false, 60), |a| (a.enabled, a.interval_minutes));
        shared.open(Dialog::form(
            Screen::Audit,
            "Audit anchoring",
            Intent::Anchoring,
            vec![
                Field::toggle("Enabled", enabled),
                Field::text("Every (minutes)", interval.to_string())
                    .hint("15 to 10080; each anchor costs an upload"),
            ],
        ))
    }

    fn on_admin(&mut self, shared: &mut Shared, action: Action) -> Vec<RootCmd> {
        match action {
            Action::Reload => {
                let mut cmds = self.load(false);
                cmds.extend(self.load_anchoring());
                cmds
            }
            Action::Sort => {
                self.list.cycle_sort();
                Vec::new()
            }
            Action::Filter => shared.open(Dialog::form(
                Screen::Audit,
                "Filter the loaded entries",
                Intent::Filter(Screen::Audit),
                vec![Field::text("Contains", self.list.filter.clone())],
            )),
            Action::Verify => self.verify(None),
            Action::VerifyFrom => {
                let from = self.list.selected().map(|e| e.seq);
                self.verify(from)
            }
            Action::Jump => shared.open(Dialog::form(
                Screen::Audit,
                "Jump to a sequence",
                Intent::AuditJump,
                vec![Field::text("Sequence", "").hint("the table starts there; empty: the start")],
            )),
            Action::Export => shared.open(Dialog::form(
                Screen::Audit,
                "Export the audit log",
                Intent::AuditExport,
                vec![
                    Field::text("File", "rustdrive-audit.jsonl")
                        .hint("a new file: an existing one is never replaced"),
                ],
            )),
            Action::Anchoring => self.anchoring_form(shared),
            _ => Vec::new(),
        }
    }

    fn loaded(&mut self, more: bool, result: RemoteResult<Page<AuditEntry>>) -> Vec<RootCmd> {
        match result {
            Ok(page) if more => {
                self.list.append(page.rows, page.next);
                self.load.succeeded();
                Vec::new()
            }
            Ok(page) => {
                self.list.replace(page.rows, page.next);
                self.list.cursor = 0;
                self.load.succeeded();
                Vec::new()
            }
            Err(error) => {
                self.load.failed(&error);
                failure(Screen::Audit, error)
            }
        }
    }

    fn verified(
        &mut self,
        request: u64,
        from: Option<i64>,
        result: RemoteResult<Verdict>,
    ) -> Vec<RootCmd> {
        let current = matches!(self.verification, Some(Verification::Running { request: r, .. }) if r == request);
        if !current {
            return Vec::new();
        }
        match result {
            Ok(verdict) => {
                self.verification = Some(Verification::Done { from, verdict });
                Vec::new()
            }
            Err(error) => {
                self.verification = Some(Verification::Failed {
                    message: error.to_string(),
                });
                failure(Screen::Audit, error)
            }
        }
    }

    fn anchoring_loaded(&mut self, result: RemoteResult<Anchoring>) -> Vec<RootCmd> {
        match result {
            Ok(anchoring) => {
                self.anchoring = Some(anchoring);
                self.anchoring_load.succeeded();
                Vec::new()
            }
            // Anchoring needs the admin role, which an auditor may lack: not an error of theirs.
            Err(RemoteError::Forbidden { .. }) => {
                self.anchoring_hidden = true;
                Vec::new()
            }
            Err(error) => {
                self.anchoring_load.failed(&error);
                failure(Screen::Audit, error)
            }
        }
    }

    fn submit_anchoring(shared: &mut Shared, values: &[String]) -> Vec<RootCmd> {
        let enabled = values.first().is_some_and(|v| v == "on");
        match values.get(1).and_then(|v| v.parse::<u32>().ok()) {
            Some(interval) if (15..=10_080).contains(&interval) => {
                vec![cmd(Cmd::SetAnchoring { enabled, interval })]
            }
            _ => {
                if let Some(dialog) = shared.dialog.as_mut() {
                    dialog.busy = false;
                    dialog.field_error(1, "A whole number of minutes from 15 to 10080.");
                }
                Vec::new()
            }
        }
    }

    /// Home's alert: the last verification failed.
    pub fn alerts(&self) -> Vec<Alert> {
        match &self.verification {
            Some(Verification::Done { verdict, .. }) if !verdict.ok => vec![Alert {
                source: Screen::Audit,
                text: match verdict.first_failed_seq {
                    Some(seq) => format!("Audit verification failed at sequence {seq}"),
                    None => "Audit verification failed".to_owned(),
                },
                open: vec![RootAction::Show(Screen::Audit.id())],
            }],
            _ => Vec::new(),
        }
    }
}

fn field_error(shared: &mut Shared, field: usize, message: &str) -> Vec<RootCmd> {
    if let Some(dialog) = shared.dialog.as_mut() {
        dialog.busy = false;
        dialog.field_error(field, message);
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
        Msg::Anchoring { request, result } if state.anchoring_load.accept(request) => {
            state.anchoring_loaded(result)
        }
        Msg::Loaded { .. } | Msg::Anchoring { .. } => Vec::new(),
        Msg::Verified {
            request,
            from,
            result,
        } => state.verified(request, from, result),
        Msg::AnchoringSet(result) => {
            let cmds = shared.settle(Screen::Audit, &Intent::Anchoring, &result, || {
                "Anchoring saved.".to_owned()
            });
            if let Ok(anchoring) = result {
                state.anchoring = Some(anchoring);
            }
            cmds
        }
        Msg::Tick { request } => state.tick(request),
        Msg::Exported(result) => {
            let cmds = shared.settle(Screen::Audit, &Intent::AuditExport, &result, || {
                "Export finished.".to_owned()
            });
            state.export = result.ok().map(Export::Done);
            cmds
        }
    }
}

impl Panel for State {
    fn shown(&mut self, _shared: &mut Shared) -> Vec<RootCmd> {
        let mut cmds = self.load(false);
        cmds.extend(self.load_anchoring());
        cmds
    }

    fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd> {
        match action {
            RootAction::Admin(action) => self.on_admin(shared, action),
            other => match self.list.on_action(other) {
                Moved::LoadMore => self.load(true),
                Moved::Moved | Moved::Ignored => Vec::new(),
            },
        }
    }

    fn submit(&mut self, shared: &mut Shared, intent: Intent, values: Vec<String>) -> Vec<RootCmd> {
        let first = values.first().cloned().unwrap_or_default();
        match intent {
            Intent::Filter(_) => {
                self.list.set_filter(&first);
                shared.close()
            }
            Intent::AuditJump if first.is_empty() => {
                self.from = None;
                let mut cmds = shared.close();
                cmds.extend(self.load(false));
                cmds
            }
            Intent::AuditJump => match first.parse::<i64>() {
                Ok(seq) if seq > 0 => {
                    self.from = Some(seq);
                    let mut cmds = shared.close();
                    cmds.extend(self.load(false));
                    cmds
                }
                _ => field_error(shared, 0, "A sequence number, 1 or more."),
            },
            Intent::AuditExport if first.is_empty() => field_error(shared, 0, "Name the file."),
            Intent::AuditExport => {
                let path = PathBuf::from(first);
                self.export = Some(Export::Running(path.clone()));
                vec![cmd(Cmd::Export(path))]
            }
            Intent::Anchoring => Self::submit_anchoring(shared, &values),
            _ => Vec::new(),
        }
    }

    fn interrupted(&mut self) {
        self.load.interrupted();
        self.anchoring_load.interrupted();
        if let Some(Verification::Running { .. }) = self.verification {
            self.verification = None;
        }
    }

    fn forget(&mut self) {
        let mut fresh = Self::default();
        fresh.load.request = self.load.request + 1;
        fresh.anchoring_load.request = self.anchoring_load.request + 1;
        fresh.verifications = self.verifications + 1;
        *self = fresh;
    }

    fn view(&self, shared: &Shared) -> Node {
        let mut out = Lines::new(Screen::Audit.key_base());
        let from = self.from.map_or_else(
            || "from the start".to_owned(),
            |s| format!("from sequence {s}"),
        );
        top(&mut out, shared, Screen::Audit, &from, &self.load);
        out.node(|key| self.list.view(key, ROWS, true));
        out.text(self.list.status(), Tone::Muted);
        out.blank();
        verification(
            &mut out,
            self.verification.as_ref(),
            self.list.rows().last(),
        );
        export(&mut out, self.export.as_ref());
        if !self.anchoring_hidden {
            anchoring(&mut out, self.anchoring.as_ref());
        }
        out.column()
    }
}

fn label(out: &mut Lines, name: &str, mut spans: Vec<termite::TextSpan>) {
    spans.insert(0, span(format!("{name:<13}"), Tone::Muted));
    out.spans(spans);
}

fn verification(out: &mut Lines, verification: Option<&Verification>, last: Option<&AuditEntry>) {
    let scope = |from: Option<i64>| {
        from.map_or_else(
            || "from the start".to_owned(),
            |s| format!("from sequence {s}"),
        )
    };
    match verification {
        None => label(
            out,
            "Verification",
            vec![span("not run in this session · v verifies", Tone::Muted)],
        ),
        Some(Verification::Running { from, elapsed, .. }) => {
            let head = last.map_or_else(String::new, |e| {
                format!(" up to the chain head at {} or later", e.seq)
            });
            label(
                out,
                "Verification",
                vec![
                    span(format!("◌ verifying {}{head}…", scope(*from)), Tone::Warn),
                    span(format!("  {}", fmt_elapsed(*elapsed)), Tone::Muted),
                ],
            );
        }
        Some(Verification::Failed { message }) => {
            label(
                out,
                "Verification",
                vec![span(
                    badge(&format!("did not run: {message}"), Tone::Bad),
                    Tone::Bad,
                )],
            );
        }
        Some(Verification::Done { from, verdict }) => verdict_lines(out, verdict, &scope(*from)),
    }
}

/// `elapsed` seconds as `0:07` or `12:30`.
fn fmt_elapsed(elapsed: u64) -> String {
    format!("{}:{:02}", elapsed / 60, elapsed % 60)
}

fn verdict_lines(out: &mut Lines, verdict: &Verdict, scope: &str) {
    let headline = match (verdict.ok, verdict.first_failed_seq) {
        (true, _) => span(badge(&format!("verified {scope}"), Tone::Ok), Tone::Ok),
        (false, Some(seq)) => span(
            badge(&format!("FAILED at sequence {seq}"), Tone::Bad),
            Tone::Bad,
        ),
        (false, None) => span(badge("FAILED", Tone::Bad), Tone::Bad),
    };
    let mut spans = vec![headline];
    if let Some(reason) = verdict.reason.as_deref().filter(|_| !verdict.ok) {
        spans.push(span(format!(" — {reason}"), Tone::Bad));
    }
    label(out, "Verification", spans);
    let through = verdict
        .checked_through
        .map_or_else(String::new, |seq| format!(", through sequence {seq}"));
    let detail = format!(
        "{} entries and {} checkpoints checked{through}",
        verdict.entries_checked, verdict.checkpoints_checked
    );
    label(out, "", vec![span(detail, Tone::Muted)]);
    if let Some(anchors) = &verdict.anchors {
        let tone = if anchors.starts_with("ok") {
            Tone::Muted
        } else {
            Tone::Warn
        };
        label(out, "", vec![span(format!("anchors: {anchors}"), tone)]);
    }
}

fn export(out: &mut Lines, export: Option<&Export>) {
    match export {
        None => {}
        Some(Export::Running(path)) => label(
            out,
            "Export",
            vec![span(format!("◌ writing {}…", path.display()), Tone::Warn)],
        ),
        Some(Export::Done(done)) => label(
            out,
            "Export",
            vec![span(
                badge(
                    &format!(
                        "{} entries, {} to {}",
                        done.lines,
                        fmt::size(done.bytes),
                        done.path.display()
                    ),
                    Tone::Ok,
                ),
                Tone::Ok,
            )],
        ),
    }
}

fn anchoring(out: &mut Lines, anchoring: Option<&Anchoring>) {
    let Some(anchoring) = anchoring else {
        return;
    };
    let setting = if anchoring.enabled {
        span(
            badge(
                &format!("on, every {} min", anchoring.interval_minutes),
                Tone::Ok,
            ),
            Tone::Ok,
        )
    } else {
        span(badge("off", Tone::Warn), Tone::Warn)
    };
    label(
        out,
        "Anchoring",
        vec![setting, span("  · A changes it", Tone::Muted)],
    );
    for anchor in anchoring.anchors.iter().take(3) {
        let tone = match anchor.state.as_str() {
            "confirmed" => Tone::Ok,
            "failed" => Tone::Bad,
            _ => Tone::Warn,
        };
        let mut spans = vec![
            span(
                format!("checkpoint {:<6}", anchor.checkpoint_seq),
                Tone::Plain,
            ),
            span(format!("{:<14}", badge(&anchor.state, tone)), tone),
        ];
        if let Some(tx) = &anchor.transaction {
            spans.push(style::link(fmt::clip(tx, 24), &format!("{ARWEAVE}{tx}")));
        }
        label(out, "", spans);
    }
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Msg {
    match cmd {
        Cmd::Load {
            request,
            from,
            page,
        } => {
            let more = page.is_some();
            Msg::Loaded {
                request,
                more,
                result: remote.audit_log(from, page).await,
            }
        }
        Cmd::Verify { request, from } => Msg::Verified {
            request,
            from,
            result: remote.verify_log(from).await,
        },
        Cmd::Anchoring { request } => Msg::Anchoring {
            request,
            result: remote.anchoring().await,
        },
        Cmd::SetAnchoring { enabled, interval } => {
            Msg::AnchoringSet(remote.set_anchoring(enabled, interval).await)
        }
        Cmd::Export(path) => Msg::Exported(remote.export_audit(&path).await),
        Cmd::Tick { request } => {
            tokio::time::sleep(TICK).await;
            Msg::Tick { request }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticks(cmds: &[RootCmd]) -> Vec<u64> {
        cmds.iter()
            .filter_map(|c| match c {
                RootCmd::Admin(AdminCmd::Audit(Cmd::Tick { request })) => Some(*request),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_running_verification_counts_its_seconds_until_it_answers() {
        let (mut state, mut shared) = (State::default(), Shared::default());
        let cmds = state.on_action(&mut shared, RootAction::Admin(Action::Verify));
        let [request] = ticks(&cmds)[..] else {
            panic!("one timer: {cmds:?}")
        };
        for second in 1..=3 {
            let cmds = update(&mut state, &mut shared, Msg::Tick { request });
            assert_eq!(ticks(&cmds), [request], "re-armed");
            assert!(matches!(
                state.verification,
                Some(Verification::Running { elapsed, .. }) if elapsed == second
            ));
        }
        let text = format!("{:?}", state.view(&shared));
        assert!(text.contains("0:03"), "{text}");
        let verdict = Verdict {
            ok: true,
            entries_checked: 3,
            checkpoints_checked: 0,
            checked_through: Some(3),
            first_failed_seq: None,
            reason: None,
            anchors: None,
        };
        let answer = Msg::Verified {
            request,
            from: None,
            result: Ok(verdict),
        };
        update(&mut state, &mut shared, answer);
        let cmds = update(&mut state, &mut shared, Msg::Tick { request });
        assert!(cmds.is_empty(), "the chain ends with the verification");
    }
}
