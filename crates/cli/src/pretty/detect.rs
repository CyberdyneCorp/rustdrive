//! Whether a run styles its output (visual-refresh V4). Styling is on for a stream only when
//! it is a terminal, `--json` is off, `NO_COLOR` is unset (or empty) and `TERM` is not `dumb`;
//! `--color always|never` overrides the check. Otherwise the CLI prints the plain text scripts
//! rely on.

use std::ffi::OsString;
use std::io::{self, IsTerminal};

use clap::ValueEnum;

/// `--color WHEN`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum ColorChoice {
    /// Style a stream when it is a terminal, unless `NO_COLOR` or `TERM=dumb` say otherwise.
    #[default]
    Auto,
    /// Always style human output, even into a pipe or a file.
    Always,
    /// Never style: the plain text.
    Never,
}

/// What the process runs on: which streams are terminals, and what the environment asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Terminal {
    pub stdout: bool,
    pub stderr: bool,
    /// The environment asks for plain text: `NO_COLOR` is set to a non-empty value
    /// (<https://no-color.org>), or `TERM=dumb`.
    pub plain_env: bool,
}

impl Terminal {
    /// The process's own streams and environment.
    pub fn detect() -> Self {
        Self::from_vars(
            io::stdout().is_terminal(),
            io::stderr().is_terminal(),
            |name| std::env::var_os(name),
        )
    }

    fn from_vars(stdout: bool, stderr: bool, var: impl Fn(&str) -> Option<OsString>) -> Self {
        Self {
            stdout,
            stderr,
            plain_env: var("NO_COLOR").is_some_and(|value| !value.is_empty())
                || var("TERM").is_some_and(|value| value == "dumb"),
        }
    }
}

/// Where one run styles its output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Styling {
    /// Results on stdout.
    pub stdout: bool,
    /// Errors on stderr.
    pub stderr: bool,
    /// The transfer progress bar on stderr: only ever drawn on a terminal.
    pub progress: bool,
}

impl Styling {
    /// No styling anywhere: what scripts and the in-process tests see.
    pub const PLAIN: Self = Self {
        stdout: false,
        stderr: false,
        progress: false,
    };

    pub fn decide(choice: ColorChoice, json: bool, terminal: &Terminal) -> Self {
        if json {
            return Self::PLAIN;
        }
        let wanted = |is_terminal: bool| match choice {
            ColorChoice::Always => true,
            ColorChoice::Never => false,
            ColorChoice::Auto => is_terminal && !terminal.plain_env,
        };
        Self {
            stdout: wanted(terminal.stdout),
            stderr: wanted(terminal.stderr),
            progress: terminal.stderr && wanted(true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTY: Terminal = Terminal {
        stdout: true,
        stderr: true,
        plain_env: false,
    };

    const ALL: Styling = Styling {
        stdout: true,
        stderr: true,
        progress: true,
    };

    #[test]
    fn auto_styles_terminals_only() {
        assert_eq!(Styling::decide(ColorChoice::Auto, false, &TTY), ALL);
        let piped = Terminal {
            stdout: false,
            ..TTY
        };
        let styling = Styling::decide(ColorChoice::Auto, false, &piped);
        assert!(!styling.stdout && styling.stderr && styling.progress);
        let stderr_to_a_file = Terminal {
            stderr: false,
            ..TTY
        };
        let styling = Styling::decide(ColorChoice::Auto, false, &stderr_to_a_file);
        assert!(styling.stdout && !styling.stderr && !styling.progress);
    }

    #[test]
    fn no_color_and_a_dumb_terminal_turn_auto_off() {
        let terminal = Terminal {
            plain_env: true,
            ..TTY
        };
        assert_eq!(
            Styling::decide(ColorChoice::Auto, false, &terminal),
            Styling::PLAIN
        );
    }

    #[test]
    fn the_flag_overrides_the_checks() {
        let nothing = Terminal {
            plain_env: true,
            ..Terminal::default()
        };
        let forced = Styling::decide(ColorChoice::Always, false, &nothing);
        assert!(forced.stdout && forced.stderr);
        assert!(!forced.progress, "progress needs a terminal");
        assert_eq!(
            Styling::decide(ColorChoice::Never, false, &TTY),
            Styling::PLAIN
        );
    }

    #[test]
    fn json_is_never_styled() {
        assert_eq!(
            Styling::decide(ColorChoice::Always, true, &TTY),
            Styling::PLAIN
        );
    }

    #[test]
    fn the_environment_is_read_like_no_color_says() {
        let vars = |no_color: Option<&str>, term: Option<&str>| {
            Terminal::from_vars(true, true, move |name| {
                match name {
                    "NO_COLOR" => no_color,
                    "TERM" => term,
                    _ => None,
                }
                .map(OsString::from)
            })
        };
        assert!(vars(Some("1"), None).plain_env);
        assert!(
            !vars(Some(""), None).plain_env,
            "an empty NO_COLOR is unset"
        );
        assert!(vars(None, Some("dumb")).plain_env);
        assert!(!vars(None, Some("xterm-256color")).plain_env);
    }
}
