//! The sign-in screen: device-flow login inside the UI. Wave 1 skeleton: the module has the shape every screen shares and a
//! placeholder view.

use termite::Node;

use crate::cmd::Cmd as RootCmd;
use crate::keys::Action;
use crate::msg::Msg as RootMsg;
use crate::remote::{Remote, RemoteError};
use crate::screens::ScreenId;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// The last failure of one of this screen's commands.
    pub error: Option<RemoteError>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Action(Action),
    Failed(RemoteError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {}

pub fn update(state: &mut State, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Action(_) => {}
        Msg::Failed(error) => state.error = Some(error),
    }
    Vec::new()
}

#[allow(
    clippy::unused_async,
    reason = "the skeleton has no commands yet; the signature is the one every screen shares"
)]
pub async fn run(cmd: Cmd, _remote: &dyn Remote) -> RootMsg {
    match cmd {}
}

pub fn view(_state: &State) -> Node {
    let base = ScreenId::Login.key_base();
    Node::column(
        base,
        vec![Node::label(
            base + 1,
            "Sign in with `rustdrive login`, then start `rustdrive tui` again.",
        )],
    )
}
