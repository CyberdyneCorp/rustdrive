//! `changes` end to end (phase 4b task 3.5): `--follow` stopped and restarted continues with no
//! gap and no duplicate, an expired cursor exits 5, `--resync` restarts at the feed's end, and
//! `--cursor` and `--drive`. `--follow` outlives access-token expiries on a quiet feed and exits
//! 3 only when refreshing yields no token the server accepts.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod sharing_harness;

use std::time::Duration;

use rustdrive_cli::Exit;
use sharing_harness::{Harness, Issuer, OWNER_TOKEN, User, unique};
use uuid::Uuid;

/// Long enough for a follower's first polls (it waits 1 s after a quiet one).
const FOLLOW_FOR: Duration = Duration::from_millis(2500);

/// How many printed lines name each of `ids`, in order.
fn counts(out: &str, ids: &[Uuid]) -> Vec<usize> {
    ids.iter()
        .map(|id| out.lines().filter(|l| l.contains(&id.to_string())).count())
        .collect()
}

async fn folders(h: &Harness, user: &User, parent: Uuid, n: usize) -> Vec<Uuid> {
    let mut ids = Vec::new();
    for _ in 0..n {
        ids.push(h.mkdir(user, parent, &unique("f")).await);
    }
    ids
}

async fn a_restarted_follow_has_no_gap_and_no_duplicate(h: &Harness) {
    let root = h.personal_root(&h.owner).await;
    // The first run starts at the feed's end and saves that cursor.
    let first = h.run(&h.owner, &["changes", "--drive", "drive"]).await;
    assert_eq!(first.exit, Exit::Success, "{first:?}");

    let before = folders(h, &h.owner, root, 3).await;
    let follow = ["changes", "--drive", "drive", "--follow"];
    let (exit, out, err) = h.run_for(&h.owner, &follow, FOLLOW_FOR).await;
    assert_eq!(exit, None, "still following: {err}");
    assert_eq!(counts(&out, &before), [1, 1, 1], "{out}");

    // Stopped; what happens meanwhile is printed by the next run, once, and nothing earlier.
    let after = folders(h, &h.owner, root, 2).await;
    let (_, out, _) = h.run_for(&h.owner, &follow, FOLLOW_FOR).await;
    assert_eq!(counts(&out, &after), [1, 1], "{out}");
    assert_eq!(counts(&out, &before), [0, 0, 0], "{out}");

    // The cursor is shared with one-shot runs: nothing of ours is left to print.
    let once = h.run(&h.owner, &["changes", "--drive", "drive"]).await;
    assert_eq!(counts(&once.out, &after), [0, 0], "{once:?}");
}

async fn follow_prints_json_lines(h: &Harness) {
    let root = h.personal_root(&h.owner).await;
    h.run(&h.owner, &["changes"]).await;
    let ids = folders(h, &h.owner, root, 2).await;
    let (_, out, _) = h
        .run_for(&h.owner, &["--json", "changes", "--follow"], FOLLOW_FOR)
        .await;
    let ours: Vec<serde_json::Value> = out
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|c| ids.iter().any(|id| c["fileId"] == id.to_string()))
        .collect();
    assert_eq!(ours.len(), 2, "{out}");
    assert!(ours.iter().all(|c| c["kind"] == "file.created"), "{out}");
}

async fn an_explicit_cursor_leaves_the_saved_one_alone(h: &Harness) {
    let root = h.personal_root(&h.owner).await;
    h.run(&h.owner, &["changes"]).await;
    let start = h.run(&h.owner, &["--json", "changes"]).await.json();
    let cursor = start["nextCursor"].as_str().unwrap().to_owned();
    let made = folders(h, &h.owner, root, 1).await;

    for _ in 0..2 {
        let page = h
            .run(&h.owner, &["--json", "changes", "--cursor", &cursor])
            .await;
        assert_eq!(page.exit, Exit::Success, "{page:?}");
        let doc = page.json();
        assert_eq!(counts(&doc["changes"].to_string(), &made), [1]);
        assert!(doc["nextCursor"].is_string());
    }
    // The saved cursor did not move: a plain run prints the change once, then never again.
    let saved = h.run(&h.owner, &["changes"]).await;
    assert_eq!(counts(&saved.out, &made), [1], "{saved:?}");
    let again = h.run(&h.owner, &["changes"]).await;
    assert_eq!(counts(&again.out, &made), [0], "{again:?}");
}

async fn a_drive_filter_keeps_its_own_cursor(h: &Harness) {
    let team = unique("feed");
    let team_root = h.team_drive(&team).await;
    let root = h.personal_root(&h.owner).await;
    let filtered = ["changes", "--drive", team.as_str()];
    h.run(&h.owner, &filtered).await;
    h.run(&h.owner, &["changes"]).await;

    let in_team = folders(h, &h.owner, team_root, 1).await;
    let personal = folders(h, &h.owner, root, 1).await;
    let team_feed = h.run(&h.owner, &filtered).await;
    assert_eq!(counts(&team_feed.out, &in_team), [1], "{team_feed:?}");
    assert_eq!(counts(&team_feed.out, &personal), [0], "{team_feed:?}");
    // The unfiltered feed's cursor did not move with the drive's.
    let all = h.run(&h.owner, &["changes"]).await;
    assert_eq!(
        counts(&all.out, &[in_team[0], personal[0]]),
        [1, 1],
        "{all:?}"
    );
}

