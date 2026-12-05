//! `share add|list|remove`: a node's permissions (phase 2's `/v1/files/{id}/permissions`).

use rustdrive_client::collect_all;
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::sharing::{
    CreatePermissionRequest, Permission, ShareRole, Subject, SubjectType,
};

use super::{parse_id, when};
use crate::args::{ClientGlobals, GrantRole, ShareAddArgs, ShareCommand, ShareRemoveArgs};
use crate::exit::Failure;
use crate::output::{Io, Output};
use crate::paths::RemotePath;
use crate::remote::{Env, Remote, connect};

pub async fn run(
    command: ShareCommand,
    globals: &ClientGlobals,
    env: &Env,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let output = Output { json: globals.json };
    let mut remote = connect(globals, env).await?;
    match command {
        ShareCommand::Add(args) => add(&mut remote, args, output, io).await,
        ShareCommand::List(args) => list(&mut remote, &args.path, output, io).await,
        ShareCommand::Remove(args) => remove(&mut remote, args, output, io).await,
    }
}

async fn add(
    remote: &mut Remote,
    args: ShareAddArgs,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let file_id = remote.resolve(&args.path).await?;
    let subject = match (args.user, args.group) {
        (Some(id), _) => Subject {
            kind: SubjectType::User,
            id,
        },
        (None, Some(id)) => Subject {
            kind: SubjectType::Group,
            id,
        },
        // `--everyone`: the caller's organization.
        (None, None) => Subject {
            kind: SubjectType::Org,
            id: remote.org()?.to_owned(),
        },
    };
    let request = CreatePermissionRequest {
        subject,
        role: share_role(args.role),
    };
    let permission = remote.client.create_permission(file_id, &request).await?;
    output.print(io, &permission, |p| {
        format!("granted {}: {}", args.path, describe(p))
    })
}

async fn list(
    remote: &mut Remote,
    path: &RemotePath,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let file_id = remote.resolve(path).await?;
    let client = &remote.client;
    let permissions = collect_all(|page_token| {
        let query = PageQuery {
            page_size: None,
            page_token,
        };
        async move { client.list_permissions(file_id, &query).await }
    })
    .await?;
    output.print(io, &permissions, |all| {
        all.iter().map(describe).collect::<Vec<_>>().join("\n")
    })
}

async fn remove(
    remote: &mut Remote,
    args: ShareRemoveArgs,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let permission_id = parse_id("permission", &args.permission_id)?;
    let file_id = remote.resolve(&args.path).await?;
    remote
        .client
        .delete_permission(file_id, permission_id)
        .await?;
    let removed = serde_json::json!({ "removed": permission_id });
    output.print(io, &removed, |_| {
        format!("removed permission {permission_id} from {}", args.path)
    })
}

fn share_role(role: GrantRole) -> ShareRole {
    match role {
        GrantRole::Viewer => ShareRole::Viewer,
        GrantRole::Commenter => ShareRole::Commenter,
        GrantRole::Editor => ShareRole::Editor,
    }
}

/// `<id>  <role>  <type>:<subject>`, and where an inherited permission comes from.
fn describe(p: &Permission) -> String {
    let kind = match p.subject.kind {
        SubjectType::User => "user",
        SubjectType::Group => "group",
        SubjectType::Org => "org",
    };
    let role = match p.role {
        ShareRole::Viewer => "viewer",
        ShareRole::Commenter => "commenter",
        ShareRole::Editor => "editor",
        ShareRole::Owner => "owner",
    };
    let inherited = p
        .inherited_from
        .map_or_else(String::new, |from| format!("  (inherited from {from})"));
    format!(
        "{}  {role}  {kind}:{}  granted {} by {}{inherited}",
        p.id,
        p.subject.id,
        when(Some(p.granted_at)),
        p.granted_by
    )
}
