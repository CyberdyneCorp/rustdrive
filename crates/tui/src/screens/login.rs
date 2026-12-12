//! The sign-in page: the OAuth device flow inside the UI (task 2.2).
//!
//! Without a stored session the TUI opens here and asks for a code at once; `Enter` asks
//! again (after a failure, or for a fresh code). The page shows the verification URL and the
//! user code only: the device code and the tokens stay inside the remote. Once the user
//! approves, `GET /v1/me` names the caller and the root opens the browser
//! ([`RootMsg::SignedIn`]). The same `Identify` command runs at a start with a stored session,
//! to learn the caller's permissions (C8).
//!
//! `Shift+L` (or `rustdrive tui --admin`) signs in asking for the `rustdrive:admin` scope as
//! well, which the Admin and Operator sections need (K8, decision 9 of the design).

use termite::Node;

use crate::cmd::Cmd as RootCmd;
use crate::keys::Action;
use crate::msg::Msg as RootMsg;
use crate::remote::{DeviceCode, Remote, RemoteError};
use crate::screens::ScreenId;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    pub phase: Phase,
    /// The latest sign-in attempt; replies to earlier ones are stale.
    pub attempt: Attempt,
    /// The last failure of one of this screen's commands.
    pub error: Option<RemoteError>,
    /// Sign-ins ask for the `rustdrive:admin` scope too.
    pub admin: bool,
}

/// Numbers sign-in attempts, so a late reply to an abandoned one is recognised.
pub type Attempt = u64;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Phase {
    /// Nothing in progress: `Enter` starts a sign-in.
    #[default]
    Idle,
    /// Asking the server and its issuer for a code.
    Requesting,
    /// Showing the code until the user approves it in a browser.
    Waiting(DeviceCode),
    /// Approved; asking who the caller is.
    Identifying,
}