on_both!(
    follow_restart,
    a_restarted_follow_has_no_gap_and_no_duplicate
);
on_both!(follow_json, follow_prints_json_lines);
on_both!(
    explicit_cursor,
    an_explicit_cursor_leaves_the_saved_one_alone
);
on_both!(drive_filter, a_drive_filter_keeps_its_own_cursor);

/// Moves the fakes' clock past the change feed's retention window.
fn expire_cursors(h: &Harness) {
    let world = h.world.as_ref().unwrap();
    let retention = world.services.settings.event_retention;
    world.clock.advance(retention + Duration::from_secs(1));
}

#[tokio::test]
async fn an_expired_cursor_is_exit_5_until_resync() {
    let h = Harness::fakes().await;
    h.run(&h.owner, &["changes"]).await;
    expire_cursors(&h);

    let expired = h.run(&h.owner, &["changes"]).await;
    assert_eq!(expired.exit, Exit::Gone, "{expired:?}");
    assert!(expired.err.contains("full resync is needed"), "{expired:?}");
    assert!(expired.err.contains("--resync"), "{expired:?}");
    let (exit, out, err) = h
        .run_for(&h.owner, &["changes", "--follow"], FOLLOW_FOR)
        .await;
    assert_eq!(exit, Some(Exit::Gone), "{err}");
    assert_eq!(out, "");
    let json = h.run(&h.owner, &["--json", "changes"]).await;
    let error: serde_json::Value = serde_json::from_str(&json.err).unwrap();
    assert_eq!(error["exitCode"], 5);
    assert_eq!(error["title"], "Gone");
    assert!(
        error["detail"].as_str().unwrap().contains("--resync"),
        "{error}"
    );

    let resynced = h.run(&h.owner, &["changes", "--resync"]).await;
    assert_eq!(resynced.exit, Exit::Success, "{resynced:?}");
    assert!(
        resynced.err.contains("restarted at the end"),
        "{resynced:?}"
    );
    assert_eq!(resynced.out, "");
    let root = h.personal_root(&h.owner).await;
    let made = folders(&h, &h.owner, root, 1).await;
    let next = h.run(&h.owner, &["changes"]).await;
    assert_eq!(next.exit, Exit::Success, "{next:?}");
    assert_eq!(counts(&next.out, &made), [1], "{next:?}");
}

#[tokio::test]
async fn follow_with_resync_continues_after_an_expired_cursor() {
    let h = Harness::fakes().await;
    let root = h.personal_root(&h.owner).await;
    h.run(&h.owner, &["changes"]).await;
    let missed = folders(&h, &h.owner, root, 1).await;
    expire_cursors(&h);

    let follow = ["changes", "--follow", "--resync"];
    let made = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        folders(&h, &h.owner, root, 1).await
    };
    let ((exit, out, err), made) = tokio::join!(h.run_for(&h.owner, &follow, FOLLOW_FOR), made);
    assert_eq!(exit, None, "still following: {err}");
    assert!(err.contains("restarted at the end"), "{err}");
    assert_eq!(counts(&out, &made), [1], "{out}");
    assert_eq!(counts(&out, &missed), [0], "{out}");
}

/// Expires the access token the CLI session holds now.
fn expire_token(h: &Harness, issuer: &Issuer) {
    h.tokens.as_ref().unwrap().revoke(&issuer.current());
}

#[tokio::test]
async fn follow_outlives_token_expiries_on_a_quiet_feed() {
    let h = Harness::fakes().await;
    let issuer = h.refreshable_session(&h.owner, OWNER_TOKEN).await;
    let root = h.personal_root(&h.owner).await;
    h.run(&h.owner, &["changes"]).await;

    // Two expiries with no change in between, then a change.
    let expire_then_change = async {
        for refresh in 1..=2 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            expire_token(&h, &issuer);
            issuer.wait_for_refreshes(refresh).await;
        }
        folders(&h, &h.owner, root, 1).await
    };
    let follow = h.run_for(&h.owner, &["changes", "--follow"], Duration::from_secs(5));
    let ((exit, out, err), made) = tokio::join!(follow, expire_then_change);
    assert_eq!(exit, None, "still following: {err}");
    assert_eq!(counts(&out, &made), [1], "{out}");
    assert_eq!(issuer.refreshes(), 2);
}

#[tokio::test]
async fn follow_exits_3_when_a_refresh_hands_back_the_refused_token() {
    let h = Harness::fakes().await;
    let issuer = h.refreshable_session(&h.owner, OWNER_TOKEN).await;
    h.run(&h.owner, &["changes"]).await;
    issuer.hand_back_the_same_token();

    let expire = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        expire_token(&h, &issuer);
    };
    let follow = h.run_for(&h.owner, &["changes", "--follow"], Duration::from_secs(5));
    let ((exit, out, err), ()) = tokio::join!(follow, expire);
    assert_eq!(exit, Some(Exit::Unauthenticated), "{err}");
    assert!(err.contains("rustdrive login"), "{err}");
    assert_eq!(out, "");
}

#[tokio::test]
async fn an_explicit_cursor_prints_the_next_one_on_stderr() {
    let h = Harness::fakes().await;
    let start = h.run(&h.owner, &["--json", "changes"]).await.json();
    let cursor = start["nextCursor"].as_str().unwrap();
    let page = h.run(&h.owner, &["changes", "--cursor", cursor]).await;
    assert_eq!(page.exit, Exit::Success, "{page:?}");
    let next = page
        .err
        .strip_prefix("next cursor: ")
        .expect("a cursor line");
    assert!(!next.trim().is_empty(), "{page:?}");
}
