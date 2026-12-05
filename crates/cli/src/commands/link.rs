//! `link create|list|revoke`: a node's share links (phase 2's `/v1/files/{id}/links`).

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::links::{CreateLinkRequest, LinkRole as ApiLinkRole, ShareLink};
use rustdrive_client::{Client, collect_all};
use uuid::Uuid;

use super::{expiry, parse_id, when};
use crate::args::{ClientGlobals, LinkCommand, LinkCreateArgs, LinkRevokeArgs, LinkRole};
use crate::exit::{Exit, Failure};
use crate::output::{Io, Output};
use crate::paths::RemotePath;
use crate::remote::{Env, Remote, connect};

pub async fn run(
    command: LinkCommand,
    globals: &ClientGlobals,
    env: &Env,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let output = Output { json: globals.json };
    let mut remote = connect(globals, env).await?;
    match command {
        LinkCommand::Create(args) => create(&mut remote, args, output, io).await,
        LinkCommand::List(args) => list(&mut remote, &args.path, output, io).await,
        LinkCommand::Revoke(args) => revoke(&mut remote, args, output, io).await,
    }
}

async fn create(
    remote: &mut Remote,
    args: LinkCreateArgs,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let password = if args.password_stdin {
        Some(read_password(io)?)
    } else {
        None
    };
    let request = CreateLinkRequest {
        role: api_role(args.role),
        expires_at: expiry(args.expires)?,
        password,
        max_downloads: args.max_downloads,
    };
    let file_id = remote.resolve(&args.path).await?;
    let created = remote.client.create_link(file_id, &request).await?;
    output.print(io, &created, |c| {
        format!("{}\nexpires: {}", c.url, when(c.link.expires_at))
    })
}

async fn list(
    remote: &mut Remote,
    path: &RemotePath,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let file_id = remote.resolve(path).await?;
    let links = links_of(&remote.client, file_id).await?;
    output.print(io, &links, |all| {
        all.iter().map(describe).collect::<Vec<_>>().join("\n")
    })
}

/// Revokes the link only when it belongs to the node `path` names, so a mistyped path never
/// revokes another node's link.
async fn revoke(
    remote: &mut Remote,
    args: LinkRevokeArgs,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let link_id = parse_id("link", &args.link_id)?;
    let file_id = remote.resolve(&args.path).await?;
    let links = links_of(&remote.client, file_id).await?;
    if !links.iter().any(|l| l.id == link_id) {
        return Err(Failure::new(
            Exit::Failure,
            format!("{} has no link {link_id}", args.path),
        ));
    }
    remote.client.revoke_link(link_id).await?;
    let revoked = serde_json::json!({ "revoked": link_id });
    output.print(io, &revoked, |_| format!("revoked link {link_id}"))
}

async fn links_of(client: &Client, file_id: Uuid) -> Result<Vec<ShareLink>, Failure> {
    Ok(collect_all(|page_token| {
        let query = PageQuery {
            page_size: None,
            page_token,
        };
        async move { client.list_links(file_id, &query).await }
    })
    .await?)
}

/// The whole of stdin without the trailing line break; an empty password is refused.
fn read_password(io: &mut Io<'_>) -> Result<String, Failure> {
    let mut password = String::new();
    io.input
        .read_to_string(&mut password)
        .map_err(|e| Failure::new(Exit::Failure, format!("cannot read the password: {e}")))?;
    let password = password.trim_end_matches(['\r', '\n']);
    if password.is_empty() {
        return Err(Failure::new(
            Exit::Usage,
            "--password-stdin read an empty password",
        ));
    }
    Ok(password.to_owned())
}

fn api_role(role: LinkRole) -> ApiLinkRole {
    match role {
        LinkRole::View => ApiLinkRole::View,
        LinkRole::Comment => ApiLinkRole::Comment,
        LinkRole::Edit => ApiLinkRole::Edit,
    }
}

/// `<id>  <role>  expires <when>  <n>[/<max>] downloads`, with the password and revocation.
fn describe(link: &ShareLink) -> String {
    let role = match link.role {
        ApiLinkRole::View => "view",
        ApiLinkRole::Comment => "comment",
        ApiLinkRole::Edit => "edit",
    };
    let downloads = match link.max_downloads {
        Some(max) => format!("{}/{max}", link.downloads),
        None => link.downloads.to_string(),
    };
    let mut parts = vec![
        link.id.to_string(),
        role.to_owned(),
        format!("expires {}", when(link.expires_at)),
        format!("{downloads} downloads"),
    ];
    if link.has_password {
        parts.push("password".to_owned());
    }
    if let Some(at) = link.revoked_at {
        parts.push(format!("revoked {}", when(Some(at))));
    }
    parts.join("  ")
}
