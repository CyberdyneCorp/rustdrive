//! The transfer queue (task 3.2): uploads and downloads with per-item and total progress,
//! pause, resume and cancel.
//!
//! Transfers run one at a time, one chunk per command, so pausing is not sending the next chunk
//! and progress arrives with every chunk's reply. Uploads resume through the tus resume cache
//! shared with `rustdrive cp`: starting (or resuming) an upload asks the server's offset, so an
//! upload interrupted by a restart continues where the server is. The unfinished transfers are
//! saved after every change of the set, and a restarted TUI shows them as paused.

use termite::Node;
use uuid::Uuid;

use crate::cmd::Cmd as RootCmd;
use crate::keys::Action;
use crate::msg::Msg as RootMsg;
use crate::remote::{Direction, Remote, RemoteError, RemoteResult, Step, Transfer};
use crate::screens::ScreenId;
use crate::screens::browser::human_size;

/// Characters of a name before it is cut.
const NAME_WIDTH: usize = 16;
/// Cells of a progress bar.
const BAR_WIDTH: u64 = 10;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    pub items: Vec<Item>,
    pub cursor: usize,
    /// The saved queue was asked for (once per session).
    pub loaded: bool,
    /// A transfer that just finished, for the root to refresh the browser pane showing its
    /// destination. The root takes it after every queue message.
    pub landed: Option<Transfer>,
    next_id: ItemId,
}

/// Identifies an item within a session, so replies find it after others are added.
pub type ItemId = u64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: ItemId,
    pub transfer: Transfer,
    /// Bytes transferred so far.
    pub done: u64,
    pub status: Status,
    /// The server's upload, once started in this session.
    pub upload: Option<Uuid>,
    /// A command for this item is running.
    pub busy: bool,
    /// The offset an interrupted transfer continued from.
    pub resumed_from: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Queued,
    Running,
    Paused,
    Failed(RemoteError),
    Done,
    Cancelled,
}

impl Status {
    fn finished(&self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Action(Action),
    Failed(RemoteError),
    /// Load the transfers a previous run left unfinished.
    Start,
    /// Queue a transfer (the root sends it for the browser's copy key).
    Add(Transfer),
    Loaded(Vec<Transfer>),
    /// The queue was saved.
    Saved,
    Reply {
        item: ItemId,
        reply: Reply,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// The transfer (re)started: the server's upload, if one, and the offset to continue from.
    Started {
        upload: Option<Uuid>,
        offset: u64,
    },
    Step(Step),
    Failed(RemoteError),
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load,
    Save(Vec<Transfer>),
    Start {
        item: ItemId,
        transfer: Transfer,
    },
    Chunk {
        item: ItemId,
        transfer: Transfer,
        upload: Option<Uuid>,
        offset: u64,
    },
    Cancel {
        item: ItemId,
        transfer: Transfer,
        upload: Option<Uuid>,
    },
}

pub fn update(state: &mut State, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Action(action) => on_action(state, action),
        Msg::Failed(_) | Msg::Saved => Vec::new(),
        Msg::Start if state.loaded => Vec::new(),
        Msg::Start => {
            state.loaded = true;
            vec![RootCmd::Queue(Cmd::Load)]
        }
        Msg::Add(transfer) => add(state, transfer),
        Msg::Loaded(transfers) => {
            for transfer in transfers {
                if !state.has(&transfer) {
                    state.push(transfer, Status::Paused);
                }
            }
            Vec::new()
        }
        Msg::Reply { item, reply } => on_reply(state, item, reply),
    }
}

impl State {
    /// Clears the queue for a new session. Item numbers move on, so a reply still in flight
    /// finds no item.
    pub fn forget(&mut self) {
        *self = Self {
            next_id: self.next_id,
            ..Self::default()
        };
    }

