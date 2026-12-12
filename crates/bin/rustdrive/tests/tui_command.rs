//! `rustdrive tui` is in every build (tui-console K20): `--help` lists it, and without a
//! server it explains itself and exits before touching the terminal. `.github/workflows/tui.yml`
//! also runs this against the release build.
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
fn help_lists_tui() {
    let out = run(&["--help"]);
    assert!(out.status.success());
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(lists_tui(&help), "{help}");
}

#[test]
fn without_a_server_tui_explains_and_exits_before_touching_the_terminal() {
    let out = run(&["tui"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("rustdrive tui --demo"), "{err}");
}

#[test]
fn tui_help_lists_the_console_options() {
    let out = run(&["tui", "--help"]);
    assert!(out.status.success());
    let help = String::from_utf8_lossy(&out.stdout);
    for option in [
        "--start",
        "--theme",
        "--reduced-motion",
        "--no-mouse",
        "--no-links",
        "--images",
        "--admin",
    ] {
        assert!(help.contains(option), "{option} missing: {help}");
    }
}
