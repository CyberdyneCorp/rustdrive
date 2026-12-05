//! `sync` end to end (task 3.6) against [`Stack::start`]: a dry run changes nothing, a second
//! run uploads nothing, changed files (even of the same size) are updated, and `--delete`
//! trashes what is gone locally.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod cli_support;

use std::path::Path;

use cli_support::{Cli, Stack, scratch};
use serde_json::{Value, json};

fn tree(dir: &Path) {
    std::fs::create_dir(dir.join("docs")).unwrap();
    std::fs::write(dir.join("a.txt"), "alpha").unwrap();
    std::fs::write(dir.join("docs/b.md"), "# bee").unwrap();
}

async fn sync(cli: &Cli, local: &Path, remote: &str, extra: &[&str]) -> Value {
    let mut args = vec!["sync", local.to_str().unwrap(), remote, "--json"];
    args.extend(extra);
    let outcome = cli.run(&args).await;
    outcome.assert_ok().json()
}

fn actions(report: &Value) -> Vec<(String, String)> {
    report["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["action"].as_str().unwrap().to_owned(),
                a["path"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn pairs(list: &[(&str, String)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(a, p)| ((*a).to_owned(), p.clone()))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_changes_nothing_and_a_second_run_uploads_nothing() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let folder = scratch(&stack).await;
    let remote = format!("drive:/{folder}/mirror");
    let local = tempfile::tempdir().unwrap();
    tree(local.path());

    let planned = sync(&cli, local.path(), &remote, &["--dry-run"]).await;
    assert_eq!(planned["dryRun"], true);
    let expected = pairs(&[
        ("mkdir", remote.clone()),
        ("mkdir", format!("{remote}/docs")),
        ("upload", format!("{remote}/a.txt")),
        ("upload", format!("{remote}/docs/b.md")),
    ]);
    assert_eq!(actions(&planned), expected);
    let untouched = cli.run(&["ls", &format!("drive:/{folder}")]).await;
    assert_eq!(untouched.assert_ok().out, "", "the dry run created nothing");

    let first = sync(&cli, local.path(), &remote, &[]).await;
    assert_eq!(actions(&first), expected);
    let listed = cli.run(&["ls", &remote]).await;
    assert_eq!(listed.assert_ok().out, "docs/\na.txt\n");
    let record = cli
        .run(&["meta", "get", &format!("{remote}/a.txt"), "cli.sync"])
        .await;
    let record: Value = serde_json::from_str(&record.assert_ok().out).unwrap();
    assert_eq!(record["size"], 5);
    assert_eq!(record["sha256"].as_str().unwrap().len(), 64);

    let second = sync(&cli, local.path(), &remote, &[]).await;
    assert_eq!(second["actions"], json!([]));
    assert_eq!(second["unchanged"], 2);
    let human = cli
        .run(&["sync", local.path().to_str().unwrap(), &remote])
        .await;
    assert_eq!(human.assert_ok().out, "0 done, 2 unchanged\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_of_any_size_are_updated_and_delete_trashes() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let folder = scratch(&stack).await;
    let remote = format!("drive:/{folder}");
    let local = tempfile::tempdir().unwrap();
    tree(local.path());
    sync(&cli, local.path(), &remote, &[]).await;

    // Same size, other content; another size; a new file; a removed one.
    std::fs::write(local.path().join("a.txt"), "ALPHA").unwrap();
    std::fs::write(local.path().join("docs/b.md"), "# bee, longer").unwrap();
    std::fs::write(local.path().join("c.txt"), "new").unwrap();
    std::fs::remove_dir_all(local.path().join("docs")).unwrap();
    std::fs::create_dir(local.path().join("docs")).unwrap();

    let kept = sync(&cli, local.path(), &remote, &[]).await;
    assert_eq!(
        actions(&kept),
        pairs(&[
            ("update", format!("{remote}/a.txt")),
            ("upload", format!("{remote}/c.txt")),
        ])
    );
    let fetched = tempfile::tempdir().unwrap();
    cli.run(&[
        "cp",
        &format!("{remote}/a.txt"),
        fetched.path().to_str().unwrap(),
    ])
    .await
    .assert_ok();
    assert_eq!(
        std::fs::read_to_string(fetched.path().join("a.txt")).unwrap(),
        "ALPHA"
    );
    let listed = cli.run(&["ls", &format!("{remote}/docs")]).await;
    assert_eq!(listed.assert_ok().out, "b.md\n", "kept without --delete");

    let deleted = sync(&cli, local.path(), &remote, &["--delete"]).await;
    assert_eq!(
        actions(&deleted),
        pairs(&[("trash", format!("{remote}/docs/b.md"))])
    );
    let listed = cli.run(&["ls", &format!("{remote}/docs")]).await;
    assert_eq!(listed.assert_ok().out, "");
}

/// A remote file `sync` did not upload has no `cli.sync` record: it counts as changed once,
/// then it is stable.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_without_a_record_is_uploaded_once() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let folder = scratch(&stack).await;
    let remote = format!("drive:/{folder}");
    let local = tempfile::tempdir().unwrap();
    std::fs::write(local.path().join("a.txt"), "same").unwrap();
    cli.run(&[
        "cp",
        local.path().join("a.txt").to_str().unwrap(),
        &format!("{remote}/a.txt"),
    ])
    .await
    .assert_ok();

    let first = sync(&cli, local.path(), &remote, &[]).await;
    assert_eq!(
        actions(&first),
        pairs(&[("update", format!("{remote}/a.txt"))])
    );
    let second = sync(&cli, local.path(), &remote, &[]).await;
    assert_eq!(second["actions"], json!([]));
}

/// The record names the version it describes: a same-size version uploaded by other means
/// (here `cp`, which writes no record) counts as changed, and `sync` puts the local content
/// back.
#[tokio::test(flavor = "multi_thread")]
async fn a_newer_version_of_the_same_size_is_replaced() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let folder = scratch(&stack).await;
    let remote = format!("drive:/{folder}");
    let local = tempfile::tempdir().unwrap();
    std::fs::write(local.path().join("a.txt"), "mine").unwrap();
    sync(&cli, local.path(), &remote, &[]).await;

    let other = tempfile::tempdir().unwrap();
    let theirs = other.path().join("a.txt");
    std::fs::write(&theirs, "them").unwrap();
    cli.run(&["cp", theirs.to_str().unwrap(), &format!("{remote}/a.txt")])
        .await
        .assert_ok();

    let again = sync(&cli, local.path(), &remote, &[]).await;
    assert_eq!(
        actions(&again),
        pairs(&[("update", format!("{remote}/a.txt"))])
    );
    let back = other.path().join("back.txt");
    cli.run(&["cp", &format!("{remote}/a.txt"), back.to_str().unwrap()])
        .await
        .assert_ok();
    assert_eq!(std::fs::read_to_string(back).unwrap(), "mine");
    let stable = sync(&cli, local.path(), &remote, &[]).await;
    assert_eq!(stable["actions"], json!([]));
}
