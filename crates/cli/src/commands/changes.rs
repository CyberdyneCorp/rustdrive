//! `changes [--follow] [--drive D] [--cursor C] [--resync]`: the change feed (`/v1/changes`).
//!
//! Without `--cursor`, the command continues from the cursor saved for the organization (and
//! drive) under the state directory, and saves the cursor after what it printed, so the next
//! run, or a restarted `--follow`, continues with no gap and no duplicate (decision C12; the
//! polling and backoff are `rustdrive_client::follow`). The first run starts at the feed's end.
//! `--cursor` starts after an explicit cursor: a one-shot run then leaves the saved cursor
//! alone (scripts pass back the `nextCursor` it prints with `--json`; without it, `next cursor: <c>`
//! goes to stderr), and `--follow` saves from there.
//!
//! A cursor older than the retention window exits 5; `--resync` restarts at the feed's end
//! instead, saying so on stderr.

use rustdrive_client::Client;
use rustdrive_client::follow::{CursorFile, FollowError, Follower};
use rustdrive_client::plain_text::escape_json;
use rustdrive_client::types::changes::{Change, ListChangesQuery};
use serde::Serialize;
use uuid::Uuid;

use super::when;
use crate::args::ChangesArgs;
use crate::exit::{Exit, Failure};
use crate::output::{Io, Output};
use crate::pretty::{self, Span, Tone};
use crate::session::{Connection, Context, Environment};

/// What a one-shot run prints with `--json`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChangesPage {
    changes: Vec<Change>,
    next_cursor: String,
}

pub async fn run(args: ChangesArgs, ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    let mut remote = ctx.connect().await?;
    let drive_id = match &args.drive {
        Some(name) => Some(remote.drive(name).await?.id),
        None => None,
    };
    let tenant = remote.me().await?.tenant_id.to_string();
    let file = cursor_file(ctx.env, &tenant, drive_id)?;
    let output = ctx.output;
    if args.follow {
        if let Some(cursor) = &args.cursor {
            file.save(cursor).map_err(|e| cursor_failure(&e))?;
        }
        let follow = Follow {
            file,
            drive_id,
            resync: args.resync,
            output,
        };
        follow.run(remote, io).await
    } else {
        let feed = Feed {
            client: &remote.client,
            drive_id,
            resync: args.resync,
        };
        once(&feed, &file, args.cursor, output, io).await
    }
}

/// The cursor file of `tenant` (and the drive, when the feed is filtered to one): the client's
/// default name, under [`Environment::state`] when the caller set one.
fn cursor_file(
    env: &Environment,
    tenant: &str,
    drive_id: Option<Uuid>,
) -> Result<CursorFile, Failure> {
    let label = drive_id.map(|id| id.to_string());
    if let Some(dir) = &env.state {
        return Ok(CursorFile::in_dir(dir, tenant, label.as_deref()));
    }
    CursorFile::default_for(tenant, label.as_deref()).ok_or_else(|| {
        Failure::new(
            Exit::Failure,
            "no home directory to keep the change-feed cursor in",
        )
    })
}

/// The feed a one-shot run reads.
struct Feed<'a> {
    client: &'a Client,
    drive_id: Option<Uuid>,
    resync: bool,
}

impl Feed<'_> {
    /// Every change after `cursor` up to the feed's end, and the cursor after them.
    async fn read(&self, mut cursor: String) -> Result<ChangesPage, FollowError> {
        let mut changes = Vec::new();
        loop {
            let query = ListChangesQuery {
                cursor,
                drive_id: self.drive_id,
                page_size: None,
            };
            let page = self.client.list_changes(&query).await?;
            changes.extend(page.changes);
            cursor = page.next_cursor;
            if page.up_to_date {
                return Ok(ChangesPage {
                    changes,
                    next_cursor: cursor,
                });
            }
        }
    }

    /// Like [`Feed::read`]; an expired cursor restarts at the feed's end with `--resync`.
    async fn read_or_resync(
        &self,
        cursor: String,
        io: &mut Io<'_>,
    ) -> Result<ChangesPage, Failure> {
        match self.read(cursor).await {
            Err(FollowError::CursorExpired) if self.resync => {
                resync_notice(io);
                let cursor = self.client.start_cursor().await?.cursor;
                Ok(ChangesPage {
                    changes: Vec::new(),
                    next_cursor: cursor,
                })
            }
            other => other.map_err(follow_failure),
        }
    }
}

