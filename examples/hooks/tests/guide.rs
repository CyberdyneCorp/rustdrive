//! The authoring guide's example is the `reject-executables` example, which
//! `scripts/build_hooks.sh` builds and `tests/examples.rs` runs (task 4.7): its `src/lib.rs`
//! is the example's, apart from the WIT path, and its `Cargo.toml` names the same library
//! type, `wit-bindgen` and release profile.

use rustdrive_hook_examples::repository_root;
use toml::{Table, Value};

/// The fenced block after `<!-- guide: {label} -->` in docs/hooks.md.
fn guide_block(label: &str) -> String {
    let guide = std::fs::read_to_string(repository_root().join("docs/hooks.md")).unwrap();
    let marker = format!("<!-- guide: {label} -->\n");
    let start = guide
        .find(&marker)
        .unwrap_or_else(|| panic!("no {marker:?} in the guide"));
    let fence = &guide[start + marker.len()..];
    assert!(
        fence.starts_with("```"),
        "{label}: a code block must follow the marker"
    );
    let body = &fence[fence.find('\n').unwrap() + 1..];
    body[..body.find("\n```").expect("a closing fence") + 1].to_string()
}

fn example(path: &str) -> String {
    std::fs::read_to_string(repository_root().join("examples/hooks").join(path)).unwrap()
}

fn table<'a>(table: &'a Table, path: &[&str]) -> &'a Value {
    let (last, parents) = path.split_last().unwrap();
    let parent = parents.iter().fold(table, |t, key| {
        t[*key]
            .as_table()
            .unwrap_or_else(|| panic!("{key} is not a table"))
    });
    parent
        .get(*last)
        .unwrap_or_else(|| panic!("no {}", path.join(".")))
}

#[test]
fn the_guides_code_is_the_reject_executables_example() {
    // An author keeps the WIT file in the crate; the example reads the repository's.
    let expected = example("reject-executables/src/lib.rs").replace(
        "path: \"../../../wit/rustdrive-hooks.wit\"",
        "path: \"wit/rustdrive-hooks.wit\"",
    );
    assert_eq!(guide_block("src/lib.rs"), expected);
}

#[test]
fn the_guides_manifest_matches_the_example_build() {
    let guide: Table = guide_block("Cargo.toml").parse().unwrap();
    let workspace: Table = example("Cargo.toml").parse().unwrap();
    let crate_manifest: Table = example("reject-executables/Cargo.toml").parse().unwrap();

    assert_eq!(
        table(&guide, &["package", "name"]),
        table(&crate_manifest, &["package", "name"])
    );
    assert_eq!(
        table(&guide, &["lib", "crate-type"]),
        table(&crate_manifest, &["lib", "crate-type"])
    );
    assert_eq!(
        table(&guide, &["dependencies", "wit-bindgen"]),
        table(&workspace, &["workspace", "dependencies", "wit-bindgen"])
    );
    assert_eq!(
        table(&guide, &["profile", "release"]),
        table(&workspace, &["profile", "release"])
    );
}
