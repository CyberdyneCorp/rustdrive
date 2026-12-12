//! The activity feed: change-feed events on nodes the caller reads, newest first, with
//! `file_request.upload_received` shown as notifications.
//!
//! It polls through [`Remote::next_activity`] (decision D-4c.5) from the first time the page
//! is shown until the session ends. Each batch is committed (the cursor persisted) only after
//! it is on screen, together with the request for the next one, so a restart resumes after the
//! last batch shown: nothing is skipped. A failed poll is retried after [`RETRY`], doubling up
//! to [`MAX_RETRY`] (or the server's `Retry-After`, when longer) while failures repeat; errors a
//! retry cannot fix stop the feed until the page is shown again. An ended session stops it, and
//! its late replies are dropped.

use std::time::Duration;

use termite::Node;

use crate::cmd::Cmd as RootCmd;
use crate::keys::Action;
use crate::msg::Msg as RootMsg;
use crate::remote::{ActivityBatch, FeedEvent, Remote, RemoteError};
use crate::screens::ScreenId;
use crate::screens::search::{human_size, timestamp};

/// The wait before polling again after a failure.
pub const RETRY: Duration = Duration::from_secs(5);

/// The longest wait between retries while failures repeat.
pub const MAX_RETRY: Duration = Duration::from_secs(60);

/// Events kept on screen; older ones drop off.
pub const MAX_EVENTS: usize = 200;

/// Rows shown at once; the list scrolls to keep the selection in view.
const VISIBLE: usize = 12;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// Newest first.
    pub events: Vec<FeedEvent>,
    pub cursor: usize,
    /// The running polling chain, if any.
    pub polling: Option<u64>,
    /// Numbers polling chains, so the replies of an earlier one are recognised.
    pub generation: u64,
    /// The last batch shown is not committed yet.
    pub uncommitted: bool,
    /// The feed's cursor expired once, so some activity is missing.
    pub missed: bool,
    /// Failed polls since the last batch arrived.
    pub failures: u32,
}

impl State {
    /// Clears the feed for a new session. The generation is kept, so the next chain gets a new
    /// number and the replies of the old session's chain stay stale.
    pub fn forget(&mut self) {
        *self = Self {
            generation: self.generation,
            ..Self::default()
        };
    }

