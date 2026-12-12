//! `share add|list|remove`: a node's permissions (phase 2's `/v1/files/{id}/permissions`).

use rustdrive_client::collect_all;
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::sharing::{
    CreatePermissionRequest, Permission, ShareRole, Subject, SubjectType,
};

use super::{parse_id, when};
use crate::args::{GrantRole, ShareAddArgs, ShareCommand, ShareRemoveArgs};
use crate::exit::Failure;
use crate::output::{Io, Output};
use crate::paths::RemotePath;
use crate::pretty::{self, Column, Line, Span, Tone};
use crate::session::{Connection, Context};

pub async fn run(command: ShareCommand, ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    let output = ctx.output;
    let mut remote = ctx.connect().await?;
    match command {
        ShareCommand::Add(args) => add(&mut remote, args, output, io).await,
        ShareCommand::List(args) => list(&mut remote, &args.path, output, io).await,
        ShareCommand::Remove(args) => remove(&mut remote, args, output, io).await,
    }
}

async fn add(
    remote: &mut Connection,
    args: ShareAddArgs,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let file_id = remote.resolve(&args.path).await?.id;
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
    output.show(
        io,
        &permission,
        |p| format!("granted {}: {}", args.path, describe(p)),
        |p| granted(&args.path, p),
    )
}

async fn list(
    remote: &mut Connection,
    path: &RemotePath,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let file_id = remote.resolve(path).await?.id;
    let client = &remote.client;
    let permissions = collect_all(|page_token| {
        let query = PageQuery {
            page_size: None,
            page_token,
        };
        async move { client.list_permissions(file_id, &query).await }
    })
    .await?;
    output.show(
        io,
        &permissions,
        |all| all.iter().map(describe).collect::<Vec<_>>().join("\n"),
        |all| pretty::table(&COLUMNS, &all.iter().map(row).collect::<Vec<_>>()),
    )
}

async fn remove(
    remote: &mut Connection,
    args: ShareRemoveArgs,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let permission_id = parse_id("permission", &args.permission_id)?;
    let file_id = remote.resolve(&args.path).await?.id;
    remote
        .client
        .delete_permission(file_id, permission_id)
        .await?;
    let removed = serde_json::json!({ "removed": permission_id });
    output.show(
        io,
        &removed,
        |_| format!("removed permission {permission_id} from {}", args.path),
        |_| {
            pretty::line(vec![
                Span::status("removed"),
                Span::plain(" permission "),
                Span::muted(permission_id.to_string()),
                Span::plain(format!(" from {}", args.path)),
            ])
        },
    )
}

fn share_role(role: GrantRole) -> ShareRole {
    match role {
        GrantRole::Viewer => ShareRole::Viewer,
        GrantRole::Commenter => ShareRole::Commenter,
        GrantRole::Editor => ShareRole::Editor,
    }
}

/// The columns of `share list` on a terminal.
const COLUMNS: [Column; 6] = [
    Column::left("ID"),
    Column::left("ROLE"),
    Column::left("SUBJECT"),
    Column::left("GRANTED"),
    Column::left("BY"),
    Column::left("INHERITED FROM"),
];

/// `<id>  <role>  <type>:<subject>`, and where an inherited permission comes from.
fn describe(p: &Permission) -> String {
    let inherited = p
        .inherited_from
        .map_or_else(String::new, |from| format!("  (inherited from {from})"));
    format!(
        "{}  {}  {}  granted {} by {}{inherited}",
        p.id,
        role(p),
        subject(p),
        when(Some(p.granted_at)),
        p.granted_by
    )
}

fn row(p: &Permission) -> Line {
    let inherited = p
        .inherited_from
        .map_or_else(|| Span::muted("-"), |from| Span::muted(from.to_string()));
    vec![
        Span::muted(p.id.to_string()),
        Span::new(role(p), Tone::Strong),
        Span::plain(subject(p)),
        Span::muted(when(Some(p.granted_at))),
        Span::plain(p.granted_by.clone()),
        inherited,
    ]
}

/// `granted <path>: <role> <subject>  <id>`, the status in green.
fn granted(path: &RemotePath, p: &Permission) -> Option<String> {
    pretty::line(vec![
        Span::status("granted"),
        Span::plain(" "),
        Span::new(path.to_string(), Tone::Strong),
        Span::plain(": "),
        Span::new(role(p), Tone::Strong),
        Span::plain(format!(" {}  ", subject(p))),
        Span::muted(p.id.to_string()),
    ])
}

/// `<type>:<subject>`.
fn subject(p: &Permission) -> String {
    let kind = match p.subject.kind {
        SubjectType::User => "user",
        SubjectType::Group => "group",
        SubjectType::Org => "org",
    };
    format!("{kind}:{}", p.subject.id)
}

fn role(p: &Permission) -> &'static str {
    match p.role {
        ShareRole::Viewer => "viewer",
        ShareRole::Commenter => "commenter",
        ShareRole::Editor => "editor",
        ShareRole::Owner => "owner",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pretty::visible;
    use time::OffsetDateTime;
    use uuid::Uuid;

    fn permission(inherited: bool) -> Permission {
        Permission {
            id: Uuid::nil(),
            subject: Subject {
                kind: SubjectType::User,
                id: "bob".into(),
            },
            role: ShareRole::Editor,
            inherited_from: inherited.then(|| Uuid::from_u128(1)),
            granted_by: "alice".into(),
            granted_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn the_plain_line_is_unchanged() {
        assert_eq!(
            describe(&permission(false)),
            format!(
                "{}  editor  user:bob  granted 1970-01-01T00:00:00Z by alice",
                Uuid::nil()
            )
        );
    }

    #[test]
    fn share_list_on_a_terminal_is_a_table() {
        let all = [permission(false), permission(true)];
        let text = pretty::table(&COLUMNS, &all.iter().map(row).collect::<Vec<_>>()).unwrap();
        let (id, from) = (Uuid::nil(), Uuid::from_u128(1));
        let at = "1970-01-01T00:00:00Z";
        assert_eq!(
            visible(&text),
            format!(
                "[1]ID                                    ROLE    SUBJECT   GRANTED               BY     INHERITED FROM[/]\n\
                 [2]{id}[/]  [1]editor[/]  user:bob  [2]{at}[/]  alice  [2]-[/]\n\
                 [2]{id}[/]  [1]editor[/]  user:bob  [2]{at}[/]  alice  [2]{from}[/]"
            )
        );
    }

    #[test]
    fn a_grant_is_green() {
        let text = granted(&RemotePath::personal_root(), &permission(false)).unwrap();
        assert_eq!(
            visible(&text),
            format!(
                "[1;32]granted[/] [1]drive:/[/]: [1]editor[/] user:bob  [2]{}[/]",
                Uuid::nil()
            )
        );
    }
}
