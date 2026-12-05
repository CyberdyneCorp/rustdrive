//! Commands: the remote work `update` asks for. The runtime runs each one on a Termite worker
//! and feeds the message it produces back into `update` (decision D-4c.1).

use crate::keys::Action;
use crate::msg::Msg;
use crate::remote::Remote;
use crate::screens::{activity, audit, browser, login, palette, preview, queue, search, share};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    /// A root action a screen asks for (open a modal, show a page). `update` applies it at
    /// once; it never reaches the runner.
    Action(Action),
    Login(login::Cmd),
    Browser(browser::Cmd),
    Queue(queue::Cmd),
    Activity(activity::Cmd),
    Preview(preview::Cmd),
    Share(share::Cmd),
    Search(search::Cmd),
    Palette(palette::Cmd),
    Audit(audit::Cmd),
}

/// Runs one command against the server. Called off the UI thread.
pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Option<Msg> {
    let msg = match cmd {
        Cmd::Action(_) => return None,
        Cmd::Login(cmd) => login::run(cmd, remote).await,
        Cmd::Browser(cmd) => browser::run(cmd, remote).await,
        Cmd::Queue(cmd) => queue::run(cmd, remote).await,
        Cmd::Activity(cmd) => activity::run(cmd, remote).await,
        Cmd::Preview(cmd) => preview::run(cmd, remote).await,
        Cmd::Share(cmd) => share::run(cmd, remote).await,
        Cmd::Search(cmd) => search::run(cmd, remote).await,
        Cmd::Palette(cmd) => palette::run(cmd, remote).await,
        Cmd::Audit(cmd) => audit::run(cmd, remote).await,
    };
    Some(msg)
}
