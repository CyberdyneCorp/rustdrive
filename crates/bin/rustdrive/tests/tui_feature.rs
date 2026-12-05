//! The `tui` subcommand exists exactly when the `tui` cargo feature is on (decision D-4c.3).
//! `cargo test` covers the default build; `.github/workflows/tui.yml` also runs it with
//! `--features tui`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_rustdrive");

fn run(args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .env_clear()
        .output()
        .expect("run rustdrive")
}

fn lists_tui(help: &str) -> bool {
    help.lines()
        .any(|line| line.trim_start().starts_with("tui "))
}

#[test]
fn help_lists_tui_only_with_the_feature() {
    let out = run(&["--help"]);
    assert!(out.status.success());
    let help = String::from_utf8_lossy(&out.stdout);
    assert_eq!(lists_tui(&help), cfg!(feature = "tui"), "{help}");
}

#[cfg(not(feature = "tui"))]
#[test]
fn without_the_feature_tui_is_an_unknown_subcommand() {
    let out = run(&["tui", "--demo"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("unrecognized subcommand 'tui'"), "{err}");
}

#[cfg(feature = "tui")]
#[test]
fn without_demo_tui_explains_and_exits_before_touching_the_terminal() {
    let out = run(&["tui"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("rustdrive tui --demo"), "{err}");
}
