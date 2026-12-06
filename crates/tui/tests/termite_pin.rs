//! The Termite pin is recorded consistently (tasks 1.1 and 4.1): `Cargo.lock` resolves the tag
//! `Cargo.toml` names, and `TERMITE_LICENSE.md` and `docs/tui.md` name that tag, its commit
//! and the license.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::path::Path;

const LICENSE: &str = "MIT OR Apache-2.0";
const REPOSITORY: &str = "https://github.com/vanedaltro/termite";

fn read(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The `source` line of `package` in `Cargo.lock`.
fn locked_source(package: &str) -> String {
    let lock = read("../../Cargo.lock");
    let entry = lock
        .split("[[package]]")
        .find(|p| p.contains(&format!("name = \"{package}\"\n")))
        .unwrap_or_else(|| panic!("Cargo.lock has {package}"));
    entry
        .lines()
        .find_map(|l| l.strip_prefix("source = \""))
        .unwrap_or_else(|| panic!("{package} has a source"))
        .trim_end_matches('"')
        .to_owned()
}

/// The tag and commit of `termite-tui` in `Cargo.lock`, from its `source` line:
/// `git+https://github.com/vanedaltro/termite?tag=v0.2.0#<commit>`.
fn locked_pin() -> (String, String) {
    let source = locked_source("termite-tui");
    let rest = source
        .strip_prefix(&format!("git+{REPOSITORY}?tag="))
        .unwrap_or_else(|| panic!("termite-tui is pinned by tag to {REPOSITORY}: {source}"));
    let (tag, commit) = rest.split_once('#').expect("the source names a commit");
    (tag.to_owned(), commit.to_owned())
}

#[test]
fn the_lock_file_pins_the_tag_of_the_manifest_to_a_full_commit() {
    let (tag, commit) = locked_pin();
    let manifest = read("Cargo.toml");
    assert!(
        manifest.contains(&format!(
            "termite-tui = {{ git = \"{REPOSITORY}\", tag = \"{tag}\" }}"
        )),
        "crates/tui/Cargo.toml pins {tag}"
    );
    assert_eq!(commit.len(), 40, "{commit}");
    assert!(commit.chars().all(|c| c.is_ascii_hexdigit()), "{commit}");
}

#[test]
fn termite_render_is_locked_to_the_same_revision_as_termite_tui() {
    assert_eq!(
        locked_source("termite-render"),
        locked_source("termite-tui"),
        "TERMITE_LICENSE.md records one pin for both Termite crates"
    );
}

#[test]
fn the_license_record_and_the_docs_name_the_locked_revision_and_license() {
    let (tag, commit) = locked_pin();
    for file in ["TERMITE_LICENSE.md", "../../docs/tui.md"] {
        let text = read(file);
        for expected in [&tag, &commit, LICENSE, REPOSITORY] {
            assert!(text.contains(expected), "{file} does not name {expected}");
        }
    }
}

#[test]
fn termite_is_not_a_workspace_dependency() {
    let workspace = read("../../Cargo.toml");
    assert!(
        !workspace.contains("termite"),
        "Termite stays in crates/tui/Cargo.toml (D-4c.2)"
    );
}