async fn once(
    feed: &Feed<'_>,
    file: &CursorFile,
    explicit: Option<String>,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let saved = explicit.is_none();
    let cursor = match explicit {
        Some(cursor) => cursor,
        None => saved_or_start(feed.client, file).await?,
    };
    let page = feed.read_or_resync(cursor, io).await?;
    if output.json {
        output.print(io, &page, |_| String::new())?;
    } else {
        for change in &page.changes {
            write_line(io, &human(change, output))?;
        }
    }
    if saved {
        file.save(&page.next_cursor)
            .map_err(|e| cursor_failure(&e))?;
    } else if !output.json {
        // Nothing saved it: say where to continue from.
        let _ = writeln!(io.err, "next cursor: {}", page.next_cursor);
    }
    Ok(())
}

/// The saved cursor, or the feed's end (saved at once) on the first run.
async fn saved_or_start(client: &Client, file: &CursorFile) -> Result<String, Failure> {
    if let Some(cursor) = file.load().map_err(|e| cursor_failure(&e))? {
        return Ok(cursor);
    }
    let start = client.start_cursor().await?.cursor;
    file.save(&start).map_err(|e| cursor_failure(&e))?;
    Ok(start)
}

/// A `--follow` run.
struct Follow {
    file: CursorFile,
    drive_id: Option<Uuid>,
    resync: bool,
    output: Output,
}

impl Follow {
    /// Prints changes as they arrive until an error ends it. Each batch is committed right
    /// after it is printed and flushed, with no await in between: a run dropped at an await
    /// (as the tests stop it) loses and repeats nothing, and a process killed between the two
    /// (Ctrl-C) repeats at most that last batch on restart.
    ///
    /// A 401 (the access token expired, or the server stopped accepting it) refreshes the
    /// token and continues from the saved cursor, as often as tokens expire; it ends with exit
    /// 3 only when the session cannot produce a token the server accepts.
    async fn run(&self, mut remote: Connection, io: &mut Io<'_>) -> Result<(), Failure> {
        let mut follower = self.start(remote.client.clone()).await?;
        loop {
            match follower.next_batch().await {
                Ok(batch) => {
                    print_batch(&batch, self.output, io)?;
                    follower.commit().map_err(follow_failure)?;
                }
                Err(FollowError::CursorExpired) if self.resync => {
                    resync_notice(io);
                    follower.resync().await.map_err(follow_failure)?;
                }
                Err(FollowError::Api(e)) if e.status() == Some(401) => {
                    remote.reauthenticate().await?;
                    follower = self.start(remote.client.clone()).await?;
                }
                Err(e) => return Err(follow_failure(e)),
            }
        }
    }

    async fn start(&self, client: Client) -> Result<Follower, Failure> {
        Follower::start(client, self.file.clone(), self.drive_id)
            .await
            .map_err(follow_failure)
    }
}

/// One line per change: compact JSON with `--json`, else [`line`].
fn print_batch(batch: &[Change], output: Output, io: &mut Io<'_>) -> Result<(), Failure> {
    for change in batch {
        let text = if output.json {
            let json = serde_json::to_string(change)
                .map_err(|e| Failure::new(Exit::Failure, format!("cannot encode JSON: {e}")))?;
            escape_json(&json)
        } else {
            human(change, output)
        };
        write_line(io, &text)?;
    }
    Ok(())
}

/// [`line`], styled when stdout is.
fn human(change: &Change, output: Output) -> String {
    let styled = output.styling.stdout.then(|| styled_line(change)).flatten();
    styled.unwrap_or_else(|| line(change))
}

/// [`line`] with the time and IDs dim, the kind colored and the name bold.
fn styled_line(change: &Change) -> Option<String> {
    let file = change
        .file_id
        .map_or_else(|| "-".to_owned(), |id| id.to_string());
    let kind = change.kind.clone();
    let tone = kind_tone(&kind);
    let mut spans = vec![
        Span::muted(when(Some(change.at))),
        Span::plain("  "),
        Span::new(kind, tone),
        Span::plain("  "),
        Span::muted(file),
        Span::plain(format!("  {}", change.actor.as_deref().unwrap_or("-"))),
    ];
    if let Some(name) = change.fields.get("name").and_then(|n| n.as_str()) {
        spans.push(Span::plain("  "));
        spans.push(Span::new(name, Tone::Strong));
    }
    pretty::line(spans)
}

/// Green for what appeared, red for what went away, cyan for the rest.
fn kind_tone(kind: &str) -> Tone {
    let verb = kind.rsplit('.').next().unwrap_or(kind);
    match verb {
        "created" | "restored" | "uploaded" => Tone::Good,
        "deleted" | "trashed" | "revoked" | "purged" => Tone::Bad,
        _ => Tone::Key,
    }
}

