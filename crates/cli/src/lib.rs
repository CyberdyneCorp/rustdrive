//! The `rustdrive` command-line client (phase 4b, decisions D-4b.4 and C11). It talks to the
//! server only through `rustdrive-client` and never depends on Termite (D10, C15).
//!
//! The binary flattens [`ClientCommand`] into its commands and calls [`run`]; tests call
//! [`execute`] in process with captured streams (C14). Every outcome maps through the exit-code
//! table in [`exit`].

pub mod args;
mod commands;
pub mod exit;
pub mod output;
pub mod paths;
pub mod remote;

use std::process::ExitCode;

pub use args::{ClientCommand, ClientGlobals};
pub use exit::{Exit, Failure};
pub use output::{Io, Output, with_std_io};
pub use remote::Env;

/// Runs `command` on a current-thread runtime and returns the process exit code.
pub fn run(command: ClientCommand, globals: &ClientGlobals, io: &mut Io<'_>) -> ExitCode {
    let output = Output { json: globals.json };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            let failure = Failure::new(Exit::Failure, format!("cannot start the runtime: {err}"));
            return output.fail(io, &failure).into();
        }
    };
    runtime.block_on(execute(command, globals, io)).into()
}

/// Runs `command`, reporting a failure on stderr; returns how it ended.
pub async fn execute(command: ClientCommand, globals: &ClientGlobals, io: &mut Io<'_>) -> Exit {
    execute_in(command, globals, &Env::default(), io).await
}

/// Like [`execute`], with the session store and state directory `env` names (the end-to-end
/// tests keep both in a temporary directory).
pub async fn execute_in(
    command: ClientCommand,
    globals: &ClientGlobals,
    env: &Env,
    io: &mut Io<'_>,
) -> Exit {
    let output = Output { json: globals.json };
    match dispatch(command, globals, env, io).await {
        Ok(()) => Exit::Success,
        Err(failure) => output.fail(io, &failure),
    }
}

/// Every command, by name, to its handler in `commands/*.rs`.
async fn dispatch(
    command: ClientCommand,
    globals: &ClientGlobals,
    env: &Env,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    match command {
        ClientCommand::Share(c) => commands::share::run(c, globals, env, io).await,
        ClientCommand::Link(c) => commands::link::run(c, globals, env, io).await,
        ClientCommand::Request(c) => commands::request::run(c, globals, env, io).await,
        ClientCommand::Changes(args) => commands::changes::run(args, globals, env, io).await,
        ClientCommand::Audit(c) => commands::audit::run(c, globals, env, io).await,
        ClientCommand::Login(_)
        | ClientCommand::Logout
        | ClientCommand::Whoami
        | ClientCommand::Ls(_)
        | ClientCommand::Cp(_)
        | ClientCommand::Mv(_)
        | ClientCommand::Rm(_)
        | ClientCommand::Meta(_)
        | ClientCommand::Sync(_) => Err(Failure::not_implemented(command.name())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{LsArgs, PathArg, ShareCommand};
    use crate::paths::RemotePath;

    fn run_captured(command: ClientCommand, globals: &ClientGlobals) -> (ExitCode, String) {
        let (mut out, mut err, mut input) = (Vec::new(), Vec::new(), std::io::empty());
        let mut io = Io {
            out: &mut out,
            err: &mut err,
            input: &mut input,
            interactive: false,
        };
        let code = run(command, globals, &mut io);
        assert_eq!(String::from_utf8_lossy(&out), "");
        (code, String::from_utf8_lossy(&err).into_owned())
    }

    #[test]
    fn unimplemented_commands_exit_1_and_say_so() {
        let ls = ClientCommand::Ls(LsArgs {
            path: RemotePath::personal_root(),
            long: false,
            trashed: false,
        });
        let (code, err) = run_captured(ls, &ClientGlobals::default());
        assert_eq!(code, ExitCode::from(1));
        assert_eq!(err, "rustdrive: `ls` is not implemented yet\n");
    }

    #[tokio::test]
    async fn execute_reports_json_errors_with_json() {
        let list = ClientCommand::Share(ShareCommand::List(PathArg {
            path: RemotePath::personal_root(),
        }));
        let globals = ClientGlobals {
            json: true,
            ..ClientGlobals::default()
        };
        let (mut out, mut err, mut input) = (Vec::new(), Vec::new(), std::io::empty());
        let mut io = Io {
            out: &mut out,
            err: &mut err,
            input: &mut input,
            interactive: false,
        };
        assert_eq!(
            execute(list, &globals, &mut io).await,
            Exit::Unauthenticated
        );
        let printed: serde_json::Value = serde_json::from_slice(&err).unwrap_or_default();
        assert_eq!(printed["error"]["exitCode"], 3);
        assert!(
            printed["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("--server"))
        );
    }
}