    fn next(&self, generation: u64, wait: Duration) -> Vec<RootCmd> {
        vec![RootCmd::Activity(Cmd::Next {
            generation,
            commit: self.uncommitted,
            wait,
        })]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Action(Action),
    /// The root has shown a failure of this screen; poll again later.
    Failed(RemoteError),
    /// Start polling, unless a chain already runs. Sent when the page is shown.
    Start,
    /// The answer of chain `generation`, applied only if that chain still runs.
    Reply {
        generation: u64,
        result: Result<ActivityBatch, RemoteError>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    /// After `wait`, commit the batch shown last (when `commit`), then fetch the next one.
    Next {
        generation: u64,
        commit: bool,
        wait: Duration,
    },
}

pub fn update(state: &mut State, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Start if state.polling.is_none() => {
            state.generation += 1;
            state.failures = 0;
            state.polling = Some(state.generation);
            state.next(state.generation, Duration::ZERO)
        }
        Msg::Reply { generation, result } if state.polling == Some(generation) => match result {
            Ok(batch) => {
                state.failures = 0;
                show(state, batch);
                state.next(generation, Duration::ZERO)
            }
            // The root shows it and hands it back as `Msg::Failed`.
            Err(error) => vec![RootCmd::Fail {
                screen: ScreenId::Activity,
                error,
            }],
        },
        Msg::Failed(error) => on_failed(state, &error),
        Msg::Action(action) => {
            on_action(state, action);
            Vec::new()
        }
        Msg::Start | Msg::Reply { .. } => Vec::new(),
    }
}

/// Polls again after a wait that grows while failures repeat, or stops the feed when retrying
/// cannot help, so a lasting error is not shown again every few seconds.
fn on_failed(state: &mut State, error: &RemoteError) -> Vec<RootCmd> {
    let Some(generation) = state.polling else {
        return Vec::new();
    };
    if !retryable(error) {
        state.polling = None;
        return Vec::new();
    }
    let wait = retry_wait(error, state.failures);
    state.failures = state.failures.saturating_add(1);
    state.next(generation, wait)
}

/// A refusal, a client-side error (such as an unwritable cursor file) or another 4xx answer
/// stays the same on every retry.
fn retryable(error: &RemoteError) -> bool {
    !matches!(
        error,
        RemoteError::Forbidden { .. }
            | RemoteError::Protocol { .. }
            | RemoteError::Rejected {
                status: 400..=499,
                ..
            }
    )
}

/// [`RETRY`] doubled for each earlier failure, at most [`MAX_RETRY`], or the server's
/// `Retry-After` when it asks for longer.
fn retry_wait(error: &RemoteError, failures: u32) -> Duration {
    let backoff = RETRY
        .saturating_mul(2_u32.saturating_pow(failures))
        .min(MAX_RETRY);
    match error {
        RemoteError::Unavailable {
            retry_after: Some(after),
        }
        | RemoteError::RateLimited {
            retry_after: Some(after),
        } => backoff.max(*after),
        _ => backoff,
    }
}

fn show(state: &mut State, batch: ActivityBatch) {
    state.missed |= batch.missed;
    state.uncommitted = !batch.events.is_empty();
    let shown = state.events.len();
    let mut events: Vec<FeedEvent> = batch.events.into_iter().rev().collect();
    let added = events.len();
    events.append(&mut state.events);
    events.truncate(MAX_EVENTS);
    state.events = events;
    // At the top the selection follows the newest event; further down it stays on its event
    // while new ones arrive above it.
    if shown > 0 && state.cursor > 0 {
        state.cursor = (state.cursor + added).min(state.events.len() - 1);
    }
}

fn on_action(state: &mut State, action: Action) {
    let last = state.events.len().saturating_sub(1);
    match action {
        Action::Down => state.cursor = (state.cursor + 1).min(last),
        Action::Up => state.cursor = state.cursor.saturating_sub(1),
        Action::Top => state.cursor = 0,
        Action::Bottom => state.cursor = last,
        _ => {}
    }
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> RootMsg {
    let Cmd::Next {
        generation,
        commit,
        wait,
    } = cmd;
    if !wait.is_zero() {
        tokio::time::sleep(wait).await;
    }
    let committed = if commit {
        remote.commit_activity().await
    } else {
        Ok(())
    };
    let result = match committed {
        Ok(()) => remote.next_activity().await,
        Err(error) => Err(error),
    };
    RootMsg::Activity(Msg::Reply { generation, result })
}

pub fn view(state: &State) -> Node {
    let base = ScreenId::Activity.key_base();
    let mut rows = Vec::new();
    if state.missed {
        rows.push(
            Node::label(
                base + 1,
                "Some activity was missed: the feed's cursor had expired.",
            )
            .class("warning"),
        );
    }
    if state.events.is_empty() {
        rows.push(Node::label(base + 2, "No activity yet."));
    }
    let first = (state.cursor + 1).saturating_sub(VISIBLE);
    let shown = state.events.iter().enumerate().skip(first).take(VISIBLE);
    rows.extend(shown.map(|(index, event)| {
        let node = Node::label(base + 10 + index as u64, row(event, index == state.cursor));
        if event.upload.is_some() {
            node.class("warning")
        } else {
            node
        }
    }));
    Node::column(base, rows)
}

fn row(event: &FeedEvent, selected: bool) -> String {
    let cursor = if selected { ">" } else { " " };
    let at = timestamp(event.at);
    let name = event.name.as_deref().unwrap_or("");
    let text = if let Some(upload) = &event.upload {
        let unverified = if upload.verified { "" } else { " (unverified)" };
        format!(
            "Upload received: {name} ({}) from {}{unverified}",
            human_size(upload.size),
            upload.uploader
        )
    } else {
        let actor = event
            .actor
            .as_deref()
            .map_or_else(String::new, |a| format!("  by {a}"));
        format!("{:<20} {name}{actor}", event.kind)
    };
    format!("{cursor} {at}  {text}").trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::fake::FakeRemote;
    use crate::remote::fake::feed::{change, upload_received};

    fn names(state: &State) -> Vec<&str> {
        state
            .events
            .iter()
            .filter_map(|e| e.name.as_deref())
            .collect()
    }

    #[allow(
        clippy::unnecessary_wraps,
        reason = "builds the `result` of a reply, which is a `Result`"
    )]
    fn batch(events: Vec<FeedEvent>) -> Result<ActivityBatch, RemoteError> {
        Ok(ActivityBatch {
            events,
            missed: false,
            ..ActivityBatch::default()
        })
    }