/// `<at>  <kind>  <file ID>  <actor>`, and the node's name when the change carries one.
fn line(change: &Change) -> String {
    let file = change
        .file_id
        .map_or_else(|| "-".to_owned(), |id| id.to_string());
    let actor = change.actor.as_deref().unwrap_or("-");
    let mut text = format!(
        "{}  {}  {file}  {actor}",
        when(Some(change.at)),
        change.kind
    );
    if let Some(name) = change.fields.get("name").and_then(|n| n.as_str()) {
        text.push_str("  ");
        text.push_str(name);
    }
    text
}

fn write_line(io: &mut Io<'_>, text: &str) -> Result<(), Failure> {
    writeln!(io.out, "{text}")
        .and_then(|()| io.out.flush())
        .map_err(|e| Failure::new(Exit::Failure, format!("cannot write the output: {e}")))
}

fn resync_notice(io: &mut Io<'_>) {
    // A notice only: nothing better to do when stderr is gone.
    let _ = writeln!(
        io.err,
        "rustdrive: the change-feed cursor had expired; restarted at the end of the feed \
         (changes in between were not printed)"
    );
}

fn follow_failure(error: FollowError) -> Failure {
    match error {
        FollowError::CursorExpired => Failure::new(
            Exit::Gone,
            "the change-feed cursor has expired; a full resync is needed \
             (run again with --resync to restart at the end of the feed)",
        ),
        FollowError::Cursor(e) => cursor_failure(&e),
        FollowError::Api(e) => Failure::from(e),
    }
}

fn cursor_failure(error: &std::io::Error) -> Failure {
    Failure::new(
        Exit::Failure,
        format!("cannot keep the change-feed cursor: {error}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(fields: &serde_json::Value) -> Change {
        serde_json::from_value(serde_json::json!({
            "kind": "file.created", "fileId": "00000000-0000-0000-0000-000000000001",
            "driveId": null, "actor": "alice", "at": "2026-12-05T10:00:00Z", "fields": fields
        }))
        .unwrap()
    }

    #[test]
    fn a_followed_change_escapes_hidden_characters_in_its_json() {
        let change = change(&serde_json::json!({"name": "\u{202e}fdp.exe\u{9b}2J"}));
        let (mut out, mut err, mut input) = (Vec::new(), Vec::new(), std::io::empty());
        let mut io = Io {
            out: &mut out,
            err: &mut err,
            input: &mut input,
            interactive: false,
        };
        let output = Output {
            json: true,
            ..Output::default()
        };
        print_batch(std::slice::from_ref(&change), output, &mut io).unwrap();
        let printed = String::from_utf8(out).unwrap();
        assert!(printed.contains(r"\u202efdp.exe\u009b2J"), "{printed:?}");
        assert_eq!(serde_json::from_str::<Change>(&printed).unwrap(), change);
    }

    #[test]
    fn a_change_line_names_time_kind_file_actor_and_name() {
        assert_eq!(
            line(&change(&serde_json::json!({"name": "q3.pdf"}))),
            "2026-12-05T10:00:00Z  file.created  00000000-0000-0000-0000-000000000001  alice  q3.pdf"
        );
        assert!(line(&change(&serde_json::json!({}))).ends_with("alice"));
    }

    #[test]
    fn a_styled_change_line_colors_the_kind() {
        let text = styled_line(&change(&serde_json::json!({"name": "q3.pdf"}))).unwrap();
        assert_eq!(
            crate::pretty::visible(&text),
            "[2]2026-12-05T10:00:00Z[/]  [1;32]file.created[/]  \
             [2]00000000-0000-0000-0000-000000000001[/]  alice  [1]q3.pdf[/]"
        );
        assert_eq!(kind_tone("file.trashed"), Tone::Bad);
        assert_eq!(kind_tone("file.moved"), Tone::Key);
        let plain = Output::default();
        assert_eq!(
            human(&change(&serde_json::json!({})), plain),
            line(&change(&serde_json::json!({})))
        );
    }

    #[test]
    fn an_expired_cursor_is_exit_5_and_says_how_to_resync() {
        let failure = follow_failure(FollowError::CursorExpired);
        assert_eq!(failure.exit.code(), 5);
        assert!(failure.message.contains("--resync"), "{failure}");
    }

    #[test]
    fn cursor_files_go_under_the_state_directory_when_one_is_set() {
        let env = Environment {
            state: Some("/tmp/state".into()),
            ..Environment::from_os()
        };
        let drive = Uuid::from_u128(7);
        let file = cursor_file(&env, "t-1", Some(drive)).unwrap();
        assert_eq!(
            file.path(),
            std::path::Path::new(&format!("/tmp/state/cursor-t-1-{drive}"))
        );
    }
}
