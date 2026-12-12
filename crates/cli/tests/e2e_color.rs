//! Styled output end to end (visual-refresh V4) against [`Stack::start`]: `--color always`
//! renders tables, panels and status words with SGR escape sequences; without it (the test's
//! streams are not terminals), with `--color never` and with `--json` the output is the plain
//! text, byte for byte.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod cli_support;

use cli_support::{Stack, scratch};
use rustdrive_cli::Exit;

const ESC: char = '\x1b';

#[tokio::test(flavor = "multi_thread")]
async fn color_always_styles_listings_and_auto_stays_plain() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let folder = scratch(&stack).await;
    let local = tempfile::tempdir().unwrap();
    let file = local.path().join("a.txt");
    std::fs::write(&file, "hello").unwrap();
    let remote = format!("drive:/{folder}/");
    cli.run(&["cp", file.to_str().unwrap(), &remote])
        .await
        .assert_ok();

    let plain = cli.run(&["ls", "-l", &remote]).await;
    plain.assert_ok();
    assert!(!plain.out.contains(ESC), "{:?}", plain.out);
    let never = cli.run(&["--color", "never", "ls", "-l", &remote]).await;
    assert_eq!(never.out, plain.out);

    let styled = cli.run(&["--color", "always", "ls", "-l", &remote]).await;
    styled.assert_ok();
    let header = styled.out.lines().next().unwrap_or_default();
    assert!(header.starts_with("\x1b[0;1mTYPE"), "{:?}", styled.out);
    assert!(styled.out.contains("5 B"), "human sizes: {:?}", styled.out);
    assert!(styled.out.contains("a.txt"), "{:?}", styled.out);

    let json = cli
        .run(&["--color", "always", "--json", "ls", &remote])
        .await;
    json.assert_ok();
    assert!(!json.out.contains(ESC), "JSON is never styled");
    assert_eq!(json.json()[0]["name"], "a.txt");
}

#[tokio::test(flavor = "multi_thread")]
async fn color_always_shows_whoami_as_a_panel() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let styled = cli.run(&["--color", "always", "whoami"]).await;
    styled.assert_ok();
    assert!(styled.out.contains("╭"), "{:?}", styled.out);
    assert!(styled.out.contains("\x1b[0;36muser"), "{:?}", styled.out);
    let plain = cli.run(&["whoami"]).await;
    assert!(plain.out.starts_with("user:         "), "{:?}", plain.out);
}

#[tokio::test(flavor = "multi_thread")]
async fn color_always_puts_a_red_prefix_on_errors() {
    let stack = Stack::start().await;
    let cli = stack.member();
    let missing = format!("drive:/{}/nope", scratch(&stack).await);
    let styled = cli.run(&["--color", "always", "ls", &missing]).await;
    assert_eq!(styled.exit, Exit::Failure);
    assert!(
        styled.err.starts_with("\x1b[0;1;31merror: \x1b[0m"),
        "{:?}",
        styled.err
    );
    let plain = cli.run(&["ls", &missing]).await;
    assert!(plain.err.starts_with("rustdrive: "), "{:?}", plain.err);
}