    fn next(generation: u64, commit: bool, wait: Duration) -> Vec<RootCmd> {
        vec![RootCmd::Activity(Cmd::Next {
            generation,
            commit,
            wait,
        })]
    }

    /// Runs the screen's commands against `fake` until the feed is drained (an empty batch).
    async fn poll(state: &mut State, fake: &FakeRemote, mut cmds: Vec<RootCmd>) {
        while let Some(RootCmd::Activity(cmd)) = cmds.pop() {
            let RootMsg::Activity(msg) = run(cmd, fake).await else {
                panic!("an activity reply");
            };
            let drained = matches!(&msg, Msg::Reply { result: Ok(b), .. } if b.events.is_empty());
            cmds = update(state, msg);
            if drained {
                return;
            }
        }
    }

    #[test]
    fn showing_the_page_starts_one_chain() {
        let mut state = State::default();
        assert_eq!(
            update(&mut state, Msg::Start),
            next(1, false, Duration::ZERO)
        );
        assert!(update(&mut state, Msg::Start).is_empty(), "already polling");
    }

    #[test]
    fn a_batch_is_shown_newest_first_and_committed_with_the_next_request() {
        let mut state = State::default();
        update(&mut state, Msg::Start);
        let cmds = update(
            &mut state,
            Msg::Reply {
                generation: 1,
                result: batch(vec![
                    change("file.created", "a", 1),
                    change("file.created", "b", 2),
                ]),
            },
        );
        assert_eq!(names(&state), ["b", "a"]);
        assert_eq!(cmds, next(1, true, Duration::ZERO));
        // An empty batch has nothing to commit.
        let cmds = update(
            &mut state,
            Msg::Reply {
                generation: 1,
                result: batch(Vec::new()),
            },
        );
        assert_eq!(cmds, next(1, false, Duration::ZERO));
    }

    #[tokio::test]
    async fn a_restart_resumes_after_the_last_batch_shown_without_gaps() {
        let fake = FakeRemote::default();
        fake.push_activity(change("file.created", "one", 1));
        let mut first = State::default();
        let start = update(&mut first, Msg::Start);
        poll(&mut first, &fake, start).await;
        assert_eq!(names(&first), ["one"]);

        // "two" is fetched and shown, then the TUI quits before the commit goes out.
        fake.push_activity(change("file.created", "two", 2));
        let RootMsg::Activity(reply) = run(
            Cmd::Next {
                generation: 1,
                commit: false,
                wait: Duration::ZERO,
            },
            &fake,
        )
        .await
        else {
            panic!("an activity reply");
        };
        update(&mut first, reply);
        assert_eq!(names(&first), ["two", "one"]);
        fake.push_activity(change("file.created", "three", 3));

        let mut second = State::default();
        let start = update(&mut second, Msg::Start);
        poll(&mut second, &fake, start).await;
        assert_eq!(
            names(&second),
            ["three", "two"],
            "nothing after the commit is lost"
        );

        // Once committed, a third session starts after everything shown.
        fake.push_activity(change("file.created", "four", 4));
        let mut third = State::default();
        let start = update(&mut third, Msg::Start);
        poll(&mut third, &fake, start).await;
        assert_eq!(names(&third), ["four"]);
    }

    #[test]
    fn a_failure_is_retried_later_and_keeps_the_feed() {
        let mut state = State::default();
        update(&mut state, Msg::Start);
        update(
            &mut state,
            Msg::Reply {
                generation: 1,
                result: batch(vec![change("file.created", "a", 1)]),
            },
        );
        let unavailable = RemoteError::Unavailable { retry_after: None };
        let cmds = update(
            &mut state,
            Msg::Reply {
                generation: 1,
                result: Err(unavailable.clone()),
            },
        );
        assert_eq!(
            cmds,
            [RootCmd::Fail {
                screen: ScreenId::Activity,
                error: unavailable.clone()
            }]
        );
        // The batch shown may not be committed yet, so the retry commits it first.
        assert_eq!(
            update(&mut state, Msg::Failed(unavailable)),
            next(1, true, RETRY)
        );
        assert_eq!(names(&state), ["a"], "nothing is hidden");
    }

    fn failing(state: &mut State, error: RemoteError) -> Vec<RootCmd> {
        update(state, Msg::Failed(error))
    }

