//! Starting the TUI: the tokio runtime for remote calls, a live Termite session, the first
//! messages, and the input loop.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use clap::Args;
use termite::{Session, Theme};

use crate::msg::Msg;
use crate::remote::Remote;
use crate::remote::fake::FakeRemote;
use crate::runtime::Runtime;
use crate::screens::{ScreenId, browser};
use crate::state::State;

/// How long the loop waits for input before it applies finished commands anyway.
const POLL: Duration = Duration::from_millis(50);

/// Threads that drive remote calls; the UI itself runs on the caller's thread.
const IO_THREADS: usize = 2;

/// The arguments of `rustdrive tui`. They live here, not in the binary, so the TUI can grow
/// options without touching the shared `main.rs`.
#[derive(Debug, Clone, Default, Args)]
pub struct TuiArgs {
    /// Browse a built-in sample drive instead of a server.
    #[arg(long)]
    pub demo: bool,
}

/// `rustdrive tui`.
pub fn launch(args: &TuiArgs) -> Result<()> {
    if !args.demo {
        bail!(
            "the TUI cannot connect to a server yet; `rustdrive tui --demo` opens it on a sample drive"
        );
    }
    run(Arc::new(FakeRemote::demo()))
}

/// The state and messages a signed-in start begins with: the browser on the personal drive.
pub fn signed_in() -> (State, Vec<Msg>) {
    (
        State::new(ScreenId::Browser),
        vec![Msg::Browser(browser::Msg::Start)],
    )
}

/// Runs the TUI in the terminal against `remote` until the user quits.
pub fn run(remote: Arc<dyn Remote>) -> Result<()> {
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(IO_THREADS)
        .enable_all()
        .build()?;
    let (state, start) = signed_in();
    let session = Session::live(Theme::default())?;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone())?;
    for msg in start {
        runtime.dispatch(msg)?;
    }
    runtime.run(POLL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_demo_it_explains_instead_of_opening_the_terminal() {
        let err = launch(&TuiArgs::default()).expect_err("no server support yet");
        assert!(err.to_string().contains("rustdrive tui --demo"), "{err}");
    }

    #[test]
    fn a_signed_in_start_loads_the_personal_drive() {
        let (state, start) = signed_in();
        assert_eq!(state.page, ScreenId::Browser);
        assert_eq!(start, [Msg::Browser(browser::Msg::Start)]);
    }
}
