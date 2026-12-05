//! `meta get|set|patch|rm` end to end (task 3.4): a round trip with the document from an
//! argument, a file and stdin, against [`Stack::start`].
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod cli_support;

use cli_support::{Cli, Stack, scratch};
use rustdrive_cli::Exit;
use serde_json::json;

async fn file_in_scratch(stack: &Stack, cli: &Cli) -> String {
    let folder = scratch(stack).await;
    let local = tempfile::tempdir().unwrap();
    let path = local.path().join("c.pdf");
    std::fs::write(&path, b"%PDF-1.7").unwrap();
    let remote = format!("drive:/{folder}/c.pdf");
    cli.run(&["cp", path.to_str().unwrap(), &remote])
        .await
        .assert_ok();
    remote
}

#[tokio::test(flavor = "multi_thread")]
async fn set_from_stdin_then_get_prints_the_document() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let file = file_in_scratch(&stack, &cli).await;

    let set = cli
        .run_with(
            &["meta", "set", &file, "legal.contract"],
            r#"{"status":"signed"}"#,
            false,
        )
        .await;
    set.assert_ok();
    let get = cli.run(&["meta", "get", &file, "legal.contract"]).await;
    assert_eq!(get.assert_ok().out, "{\n  \"status\": \"signed\"\n}\n");
    let printed: serde_json::Value = serde_json::from_str(&get.out).unwrap();
    assert_eq!(printed, json!({"status": "signed"}));

    let full = cli
        .run(&["meta", "get", &file, "legal.contract", "--json"])
        .await;
    let full = full.assert_ok().json();
    assert_eq!(full["namespace"], "legal.contract");
    assert_eq!(full["doc"], json!({"status": "signed"}));
    assert!(full["etag"].is_string());
}

#[tokio::test(flavor = "multi_thread")]
async fn set_from_an_argument_or_a_file_patch_and_rm() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let file = file_in_scratch(&stack, &cli).await;

    cli.run(&[
        "meta",
        "set",
        &file,
        "team.review",
        r#"{"owner":"ana","round":1}"#,
    ])
    .await
    .assert_ok();
    let patch = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(patch.path(), r#"{"round":2,"owner":null}"#).unwrap();
    let patched = cli
        .run(&[
            "meta",
            "patch",
            &file,
            "team.review",
            "--file",
            patch.path().to_str().unwrap(),
        ])
        .await;
    assert_eq!(patched.assert_ok().out, "{\n  \"round\": 2\n}\n");
    let get = cli
        .run(&["meta", "get", &file, "team.review", "--json"])
        .await;
    assert_eq!(get.assert_ok().json()["doc"], json!({"round": 2}));

    let removed = cli.run(&["meta", "rm", &file, "team.review"]).await;
    assert_eq!(
        removed.assert_ok().out,
        format!("removed team.review from {file}\n")
    );
    let gone = cli.run(&["meta", "get", &file, "team.review"]).await;
    assert_eq!(gone.exit, Exit::Failure, "{}", gone.err);
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_input_and_reserved_namespaces_change_nothing() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let file = file_in_scratch(&stack, &cli).await;

    let invalid = cli
        .run_with(
            &["meta", "set", &file, "legal.contract"],
            "{not json",
            false,
        )
        .await;
    assert_eq!(invalid.exit, Exit::Usage);
    assert!(
        invalid.err.contains("stdin is not valid JSON"),
        "{}",
        invalid.err
    );

    let reserved = cli.run(&["meta", "set", &file, "system.owner", "{}"]).await;
    assert_ne!(reserved.exit, Exit::Success, "{}", reserved.out);
    let get = cli.run(&["meta", "get", &file, "system.owner"]).await;
    assert_ne!(get.exit, Exit::Success);
}