    #[test]
    fn repeated_failures_back_off_and_a_batch_resets_the_wait() {
        let mut state = State::default();
        update(&mut state, Msg::Start);
        let unreachable = || RemoteError::Unreachable {
            message: "down".into(),
        };
        let waits: Vec<_> = (0..6).map(|_| failing(&mut state, unreachable())).collect();
        let secs = |s| next(1, false, Duration::from_secs(s));
        assert_eq!(
            waits,
            [secs(5), secs(10), secs(20), secs(40), secs(60), secs(60)]
        );
        let reply = Msg::Reply {
            generation: 1,
            result: batch(Vec::new()),
        };
        update(&mut state, reply);
        assert_eq!(failing(&mut state, unreachable()), secs(5));
    }

    #[test]
    fn a_longer_retry_after_from_the_server_is_honoured() {
        let mut state = State::default();
        update(&mut state, Msg::Start);
        let limited = RemoteError::RateLimited {
            retry_after: Some(Duration::from_secs(30)),
        };
        assert_eq!(
            failing(&mut state, limited),
            next(1, false, Duration::from_secs(30))
        );
        let soon = RemoteError::Unavailable {
            retry_after: Some(Duration::from_secs(1)),
        };
        assert_eq!(
            failing(&mut state, soon),
            next(1, false, Duration::from_secs(10)),
            "never sooner than the backoff"
        );
    }

    #[test]
    fn errors_a_retry_cannot_fix_stop_the_feed_until_it_is_shown_again() {
        for error in [
            RemoteError::Forbidden {
                message: "no".into(),
            },
            RemoteError::Protocol {
                message: "cannot write the cursor file".into(),
            },
            RemoteError::Rejected {
                status: 400,
                message: "bad cursor".into(),
            },
        ] {
            let mut state = State::default();
            update(&mut state, Msg::Start);
            assert_eq!(failing(&mut state, error), [] as [RootCmd; 0]);
            assert_eq!(state.polling, None);
            assert_eq!(
                update(&mut state, Msg::Start),
                next(2, false, Duration::ZERO)
            );
        }
    }

    #[test]
    fn an_ended_session_drops_the_old_chains_replies() {
        let mut state = State::default();
        update(&mut state, Msg::Start);
        state.forget();
        let late = Msg::Reply {
            generation: 1,
            result: batch(vec![change("file.created", "old", 1)]),
        };
        assert_eq!(update(&mut state, late.clone()), [] as [RootCmd; 0]);
        assert_eq!(
            update(&mut state, Msg::Failed(RemoteError::NotFound)),
            [] as [RootCmd; 0]
        );
        // The next session's chain has a new number, so the old reply stays stale.
        assert_eq!(
            update(&mut state, Msg::Start),
            next(2, false, Duration::ZERO)
        );
        update(&mut state, late);
        assert_eq!(state.events, [] as [FeedEvent; 0]);
    }

    #[test]
    fn the_selection_stays_on_its_event_and_old_events_drop_off() {
        let mut state = State::default();
        update(&mut state, Msg::Start);
        let many = (0..i64::try_from(MAX_EVENTS).unwrap())
            .map(|n| change("file.created", "x", n))
            .collect();
        update(
            &mut state,
            Msg::Reply {
                generation: 1,
                result: batch(many),
            },
        );
        update(&mut state, Msg::Action(Action::Down));
        update(
            &mut state,
            Msg::Reply {
                generation: 1,
                result: batch(vec![change("file.created", "new", 999)]),
            },
        );
        assert_eq!(state.events.len(), MAX_EVENTS);
        assert_eq!((state.cursor, names(&state)[0]), (2, "new"));
    }

    #[test]
    fn rows_read_as_notifications_or_changes() {
        let upload = upload_received("receipts.pdf", "Dana", 182_000, 90);
        assert_eq!(
            row(&upload, true),
            "> 2026-01-01 01:30  Upload received: receipts.pdf (177.7 KiB) from Dana (unverified)"
        );
        assert_eq!(
            row(&change("file.renamed", "plan.md", 0), false),
            "  2026-01-01 00:00  file.renamed         plan.md  by alice"
        );
    }

    #[test]
    fn a_missed_stretch_is_remembered() {
        let mut state = State::default();
        update(&mut state, Msg::Start);
        let missed = Ok(ActivityBatch {
            events: Vec::new(),
            missed: true,
            ..ActivityBatch::default()
        });
        update(
            &mut state,
            Msg::Reply {
                generation: 1,
                result: missed,
            },
        );
        assert!(state.missed);
    }
}
