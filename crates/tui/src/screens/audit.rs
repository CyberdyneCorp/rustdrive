//! The admin audit-verify modal: opening it runs server-side verification of the audit log's
//! hash chain and checkpoints and shows the result, naming the first bad sequence number on
//! failure. The palette and the root offer it only with `drive.admin.audit` (decision
//! D-4c.7 C8); the server enforces it, and its refusal is shown here like any other error.

use termite::Node;

use crate::cmd::Cmd as RootCmd;
use crate::keys::Action;
use crate::msg::Msg as RootMsg;
use crate::remote::{AuditReport, Remote, RemoteError};
use crate::screens::ScreenId;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    pub running: bool,
    /// The latest run's report.
    pub report: Option<AuditReport>,
    /// The latest run's failure.
    pub error: Option<RemoteError>,
    /// The latest run; replies to earlier ones are stale.
    pub request: u64,
}

impl State {
    /// Clears the modal for a new session. The request counter moves on, so a reply to the
    /// old session's run never matches a run of the next one.
    pub fn forget(&mut self) {
        *self = Self {
            request: self.request + 1,
            ..Self::default()
        };
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Action(Action),
    /// The root has shown a failure of this screen.
    Failed(RemoteError),
    /// Sent by the root when the modal opens: verify now.
    Open,
    /// The answer to `request`, applied only if it is still the latest one.
    Reply {
        request: u64,
        result: Result<AuditReport, RemoteError>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Verify { request: u64 },
}

pub fn update(state: &mut State, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Open => {
            *state = State {
                running: true,
                request: state.request + 1,
                ..State::default()
            };
            vec![RootCmd::Audit(Cmd::Verify {
                request: state.request,
            })]
        }
        Msg::Failed(error) => {
            state.running = false;
            state.error = Some(error);
            Vec::new()
        }
        Msg::Reply { request, result } if request == state.request => match result {
            Ok(report) => {
                state.running = false;
                state.report = Some(report);
                Vec::new()
            }
            // The root shows it and hands it back as `Msg::Failed`.
            Err(error) => vec![RootCmd::Fail {
                screen: ScreenId::Audit,
                error,
            }],
        },
        Msg::Reply { .. } | Msg::Action(_) => Vec::new(),
    }
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> RootMsg {
    let Cmd::Verify { request } = cmd;
    let result = remote.verify_audit().await;
    RootMsg::Audit(Msg::Reply { request, result })
}

pub fn view(state: &State) -> Node {
    let base = ScreenId::Audit.key_base();
    let lines = lines(state);
    let failed = state.error.is_some() || state.report.as_ref().is_some_and(|r| !r.ok);
    let rows = (0..)
        .zip(lines)
        .map(|(index, text)| {
            let node = Node::label(base + 1 + index, text);
            if index == 0 && failed {
                node.class("error")
            } else {
                node
            }
        })
        .collect();
    Node::column(base, rows)
}

/// The modal's text: the verdict first, then what was checked.
fn lines(state: &State) -> Vec<String> {
    if state.running {
        return vec!["Verifying the audit log...".to_owned()];
    }
    if let Some(error) = &state.error {
        return vec![format!("Verification did not run: {error}")];
    }
    let Some(report) = &state.report else {
        return Vec::new();
    };
    let verdict = match (report.ok, report.first_failed_seq) {
        (true, _) => "The audit log verified.".to_owned(),
        (false, Some(seq)) => format!("Verification FAILED at sequence {seq}."),
        (false, None) => "Verification FAILED.".to_owned(),
    };
    let mut lines = vec![verdict];
    if let Some(reason) = report.reason.as_deref().filter(|_| !report.ok) {
        lines.push(format!("Reason: {reason}"));
    }
    lines.push(format!(
        "Checked {} entries and {} checkpoints{}.",
        report.entries_checked,
        report.checkpoints_checked,
        report
            .checked_through
            .map_or_else(String::new, |seq| format!(", through sequence {seq}"))
    ));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opened() -> State {
        let mut state = State::default();
        update(&mut state, Msg::Open);
        state
    }

    #[test]
    fn opening_runs_verification() {
        let mut state = State::default();
        let cmds = update(&mut state, Msg::Open);
        assert_eq!(cmds, [RootCmd::Audit(Cmd::Verify { request: 1 })]);
        assert_eq!(lines(&state), ["Verifying the audit log..."]);
    }

    #[test]
    fn a_failure_names_the_first_bad_sequence() {
        let mut state = opened();
        let report = AuditReport {
            ok: false,
            entries_checked: 41,
            checkpoints_checked: 2,
            checked_through: Some(41),
            first_failed_seq: Some(42),
            reason: Some("hash mismatch".into()),
        };
        update(
            &mut state,
            Msg::Reply {
                request: 1,
                result: Ok(report),
            },
        );
        assert_eq!(
            lines(&state),
            [
                "Verification FAILED at sequence 42.",
                "Reason: hash mismatch",
                "Checked 41 entries and 2 checkpoints, through sequence 41.",
            ]
        );
    }

    #[test]
    fn a_pass_says_so() {
        let mut state = opened();
        let report = AuditReport {
            ok: true,
            entries_checked: 3,
            ..AuditReport::default()
        };
        update(
            &mut state,
            Msg::Reply {
                request: 1,
                result: Ok(report),
            },
        );
        assert_eq!(
            lines(&state),
            [
                "The audit log verified.",
                "Checked 3 entries and 0 checkpoints."
            ]
        );
    }

    #[test]
    fn a_refusal_goes_to_the_root_and_is_shown_in_the_modal() {
        let mut state = opened();
        let forbidden = RemoteError::Forbidden {
            message: "admins only".into(),
        };
        let cmds = update(
            &mut state,
            Msg::Reply {
                request: 1,
                result: Err(forbidden.clone()),
            },
        );
        assert_eq!(
            cmds,
            [RootCmd::Fail {
                screen: ScreenId::Audit,
                error: forbidden.clone(),
            }]
        );
        update(&mut state, Msg::Failed(forbidden));
        assert_eq!(
            lines(&state),
            ["Verification did not run: permission denied: admins only"]
        );
    }

    #[test]
    fn a_reply_to_an_earlier_run_is_dropped() {
        let mut state = opened();
        update(&mut state, Msg::Open);
        update(
            &mut state,
            Msg::Reply {
                request: 1,
                result: Ok(AuditReport::default()),
            },
        );
        assert!(state.running);
        assert_eq!(state.report, None);
    }
}