impl State {
    /// A sign-in was approved and its caller is being looked up: the only time a
    /// [`RootMsg::SignedIn`] may move the login page on.
    pub fn identifying(&self) -> bool {
        self.phase == Phase::Identifying
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Action(Action),
    Failed(RemoteError),
    /// Start a device authorization.
    Start,
    /// Ask who the signed-in caller is (a start with a stored session).
    Identify,
    /// The answer to `attempt`, applied only if it is still the latest one.
    Reply {
        attempt: Attempt,
        reply: Reply,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Code(DeviceCode),
    Approved,
    Failed(RemoteError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    /// Ask for a device code; `admin` asks for the admin scope too.
    Begin { attempt: Attempt, admin: bool },
    /// Wait for the user to approve the code.
    Await { attempt: Attempt },
    /// `GET /v1/me`; answers [`RootMsg::SignedIn`].
    Identify,
}

pub fn update(state: &mut State, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Action(Action::Submit) if !state.busy() => start(state),
        Msg::Action(Action::AdminSignIn) if !state.busy() => {
            state.admin = true;
            start(state)
        }
        Msg::Failed(error) => {
            state.phase = Phase::Idle;
            state.error = Some(error);
            Vec::new()
        }
        Msg::Start => start(state),
        Msg::Identify => vec![RootCmd::Login(Cmd::Identify)],
        Msg::Reply { attempt, reply } if attempt == state.attempt => on_reply(state, reply),
        // Other keys, and replies to an abandoned attempt.
        Msg::Action(_) | Msg::Reply { .. } => Vec::new(),
    }
}

impl State {
    /// Asking for a code or for the caller: `Enter` waits. While a code is shown, `Enter`
    /// asks for a fresh one.
    fn busy(&self) -> bool {
        matches!(self.phase, Phase::Requesting | Phase::Identifying)
    }
}

fn start(state: &mut State) -> Vec<RootCmd> {
    state.attempt += 1;
    state.phase = Phase::Requesting;
    state.error = None;
    vec![RootCmd::Login(Cmd::Begin {
        attempt: state.attempt,
        admin: state.admin,
    })]
}

fn on_reply(state: &mut State, reply: Reply) -> Vec<RootCmd> {
    let attempt = state.attempt;
    match reply {
        Reply::Code(code) => {
            state.phase = Phase::Waiting(code);
            vec![RootCmd::Login(Cmd::Await { attempt })]
        }
        Reply::Approved => {
            state.phase = Phase::Identifying;
            vec![RootCmd::Login(Cmd::Identify)]
        }
        // The root shows it and hands it back as `Msg::Failed`.
        Reply::Failed(error) => vec![RootCmd::Fail {
            screen: ScreenId::Login,
            error,
        }],
    }
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> RootMsg {
    let (attempt, result) = match cmd {
        Cmd::Begin { attempt, admin } => {
            (attempt, remote.start_login(admin).await.map(Reply::Code))
        }
        Cmd::Await { attempt } => (
            attempt,
            remote.finish_login().await.map(|()| Reply::Approved),
        ),
        Cmd::Identify => {
            return match remote.me().await {
                Ok(caller) => RootMsg::SignedIn(caller),
                Err(error) => RootMsg::Failed {
                    screen: ScreenId::Login,
                    error,
                },
            };
        }
    };
    let reply = result.unwrap_or_else(Reply::Failed);
    RootMsg::Login(Msg::Reply { attempt, reply })
}

pub fn view(state: &State) -> Node {
    let base = ScreenId::Login.key_base();
    let lines = lines(state);
    let rows = lines
        .into_iter()
        .enumerate()
        .map(|(index, line)| crate::ui::linkified(base + 1 + index as u64, &line))
        .collect();
    Node::column(base, rows)
}

fn lines(state: &State) -> Vec<String> {
    let title = if state.admin {
        "Sign in to Rustdrive as an admin"
    } else {
        "Sign in to Rustdrive"
    };
    let mut lines = vec![title.to_owned(), String::new()];
    match &state.phase {
        Phase::Idle => {
            if let Some(error) = &state.error {
                lines.push(format!("Sign-in failed: {error}"));
            }
            lines.push("Press Enter to sign in with your browser.".into());
            if !state.admin {
                lines.push("Shift+L signs in as an admin (the rustdrive:admin scope).".into());
            }
        }
        Phase::Requesting => lines.push("Asking the server for a sign-in code...".into()),
        Phase::Waiting(code) => {
            lines.extend(code_lines(code));
            if state.admin {
                lines.push("This sign-in asks for the rustdrive:admin scope.".into());
            } else {
                lines.push("Shift+L asks for an admin sign-in instead.".into());
            }
        }
        Phase::Identifying => lines.push("Signed in. Opening your drive...".into()),
    }
    lines
}

fn code_lines(code: &DeviceCode) -> Vec<String> {
    let mut lines = vec![
        "Open this page in a browser:".to_owned(),
        format!("  {}", code.verification_uri),
        "and enter the code:".to_owned(),
        format!("  {}", code.user_code),
    ];
    if let Some(complete) = &code.verification_uri_complete {
        lines.push(format!("Or open {complete}"));
    }
    let minutes = code.expires_in.as_secs().div_ceil(60);
    lines.push(String::new());
    lines.push(format!(
        "Waiting for approval; the code expires in {minutes} min. Enter asks for a new code."
    ));
    lines
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::time::Duration;

    use super::*;
    use crate::remote::fake::{Call, FAKE_TOKEN, FAKE_USER_CODE, FakeRemote};

    fn code() -> DeviceCode {
        DeviceCode {
            verification_uri: "https://id.example.test/device".into(),
            verification_uri_complete: None,
            user_code: "ABCD-EFGH".into(),
            expires_in: Duration::from_secs(600),
        }
    }

    fn reply(attempt: Attempt, reply: Reply) -> Msg {
        Msg::Reply { attempt, reply }
    }

    #[test]
    fn the_flow_asks_for_a_code_waits_for_approval_then_identifies() {
        let mut state = State::default();
        assert_eq!(
            update(&mut state, Msg::Start),
            [RootCmd::Login(Cmd::Begin {
                attempt: 1,
                admin: false
            })]
        );
        assert_eq!(state.phase, Phase::Requesting);
        assert_eq!(
            update(&mut state, reply(1, Reply::Code(code()))),
            [RootCmd::Login(Cmd::Await { attempt: 1 })]
        );
        assert_eq!(state.phase, Phase::Waiting(code()));
        assert_eq!(
            update(&mut state, reply(1, Reply::Approved)),
            [RootCmd::Login(Cmd::Identify)]
        );
        assert!(state.identifying());
    }

    #[test]
    fn enter_asks_for_a_fresh_code_and_the_old_attempt_goes_stale() {
        let mut state = State::default();
        update(&mut state, Msg::Start);
        update(&mut state, reply(1, Reply::Code(code())));
        assert_eq!(
            update(&mut state, Msg::Action(Action::Submit)),
            [RootCmd::Login(Cmd::Begin {
                attempt: 2,
                admin: false
            })]
        );
        assert_eq!(update(&mut state, reply(1, Reply::Approved)), []);
        assert_eq!(state.phase, Phase::Requesting);
        // While asking, Enter waits.
        assert_eq!(update(&mut state, Msg::Action(Action::Submit)), []);
    }

    #[test]
    fn a_failure_goes_to_the_root_and_enter_tries_again() {
        let mut state = State::default();
        update(&mut state, Msg::Start);
        let denied = RemoteError::Forbidden {
            message: "the sign-in request was denied".into(),
        };
        assert_eq!(
            update(&mut state, reply(1, Reply::Failed(denied.clone()))),
            [RootCmd::Fail {
                screen: ScreenId::Login,
                error: denied.clone(),
            }]
        );
        update(&mut state, Msg::Failed(denied));
        assert_eq!(state.phase, Phase::Idle);
        let text = lines(&state).join("\n");
        assert!(text.contains("Sign-in failed: permission denied"), "{text}");
        assert!(text.contains("Press Enter to sign in"), "{text}");
        assert_eq!(update(&mut state, Msg::Action(Action::Submit)).len(), 1);
        assert_eq!(state.error, None);
    }

    #[test]
    fn the_code_screen_shows_the_url_and_code_only() {
        let mut state = State::default();
        let mut shown = code();
        shown.verification_uri_complete = Some("https://id.example.test/device?c=1".into());
        state.phase = Phase::Waiting(shown);
        let text = lines(&state).join("\n");
        assert!(
            text.contains("  https://id.example.test/device\n"),
            "{text}"
        );
        assert!(text.contains("  ABCD-EFGH"), "{text}");
        assert!(
            text.contains("Or open https://id.example.test/device?c=1"),
            "{text}"
        );
        assert!(text.contains("expires in 10 min"), "{text}");
    }

    #[tokio::test]
    async fn commands_reach_the_remote_and_tokens_never_come_back() {
        let fake = FakeRemote::demo();
        fake.sign_out();
        let RootMsg::Login(Msg::Reply {
            reply: Reply::Code(code),
            ..
        }) = run(
            Cmd::Begin {
                attempt: 1,
                admin: false,
            },
            &fake,
        )
        .await
        else {
            panic!("expected a code");
        };
        assert_eq!(code.user_code, FAKE_USER_CODE);
        assert!(!format!("{code:?}").contains(FAKE_TOKEN));
        let approved = run(Cmd::Await { attempt: 1 }, &fake).await;
        assert_eq!(approved, RootMsg::Login(reply(1, Reply::Approved)));
        let RootMsg::SignedIn(caller) = run(Cmd::Identify, &fake).await else {
            panic!("expected the caller");
        };
        assert_eq!(caller.permissions, BTreeSet::new());
        assert_eq!(
            fake.calls(),
            [Call::StartLogin, Call::FinishLogin, Call::Me]
        );
    }

    #[test]
    fn shift_l_starts_an_admin_sign_in() {
        let mut state = State::default();
        update(&mut state, Msg::Start);
        update(&mut state, reply(1, Reply::Code(code())));
        let text = lines(&state).join("\n");
        assert!(text.contains("Shift+L asks for an admin sign-in"), "{text}");
        assert_eq!(
            update(&mut state, Msg::Action(Action::AdminSignIn)),
            [RootCmd::Login(Cmd::Begin {
                attempt: 2,
                admin: true
            })]
        );
        update(&mut state, reply(2, Reply::Code(code())));
        let text = lines(&state).join("\n");
        assert!(
            text.starts_with("Sign in to Rustdrive as an admin"),
            "{text}"
        );
        assert!(
            text.contains("asks for the rustdrive:admin scope"),
            "{text}"
        );
        // Enter asks again, still as an admin.
        assert_eq!(
            update(&mut state, Msg::Action(Action::Submit)),
            [RootCmd::Login(Cmd::Begin {
                attempt: 3,
                admin: true
            })]
        );
    }

    #[tokio::test]
    async fn an_admin_sign_in_reaches_the_remote() {
        let fake = FakeRemote::demo();
        fake.sign_out();
        run(
            Cmd::Begin {
                attempt: 1,
                admin: true,
            },
            &fake,
        )
        .await;
        assert_eq!(fake.admin_sign_in(), Some(true));
    }

    #[tokio::test]
    async fn a_failed_identify_is_a_failure_of_the_login_screen() {
        let fake = FakeRemote::demo();
        fake.sign_out();
        assert_eq!(
            run(Cmd::Identify, &fake).await,
            RootMsg::Failed {
                screen: ScreenId::Login,
                error: RemoteError::Unauthenticated,
            }
        );
    }
}
