//! Where commands write, and how: plain text for people, or with `--json` one JSON document
//! per result on stdout, the shape scripts rely on (`docs/cli.md`). Errors always go to
//! stderr; with `--json` as problem+json (RFC 9457) with the exit code as the extension member
//! `exitCode`: the server's problem as it sent it, else `type`, `title` and `detail` of the
//! CLI's own failure. Control and bidirectional characters inside its strings are escaped, so
//! printing JSON never drives the terminal.
//!
//! Commands write through [`Io`], never to the process's streams directly, so the end-to-end
//! tests run them in process and read what they printed (decision C14).
//!
//! On a terminal, human output is styled with Termite ([`crate::pretty`], visual-refresh V4):
//! a printer gives both its plain text and its styled rendering, and [`Output`] picks one.

use std::io::{self, IsTerminal, Read, Write};

use rustdrive_client::plain_text::escape_json;
use serde::Serialize;
use serde_json::{Value, json};

use crate::args::ClientGlobals;
use crate::exit::{Exit, Failure};
use crate::pretty::{self, Progress, Styling, Terminal};

/// The streams of one command run.
pub struct Io<'a> {
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
    pub input: &'a mut dyn Read,
    /// Whether a person can answer prompts (stdin is a terminal). `rm --permanent` without
    /// `--yes` fails when this is false.
    pub interactive: bool,
}

impl std::fmt::Debug for Io<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Io")
            .field("interactive", &self.interactive)
            .finish_non_exhaustive()
    }
}

/// Runs `f` with the process's stdout, stderr and stdin.
pub fn with_std_io<R>(f: impl FnOnce(&mut Io<'_>) -> R) -> R {
    let mut out = io::stdout();
    let mut err = io::stderr();
    let mut input = io::stdin();
    let interactive = input.is_terminal();
    f(&mut Io {
        out: &mut out,
        err: &mut err,
        input: &mut input,
        interactive,
    })
}

/// How results are printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Output {
    pub json: bool,
    /// Where human output is styled.
    pub styling: Styling,
}

impl Output {
    /// The output `globals` ask for on `terminal`.
    pub fn new(globals: &ClientGlobals, terminal: &Terminal) -> Self {
        Self {
            json: globals.json,
            styling: Styling::decide(globals.color, globals.json, terminal),
        }
    }

    /// Prints `value`: as JSON with `--json`, else as `human` renders it, never styled.
    pub fn print<T: Serialize>(
        self,
        io: &mut Io<'_>,
        value: &T,
        human: impl FnOnce(&T) -> String,
    ) -> Result<(), Failure> {
        self.show(io, value, human, |_| None)
    }

    /// Prints `value`: as JSON with `--json`, styled by `styled` when stdout is styled, else
    /// as `plain` renders it. `styled` returns `None` when Termite cannot lay the value out;
    /// the plain text is printed then.
    pub fn show<T: Serialize>(
        self,
        io: &mut Io<'_>,
        value: &T,
        plain: impl FnOnce(&T) -> String,
        styled: impl FnOnce(&T) -> Option<String>,
    ) -> Result<(), Failure> {
        let text = if self.json {
            let json = serde_json::to_string_pretty(value)
                .map_err(|e| Failure::new(Exit::Failure, format!("cannot encode JSON: {e}")))?;
            escape_json(&json)
        } else if self.styling.stdout {
            styled(value).unwrap_or_else(|| plain(value))
        } else {
            plain(value)
        };
        writeln!(io.out, "{text}").map_err(|e| write_failed(&e))
    }

    /// The transfer progress bar on `io`'s stderr: drawn only when styling allows it, and
    /// fitted to the terminal's width.
    pub fn progress<'a>(self, io: &'a mut Io<'_>) -> Progress<'a> {
        let shown = self.styling.progress;
        let columns = shown.then(pretty::progress::terminal_columns).flatten();
        Progress::new(shown, &mut *io.err).fit(columns)
    }

