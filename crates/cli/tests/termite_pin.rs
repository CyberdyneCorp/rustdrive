//! The CLI pins Termite exactly as the TUI does (visual-refresh V5): Termite is not a workspace
//! dependency (D-4c.2), so the two manifests name it separately and must not drift apart.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::path::Path;

fn termite_line(manifest: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(manifest);
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    text.lines()
        .find(|l| l.starts_with("termite-tui = "))
        .unwrap_or_else(|| panic!("{} depends on termite-tui", path.display()))
        .to_owned()
}

#[test]
fn the_cli_pins_termite_like_the_tui() {
    assert_eq!(
        termite_line("Cargo.toml"),
        termite_line("../tui/Cargo.toml")
    );
}
