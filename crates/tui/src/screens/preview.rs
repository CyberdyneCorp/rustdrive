//! The preview modal: text, Markdown, metadata and annotations of a file. Wave 1 skeleton: it opens on the node selected in the browser and shows a
//! placeholder view.

use termite::Node;

use crate::cmd::Cmd as RootCmd;
use crate::keys::Action;
use crate::msg::Msg as RootMsg;
use crate::remote::{Remote, RemoteError};
use crate::screens::{ScreenId, Target};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// The node the modal is open on.
    pub target: Option<Target>,
    /// The last failure of one of this screen's commands.
    pub error: Option<RemoteError>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Action(Action),
    Failed(RemoteError),
    /// Sent by the root when the modal opens on `Target`.
    Open(Target),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {}

pub fn update(state: &mut State, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Open(target) => state.target = Some(target),
        Msg::Failed(error) => state.error = Some(error),
        Msg::Action(_) => {}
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

pub fn view(state: &State) -> Node {
    let base = ScreenId::Preview.key_base();
    let name = state.target.as_ref().map_or("", |t| t.name.as_str());
    Node::column(base, vec![Node::label(base + 1, format!("Preview {name}"))])
}