    /// Reports `failure` on stderr and returns its exit code.
    pub fn fail(self, io: &mut Io<'_>, failure: &Failure) -> Exit {
        let exit = failure.exit;
        let styled = (!self.json && self.styling.stderr)
            .then(|| pretty::error(&failure.message))
            .flatten();
        let line = if self.json {
            escape_json(&problem_json(failure).to_string())
        } else {
            styled.unwrap_or_else(|| format!("rustdrive: {}", failure.message))
        };
        // Nothing better to do when stderr itself is gone.
        let _ = writeln!(io.err, "{line}");
        exit
    }
}

/// `failure` as the problem+json document `--json` prints on stderr.
fn problem_json(failure: &Failure) -> Value {
    let mut problem = match failure.problem.as_deref().map(serde_json::to_value) {
        Some(Ok(server)) => server,
        _ => json!({
            "type": "about:blank",
            "title": failure.exit.title(),
            "detail": failure.message,
        }),
    };
    problem["exitCode"] = json!(failure.exit.code());
    problem
}

fn write_failed(err: &io::Error) -> Failure {
    Failure::new(Exit::Failure, format!("cannot write the output: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Captured {
        out: Vec<u8>,
        err: Vec<u8>,
    }

    fn capture(f: impl FnOnce(&mut Io<'_>)) -> Captured {
        let (mut out, mut err, mut input) = (Vec::new(), Vec::new(), io::empty());
        f(&mut Io {
            out: &mut out,
            err: &mut err,
            input: &mut input,
            interactive: false,
        });
        Captured { out, err }
    }

    fn text(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    #[test]
    fn json_output_is_the_value_and_human_output_the_rendering() {
        let value = json!({ "subject": "alice" });
        let json = capture(|io| {
            assert!(
                Output {
                    json: true,
                    ..Output::default()
                }
                .print(io, &value, |_| "unused".into())
                .is_ok()
            );
        });
        let printed: serde_json::Value = serde_json::from_slice(&json.out).unwrap_or_default();
        assert_eq!(printed, value);
        let human = capture(|io| {
            assert!(
                Output::default()
                    .print(io, &value, |v| format!("user {}", v["subject"]))
                    .is_ok()
            );
        });
        assert_eq!(text(&human.out), "user \"alice\"\n");
    }

    #[test]
    fn failures_go_to_stderr_with_their_exit_code() {
        let failure = Failure::new(Exit::Forbidden, "no share rights");
        let human = capture(|io| {
            assert_eq!(Output::default().fail(io, &failure), Exit::Forbidden);
        });
        assert_eq!(text(&human.out), "");
        assert_eq!(text(&human.err), "rustdrive: no share rights\n");
        let json = capture(|io| {
            Output {
                json: true,
                ..Output::default()
            }
            .fail(io, &failure);
        });
        let printed: serde_json::Value = serde_json::from_slice(&json.err).unwrap_or_default();
        assert_eq!(
            printed,
            json!({
                "type": "about:blank",
                "title": "Permission denied",
                "detail": "no share rights",
                "exitCode": 4,
            })
        );
    }

    #[test]
    fn a_server_problem_is_printed_as_sent_with_the_exit_code() {
        use rustdrive_client::types::{ErrorCode, Problem};
        let failure = Failure {
            problem: Some(Box::new(Problem {
                kind: "about:blank".into(),
                title: "Gone".into(),
                status: 410,
                code: ErrorCode::CursorExpired,
                detail: Some("resync".into()),
                instance: None,
                offset: None,
                violations: None,
                users: None,
                reason: None,
                mismatch: None,
                balance: None,
                required: None,
                scope: None,
                limit_bytes: None,
                used_bytes: None,
                required_bytes: None,
            })),
            ..Failure::new(Exit::Gone, "Gone: resync")
        };
        let json = capture(|io| {
            Output {
                json: true,
                ..Output::default()
            }
            .fail(io, &failure);
        });
        let printed: serde_json::Value = serde_json::from_slice(&json.err).unwrap_or_default();
        assert_eq!(
            printed,
            json!({
                "type": "about:blank",
                "title": "Gone",
                "status": 410,
                "code": "cursor_expired",
                "detail": "resync",
                "exitCode": 5,
            })
        );
    }
}
