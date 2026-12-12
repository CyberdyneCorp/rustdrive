//! `request create|list|close`: upload-only file requests on a folder (phase 2's
//! `/v1/folders/{id}/requests`).

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::file_requests::{
    CreateFileRequestRequest, CreatedFileRequest, FileRequest, UpdateFileRequestRequest,
};
use rustdrive_client::{Client, collect_all};
use time::OffsetDateTime;
use uuid::Uuid;

use super::{expiry, expiry_status, parse_id, when};
use crate::args::{RequestCloseArgs, RequestCommand, RequestCreateArgs};
use crate::exit::{Exit, Failure};
use crate::output::{Io, Output};
use crate::paths::RemotePath;
use crate::pretty::{self, Column, Line, Span, Tone};
use crate::session::{Connection, Context};

pub async fn run(
    command: RequestCommand,
    ctx: Context<'_>,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let output = ctx.output;
    let mut remote = ctx.connect().await?;
    match command {
        RequestCommand::Create(args) => create(&mut remote, args, output, io).await,
        RequestCommand::List(args) => list(&mut remote, &args.path, output, io).await,
        RequestCommand::Close(args) => close(&mut remote, args, output, io).await,
    }
}

async fn create(
    remote: &mut Connection,
    args: RequestCreateArgs,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let request = CreateFileRequestRequest {
        title: args.title,
        instructions: args.instructions,
        max_files: args.max_files,
        expires_at: expiry(args.expires)?,
        ..CreateFileRequestRequest::default()
    };
    let folder_id = remote.resolve(&args.folder).await?.id;
    let created = remote
        .client
        .create_file_request(folder_id, &request)
        .await?;
    output.show(
        io,
        &created,
        |c| format!("{}\nexpires: {}", c.url, when(c.request.expires_at)),
        created_panel,
    )
}

async fn list(
    remote: &mut Connection,
    folder: &RemotePath,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let folder_id = remote.resolve(folder).await?.id;
    let requests = requests_of(&remote.client, folder_id).await?;
    let now = OffsetDateTime::now_utc();
    output.show(
        io,
        &requests,
        |all| all.iter().map(describe).collect::<Vec<_>>().join("\n"),
        |all| {
            pretty::table(
                &COLUMNS,
                &all.iter().map(|r| row(r, now)).collect::<Vec<_>>(),
            )
        },
    )
}

/// Closes the request only when it is one of the folder's, so a mistyped folder never closes
/// another folder's request.
async fn close(
    remote: &mut Connection,
    args: RequestCloseArgs,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let request_id = parse_id("request", &args.request_id)?;
    let folder_id = remote.resolve(&args.folder).await?.id;
    let requests = requests_of(&remote.client, folder_id).await?;
    if !requests.iter().any(|r| r.id == request_id) {
        return Err(Failure::new(
            Exit::Failure,
            format!("{} has no file request {request_id}", args.folder),
        ));
    }
    let update = UpdateFileRequestRequest {
        closed: Some(true),
        ..UpdateFileRequestRequest::default()
    };
    let closed = remote
        .client
        .update_file_request(request_id, &update)
        .await?;
    output.show(
        io,
        &closed,
        |r| format!("closed: {}", describe(r)),
        |r| {
            pretty::line(vec![
                Span::status("closed"),
                Span::plain(" "),
                Span::new(format!("{:?}", r.title), Tone::Strong),
                Span::plain("  "),
                Span::muted(r.id.to_string()),
            ])
        },
    )
}

async fn requests_of(client: &Client, folder_id: Uuid) -> Result<Vec<FileRequest>, Failure> {
    Ok(collect_all(|page_token| {
        let query = PageQuery {
            page_size: None,
            page_token,
        };
        async move { client.list_file_requests(folder_id, &query).await }
    })
    .await?)
}

/// The columns of `request list` on a terminal.
const COLUMNS: [Column; 5] = [
    Column::left("ID"),
    Column::left("TITLE"),
    Column::left("EXPIRES"),
    Column::right("FILES"),
    Column::left("STATUS"),
];

/// `<id>  "<title>"  expires <when>  <n>[/<max>] files`, and when it was closed.
fn describe(request: &FileRequest) -> String {
    let files = files(request);
    let closed = request
        .closed_at
        .map_or_else(String::new, |at| format!("  closed {}", when(Some(at))));
    format!(
        "{}  {:?}  expires {}  {files} files{closed}",
        request.id,
        request.title,
        when(request.expires_at)
    )
}

fn row(request: &FileRequest, now: OffsetDateTime) -> Line {
    vec![
        Span::muted(request.id.to_string()),
        Span::new(request.title.clone(), Tone::Strong),
        Span::muted(when(request.expires_at)),
        Span::plain(files(request)),
        Span::status(status(request, now)),
    ]
}

/// The new request's URL and terms, in a panel.
fn created_panel(created: &CreatedFileRequest) -> Option<String> {
    pretty::panel(
        "file request",
        &[
            ("url", Span::new(created.url.clone(), Tone::Link)),
            (
                "title",
                Span::new(created.request.title.clone(), Tone::Strong),
            ),
            ("expires", Span::muted(when(created.request.expires_at))),
            ("files", Span::plain(files(&created.request))),
        ],
    )
}

/// `closed`, `expired`, `expiring` (within a week) or `open`.
fn status(request: &FileRequest, now: OffsetDateTime) -> &'static str {
    if request.closed_at.is_some() {
        "closed"
    } else {
        expiry_status(request.expires_at, now, "open")
    }
}

/// `<n>` or `<n>/<max>`.
fn files(request: &FileRequest) -> String {
    match request.max_files {
        Some(max) => format!("{}/{max}", request.upload_count),
        None => request.upload_count.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pretty::visible;

    fn request(closed: bool) -> FileRequest {
        let now = OffsetDateTime::UNIX_EPOCH;
        FileRequest {
            id: Uuid::nil(),
            folder_id: Uuid::nil(),
            title: "Receipts".into(),
            instructions: None,
            max_file_bytes: None,
            max_files: Some(10),
            max_total_bytes: None,
            allowed_mime_types: vec![],
            require_sign_in: false,
            expires_at: None,
            closed_at: closed.then_some(now),
            upload_count: 3,
            total_bytes: 0,
            created_by: "alice".into(),
            created_at: now,
        }
    }

    #[test]
    fn the_plain_line_is_unchanged() {
        assert_eq!(
            describe(&request(true)),
            format!(
                "{}  \"Receipts\"  expires never  3/10 files  closed 1970-01-01T00:00:00Z",
                Uuid::nil()
            )
        );
    }

    #[test]
    fn request_list_on_a_terminal_is_a_table() {
        let now = OffsetDateTime::UNIX_EPOCH;
        let rows = [row(&request(false), now), row(&request(true), now)];
        let id = Uuid::nil();
        assert_eq!(
            visible(&pretty::table(&COLUMNS, &rows).unwrap()),
            format!(
                "[1]ID                                    TITLE     EXPIRES  FILES  STATUS[/]\n\
                 [2]{id}[/]  [1]Receipts[/]  [2]never[/]     3/10  [1;32]open[/]\n\
                 [2]{id}[/]  [1]Receipts[/]  [2]never[/]     3/10  [1;31]closed[/]"
            )
        );
    }
}