    /// The unfinished item copying the same file the same way, if any.
    fn has(&self, transfer: &Transfer) -> bool {
        self.items.iter().any(|item| {
            !item.status.finished()
                && item.transfer.direction == transfer.direction
                && item.transfer.local == transfer.local
                && item.transfer.remote == transfer.remote
        })
    }

    fn push(&mut self, transfer: Transfer, status: Status) {
        self.next_id += 1;
        self.items.push(Item {
            id: self.next_id,
            transfer,
            done: 0,
            status,
            upload: None,
            busy: false,
            resumed_from: None,
        });
    }

    fn item(&mut self, id: ItemId) -> Option<&mut Item> {
        self.items.iter_mut().find(|item| item.id == id)
    }

    /// The unfinished transfers, as saved between runs.
    fn unfinished(&self) -> Vec<Transfer> {
        let items = self.items.iter().filter(|item| !item.status.finished());
        items.map(|item| item.transfer.clone()).collect()
    }

    fn save(&self) -> RootCmd {
        RootCmd::Queue(Cmd::Save(self.unfinished()))
    }
}

fn add(state: &mut State, transfer: Transfer) -> Vec<RootCmd> {
    if state.has(&transfer) {
        return Vec::new();
    }
    state.push(transfer, Status::Queued);
    let mut cmds = vec![state.save()];
    cmds.extend(schedule(state));
    cmds
}

/// Starts the first queued item unless one is running.
fn schedule(state: &mut State) -> Vec<RootCmd> {
    if state
        .items
        .iter()
        .any(|item| item.status == Status::Running)
    {
        return Vec::new();
    }
    let Some(item) = state.items.iter_mut().find(|i| i.status == Status::Queued) else {
        return Vec::new();
    };
    item.status = Status::Running;
    // A chunk still running from before a pause continues the item when it answers.
    if item.busy {
        return Vec::new();
    }
    item.busy = true;
    let cmd = match item.upload {
        Some(upload) => Cmd::Chunk {
            item: item.id,
            transfer: item.transfer.clone(),
            upload: Some(upload),
            offset: item.done,
        },
        None => Cmd::Start {
            item: item.id,
            transfer: item.transfer.clone(),
        },
    };
    vec![RootCmd::Queue(cmd)]
}

fn on_reply(state: &mut State, id: ItemId, reply: Reply) -> Vec<RootCmd> {
    let Some(item) = state.item(id) else {
        return Vec::new();
    };
    item.busy = false;
    if item.status == Status::Cancelled {
        return Vec::new();
    }
    match reply {
        Reply::Started { upload, offset } => {
            item.upload = upload;
            item.done = offset;
            item.resumed_from = (offset > 0).then_some(offset);
            next_chunk(item)
        }
        Reply::Step(step) => {
            item.done = step.offset;
            if !step.complete {
                return next_chunk(item);
            }
            item.status = Status::Done;
            let transfer = item.transfer.clone();
            state.landed = Some(transfer);
            let mut cmds = vec![state.save()];
            cmds.extend(schedule(state));
            cmds
        }
        Reply::Failed(error) => {
            item.status = Status::Failed(error.clone());
            // Resuming asks the server's offset again rather than trusting this one.
            item.upload = None;
            let mut cmds = vec![RootCmd::Fail {
                screen: ScreenId::Queue,
                error,
            }];
            cmds.extend(schedule(state));
            cmds
        }
        Reply::Cancelled => Vec::new(),
    }
}

/// The next chunk of a running item; a paused one waits.
fn next_chunk(item: &mut Item) -> Vec<RootCmd> {
    if item.status != Status::Running {
        return Vec::new();
    }
    item.busy = true;
    vec![RootCmd::Queue(Cmd::Chunk {
        item: item.id,
        transfer: item.transfer.clone(),
        upload: item.upload,
        offset: item.done,
    })]
}

fn on_action(state: &mut State, action: Action) -> Vec<RootCmd> {
    let last = state.items.len().saturating_sub(1);
    match action {
        Action::Down => state.cursor = (state.cursor + 1).min(last),
        Action::Up => state.cursor = state.cursor.saturating_sub(1),
        Action::Top => state.cursor = 0,
        Action::Bottom => state.cursor = last,
        Action::PauseResume => return pause_or_resume(state),
        Action::Cancel => return cancel(state),
        _ => {}
    }
    Vec::new()
}

fn pause_or_resume(state: &mut State) -> Vec<RootCmd> {
    let Some(item) = state.items.get_mut(state.cursor) else {
        return Vec::new();
    };
    match item.status {
        Status::Running | Status::Queued => {
            item.status = Status::Paused;
            schedule(state)
        }
        Status::Paused | Status::Failed(_) => {
            item.status = Status::Queued;
            schedule(state)
        }
        Status::Done | Status::Cancelled => Vec::new(),
    }
}

fn cancel(state: &mut State) -> Vec<RootCmd> {
    let Some(item) = state.items.get_mut(state.cursor) else {
        return Vec::new();
    };
    if item.status.finished() {
        return Vec::new();
    }
    item.status = Status::Cancelled;
    let discard = Cmd::Cancel {
        item: item.id,
        transfer: item.transfer.clone(),
        upload: item.upload,
    };
    let mut cmds = vec![RootCmd::Queue(discard), state.save()];
    cmds.extend(schedule(state));
    cmds
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> RootMsg {
    let (item, result) = match cmd {
        Cmd::Load => {
            return match remote.load_queue().await {
                Ok(transfers) => RootMsg::Queue(Msg::Loaded(transfers)),
                Err(error) => failed(error),
            };
        }
        Cmd::Save(transfers) => {
            return match remote.save_queue(transfers).await {
                Ok(()) => RootMsg::Queue(Msg::Saved),
                Err(error) => failed(error),
            };
        }
        Cmd::Start { item, transfer } => (item, start(remote, &transfer).await),
        Cmd::Chunk {
            item,
            transfer,
            upload,
            offset,
        } => (item, chunk(remote, &transfer, upload, offset).await),
        Cmd::Cancel {
            item,
            transfer,
            upload,
        } => (item, discard(remote, &transfer, upload).await),
    };
    let reply = result.unwrap_or_else(Reply::Failed);
    RootMsg::Queue(Msg::Reply { item, reply })
}

fn failed(error: RemoteError) -> RootMsg {
    RootMsg::Failed {
        screen: ScreenId::Queue,
        error,
    }
}

async fn start(remote: &dyn Remote, t: &Transfer) -> RemoteResult<Reply> {
    Ok(match t.direction {
        Direction::Upload => {
            let upload = remote.start_upload(&t.local, t.remote, &t.name).await?;
            Reply::Started {
                upload: Some(upload.id),
                offset: upload.offset,
            }
        }
        Direction::Download => Reply::Started {
            upload: None,
            offset: remote.start_download(t.remote, &t.local).await?,
        },
    })
}

async fn chunk(
    remote: &dyn Remote,
    t: &Transfer,
    upload: Option<Uuid>,
    offset: u64,
) -> RemoteResult<Reply> {
    let step = match (t.direction, upload) {
        (Direction::Upload, Some(upload)) => remote.upload_chunk(&t.local, upload, offset).await?,
        (Direction::Upload, None) => {
            return Err(RemoteError::Protocol {
                message: "an upload chunk without an upload".into(),
            });
        }
        (Direction::Download, _) => {
            remote
                .download_chunk(t.remote, &t.local, offset, t.size)
                .await?
        }
    };
    Ok(Reply::Step(step))
}

async fn discard(remote: &dyn Remote, t: &Transfer, upload: Option<Uuid>) -> RemoteResult<Reply> {
    match (t.direction, upload) {
        (Direction::Upload, Some(upload)) => remote.cancel_upload(upload).await?,
        (Direction::Upload, None) => {}
        (Direction::Download, _) => remote.cancel_download(&t.local).await?,
    }
    Ok(Reply::Cancelled)
}

pub fn view(state: &State) -> Node {
    let base = ScreenId::Queue.key_base();
    let mut rows = vec![Node::label(base + 1, summary(state))];
    if state.items.is_empty() {
        rows.push(Node::label(
            base + 2,
            "No transfers. Press c in the browser to copy the selected file.",
        ));
    }
    rows.extend(state.items.iter().enumerate().map(|(index, item)| {
        let line = row(item, index == state.cursor);
        Node::label(base + 10 + index as u64, line)
    }));
    Node::column(base, rows)
}

/// `Transfers: 3 (1 running) | 40% of 5.0 KiB`: total progress over the items not cancelled.
fn summary(state: &State) -> String {
    if state.items.is_empty() {
        return "Transfers: none".into();
    }
    let counted = state.items.iter().filter(|i| i.status != Status::Cancelled);
    let (done, size) = counted.fold((0, 0), |(done, size), item| {
        (done + item.done, size + item.transfer.size)
    });
    let running = state.items.iter().filter(|i| i.status == Status::Running);
    format!(
        "Transfers: {} ({} running) | {}% of {}",
        state.items.len(),
        running.count(),
        percent(done, size),
        human_size(size)
    )
}

fn row(item: &Item, selected: bool) -> String {
    let cursor = if selected { '>' } else { ' ' };
    let direction = match item.transfer.direction {
        Direction::Upload => "up",
        Direction::Download => "down",
    };
    let name = cut(&item.transfer.name);
    let pct = percent(item.done, item.transfer.size);
    let size = human_size(item.transfer.size);
    let resumed = item
        .resumed_from
        .map(|offset| format!(" (resumed at {})", human_size(offset)))
        .unwrap_or_default();
    format!(
        "{cursor} {direction:<4} {name:<NAME_WIDTH$} {} {pct:>3}% {size:>9}  {}{resumed}",
        bar(item.done, item.transfer.size),
        status_text(&item.status)
    )
}

fn status_text(status: &Status) -> String {
    match status {
        Status::Queued => "queued".into(),
        Status::Running => "running".into(),
        Status::Paused => "paused".into(),
        Status::Failed(error) => format!("failed: {error}"),
        Status::Done => "done".into(),
        Status::Cancelled => "cancelled".into(),
    }
}

/// Whole percent, truncated; an empty transfer is complete.
fn percent(done: u64, size: u64) -> u64 {
    if size == 0 {
        return 100;
    }
    u64::try_from(u128::from(done.min(size)) * 100 / u128::from(size)).unwrap_or(100)
}

/// `[####------]`.
fn bar(done: u64, size: u64) -> String {
    let filled = percent(done, size) * BAR_WIDTH / 100;
    let filled = usize::try_from(filled).unwrap_or(0);
    let empty = usize::try_from(BAR_WIDTH).unwrap_or(0) - filled;
    format!("[{}{}]", "#".repeat(filled), "-".repeat(empty))
}

fn cut(name: &str) -> String {
    if name.chars().count() <= NAME_WIDTH {
        return name.to_owned();
    }
    let mut short: String = name.chars().take(NAME_WIDTH - 1).collect();
    short.push('~');
    short
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn upload(name: &str, size: u64) -> Transfer {
        Transfer {
            direction: Direction::Upload,
            name: name.into(),
            size,
            local: PathBuf::from("/home/me").join(name),
            remote: Uuid::from_u128(1),
        }
    }

    fn reply(item: ItemId, reply: Reply) -> Msg {
        Msg::Reply { item, reply }
    }

    fn step(offset: u64, complete: bool) -> Reply {
        Reply::Step(Step { offset, complete })
    }

    fn started(offset: u64) -> Reply {
        Reply::Started {
            upload: Some(Uuid::from_u128(50)),
            offset,
        }
    }

    fn statuses(state: &State) -> Vec<Status> {
        state.items.iter().map(|i| i.status.clone()).collect()
    }

    fn chunk_of(cmds: &[RootCmd]) -> Option<(ItemId, u64)> {
        cmds.iter().find_map(|cmd| match cmd {
            RootCmd::Queue(Cmd::Chunk { item, offset, .. }) => Some((*item, *offset)),
            _ => None,
        })
    }

    #[test]
    fn transfers_queue_and_run_one_at_a_time() {
        let mut state = State::default();
        let cmds = update(&mut state, Msg::Add(upload("a", 10)));
        assert!(matches!(cmds[0], RootCmd::Queue(Cmd::Save(ref saved)) if saved.len() == 1));
        assert!(matches!(
            cmds[1],
            RootCmd::Queue(Cmd::Start { item: 1, .. })
        ));
        let cmds = update(&mut state, Msg::Add(upload("b", 10)));
        assert_eq!(cmds.len(), 1, "only saved: {cmds:?}");
        assert_eq!(statuses(&state), [Status::Running, Status::Queued]);
        assert_eq!(
            update(&mut state, Msg::Add(upload("a", 10))),
            [],
            "already queued"
        );
    }

    #[test]
    fn a_running_upload_sends_chunk_after_chunk_until_done() {
        let mut state = State::default();
        update(&mut state, Msg::Add(upload("a", 10)));
        update(&mut state, Msg::Add(upload("b", 4)));
        assert_eq!(
            chunk_of(&update(&mut state, reply(1, started(0)))),
            Some((1, 0))
        );
        assert_eq!(
            chunk_of(&update(&mut state, reply(1, step(6, false)))),
            Some((1, 6))
        );
        assert_eq!(state.items[0].done, 6);
        assert!(view_text(&state).contains("60%"));
        let cmds = update(&mut state, reply(1, step(10, true)));
        assert_eq!(statuses(&state), [Status::Done, Status::Running]);
        assert_eq!(state.landed.as_ref().map(|t| t.name.as_str()), Some("a"));
        assert!(matches!(cmds[0], RootCmd::Queue(Cmd::Save(ref saved)) if saved.len() == 1));
        assert!(matches!(
            cmds[1],
            RootCmd::Queue(Cmd::Start { item: 2, .. })
        ));
    }

    #[test]
    fn pausing_stops_after_the_running_chunk_and_resuming_continues_it() {
        let mut state = State::default();
        update(&mut state, Msg::Add(upload("a", 10)));
        update(&mut state, reply(1, started(0)));
        // Space while the first chunk runs: its reply sends nothing more.
        update(&mut state, Msg::Action(Action::PauseResume));
        assert_eq!(statuses(&state), [Status::Paused]);
        assert_eq!(update(&mut state, reply(1, step(4, false))), []);
        let cmds = update(&mut state, Msg::Action(Action::PauseResume));
        assert_eq!(chunk_of(&cmds), Some((1, 4)), "continues in this session");
        assert_eq!(statuses(&state), [Status::Running]);
    }

    #[test]
    fn resuming_before_the_running_chunk_answers_sends_no_second_chunk() {
        let mut state = State::default();
        update(&mut state, Msg::Add(upload("a", 10)));
        update(&mut state, reply(1, started(0)));
        update(&mut state, Msg::Action(Action::PauseResume));
        assert_eq!(update(&mut state, Msg::Action(Action::PauseResume)), []);
        assert_eq!(
            chunk_of(&update(&mut state, reply(1, step(4, false)))),
            Some((1, 4))
        );
    }

    #[test]
    fn a_denied_write_fails_the_item_and_the_next_one_starts() {
        let mut state = State::default();
        update(&mut state, Msg::Add(upload("a", 10)));
        update(&mut state, Msg::Add(upload("b", 10)));
        let denied = RemoteError::Forbidden {
            message: "you can only read this folder".into(),
        };
        let cmds = update(&mut state, reply(1, Reply::Failed(denied.clone())));
        assert_eq!(
            cmds[0],
            RootCmd::Fail {
                screen: ScreenId::Queue,
                error: denied.clone(),
            }
        );
        assert!(matches!(
            cmds[1],
            RootCmd::Queue(Cmd::Start { item: 2, .. })
        ));
        assert_eq!(statuses(&state), [Status::Failed(denied), Status::Running]);
        assert_eq!(state.items[0].done, 0, "nothing was uploaded");
        assert!(view_text(&state).contains("failed: permission denied: you can only read"));
    }

    #[test]
    fn a_failed_item_resumes_by_asking_the_server_again() {
        let mut state = State::default();
        update(&mut state, Msg::Add(upload("a", 10)));
        update(&mut state, reply(1, started(0)));
        update(&mut state, reply(1, step(4, false)));
        let lost = RemoteError::Unreachable {
            message: "connection reset".into(),
        };
        update(&mut state, reply(1, Reply::Failed(lost)));
        let cmds = update(&mut state, Msg::Action(Action::PauseResume));
        assert!(matches!(
            cmds[..],
            [RootCmd::Queue(Cmd::Start { item: 1, .. })]
        ));
        update(&mut state, reply(1, started(4)));
        assert_eq!(state.items[0].resumed_from, Some(4));
        assert!(view_text(&state).contains("(resumed at 4 B)"));
    }

    #[test]
    fn cancelling_discards_the_upload_and_ignores_late_replies() {
        let mut state = State::default();
        update(&mut state, Msg::Add(upload("a", 10)));
        update(&mut state, Msg::Add(upload("b", 10)));
        update(&mut state, reply(1, started(0)));
        let cmds = update(&mut state, Msg::Action(Action::Cancel));
        assert!(matches!(
            cmds[0],
            RootCmd::Queue(Cmd::Cancel {
                item: 1,
                upload: Some(_),
                ..
            })
        ));
        assert!(matches!(cmds[1], RootCmd::Queue(Cmd::Save(ref saved)) if saved.len() == 1));
        assert!(matches!(
            cmds[2],
            RootCmd::Queue(Cmd::Start { item: 2, .. })
        ));
        assert_eq!(update(&mut state, reply(1, step(4, false))), []);
        assert_eq!(state.items[0].status, Status::Cancelled);
        assert_eq!(update(&mut state, Msg::Action(Action::Cancel)), []);
    }

    #[test]
    fn a_restart_shows_saved_transfers_as_paused() {
        let mut state = State::default();
        assert_eq!(update(&mut state, Msg::Start), [RootCmd::Queue(Cmd::Load)]);
        assert_eq!(update(&mut state, Msg::Start), [], "loaded once");
        update(&mut state, Msg::Add(upload("a", 10)));
        update(
            &mut state,
            Msg::Loaded(vec![upload("a", 10), upload("b", 20)]),
        );
        assert_eq!(statuses(&state), [Status::Running, Status::Paused]);
        let text = view_text(&state);
        assert!(
            text.contains("b                [----------]   0%      20 B  paused"),
            "{text}"
        );
    }

    #[test]
    fn the_summary_totals_every_item_but_cancelled_ones() {
        let mut state = State::default();
        assert_eq!(summary(&state), "Transfers: none");
        update(&mut state, Msg::Add(upload("a", 10)));
        update(&mut state, Msg::Add(upload("b", 30)));
        update(&mut state, reply(1, started(0)));
        update(&mut state, reply(1, step(10, true)));
        assert!(view_text(&state).starts_with("Transfers: 2 (1 running) | 25% of 40 B"));
        assert_eq!(percent(0, 0), 100);
        assert_eq!(bar(3, 10), "[###-------]");
        assert_eq!(cut("a-very-long-file-name.bin"), "a-very-long-fil~");
    }

    fn view_text(state: &State) -> String {
        let mut lines = vec![summary(state)];
        lines.extend(state.items.iter().map(|item| row(item, false)));
        lines.join("\n")
    }
}
