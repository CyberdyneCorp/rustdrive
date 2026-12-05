//! `request create|list|close`: upload-only file requests on a folder (phase 2's
//! `/v1/folders/{id}/requests`).

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::file_requests::{
    CreateFileRequestRequest, FileRequest, UpdateFileRequestRequest,
};
use rustdrive_client::{Client, collect_all};
use uuid::Uuid;

use super::{expiry, parse_id, when};
use crate::args::{ClientGlobals, RequestCloseArgs, RequestCommand, RequestCreateArgs};
use crate::exit::{Exit, Failure};
use crate::output::{Io, Output};
use crate::paths::RemotePath;
use crate::remote::{Env, Remote, connect};

pub async fn run(
    command: RequestCommand,
    globals: &ClientGlobals,
    env: &Env,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let output = Output { json: globals.json };
    let mut remote = connect(globals, env).await?;
    match command {
        RequestCommand::Create(args) => create(&mut remote, args, output, io).await,
        RequestCommand::List(args) => list(&mut remote, &args.path, output, io).await,
        RequestCommand::Close(args) => close(&mut remote, args, output, io).await,
    }
}

async fn create(
    remote: &mut Remote,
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
    let folder_id = remote.resolve(&args.folder).await?;
    let created = remote
        .client
        .create_file_request(folder_id, &request)
        .await?;
    output.print(io, &created, |c| {
        format!("{}\nexpires: {}", c.url, when(c.request.expires_at))
    })
}

async fn list(
    remote: &mut Remote,
    folder: &RemotePath,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let folder_id = remote.resolve(folder).await?;
    let requests = requests_of(&remote.client, folder_id).await?;
    output.print(io, &requests, |all| {
        all.iter().map(describe).collect::<Vec<_>>().join("\n")
    })
}

/// Closes the request only when it is one of the folder's, so a mistyped folder never closes
/// another folder's request.
async fn close(
    remote: &mut Remote,
    args: RequestCloseArgs,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let request_id = parse_id("request", &args.request_id)?;
    let folder_id = remote.resolve(&args.folder).await?;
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
    output.print(io, &closed, |r| format!("closed: {}", describe(r)))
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

/// `<id>  "<title>"  expires <when>  <n>[/<max>] files`, and when it was closed.
fn describe(request: &FileRequest) -> String {
    let files = match request.max_files {
        Some(max) => format!("{}/{max}", request.upload_count),
        None => request.upload_count.to_string(),
    };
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
