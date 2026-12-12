//! `link create|list|revoke`: a node's share links (phase 2's `/v1/files/{id}/links`).

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::links::{
    CreateLinkRequest, CreatedShareLink, LinkRole as ApiLinkRole, ShareLink,
};
use rustdrive_client::{Client, collect_all};
use time::OffsetDateTime;
use uuid::Uuid;

use super::{expiry, expiry_status, parse_id, when};
use crate::args::{LinkCommand, LinkCreateArgs, LinkRevokeArgs, LinkRole};
use crate::exit::{Exit, Failure};
use crate::output::{Io, Output};
use crate::paths::RemotePath;
use crate::pretty::{self, Column, Line, Span, Tone};
use crate::session::{Connection, Context};

pub async fn run(command: LinkCommand, ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    let output = ctx.output;
    let mut remote = ctx.connect().await?;
    match command {
        LinkCommand::Create(args) => create(&mut remote, args, output, io).await,
        LinkCommand::List(args) => list(&mut remote, &args.path, output, io).await,
        LinkCommand::Revoke(args) => revoke(&mut remote, args, output, io).await,
    }
}

async fn create(
    remote: &mut Connection,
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
    let file_id = remote.resolve(&args.path).await?.id;
    let created = remote.client.create_link(file_id, &request).await?;
    output.show(
        io,
        &created,
        |c| format!("{}\nexpires: {}", c.url, when(c.link.expires_at)),
        created_panel,
    )
}

async fn list(
    remote: &mut Connection,
    path: &RemotePath,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let file_id = remote.resolve(path).await?.id;
    let links = links_of(&remote.client, file_id).await?;
    let now = OffsetDateTime::now_utc();
    output.show(
        io,
        &links,
        |all| all.iter().map(describe).collect::<Vec<_>>().join("\n"),
        |all| {
            pretty::table(
                &COLUMNS,
                &all.iter().map(|l| row(l, now)).collect::<Vec<_>>(),
            )
        },
    )
}

/// Revokes the link only when it belongs to the node `path` names, so a mistyped path never
/// revokes another node's link.
async fn revoke(
    remote: &mut Connection,
    args: LinkRevokeArgs,
    output: Output,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let link_id = parse_id("link", &args.link_id)?;
    let file_id = remote.resolve(&args.path).await?.id;
    let links = links_of(&remote.client, file_id).await?;
    if !links.iter().any(|l| l.id == link_id) {
        return Err(Failure::new(
            Exit::Failure,
            format!("{} has no link {link_id}", args.path),
        ));
    }
    remote.client.revoke_link(link_id).await?;
    let revoked = serde_json::json!({ "revoked": link_id });
    output.show(
        io,
        &revoked,
        |_| format!("revoked link {link_id}"),
        |_| {
            pretty::line(vec![
                Span::status("revoked"),
                Span::plain(" link "),
                Span::muted(link_id.to_string()),
            ])
        },
    )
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

/// The columns of `link list` on a terminal.
const COLUMNS: [Column; 6] = [
    Column::left("ID"),
    Column::left("ROLE"),
    Column::left("EXPIRES"),
    Column::right("DOWNLOADS"),
    Column::left("PASSWORD"),
    Column::left("STATUS"),
];

/// `<id>  <role>  expires <when>  <n>[/<max>] downloads`, with the password and revocation.
fn describe(link: &ShareLink) -> String {
    let mut parts = vec![
        link.id.to_string(),
        role(link).to_owned(),
        format!("expires {}", when(link.expires_at)),
        format!("{} downloads", downloads(link)),
    ];
    if link.has_password {
        parts.push("password".to_owned());
    }
    if let Some(at) = link.revoked_at {
        parts.push(format!("revoked {}", when(Some(at))));
    }
    parts.join("  ")
}

fn row(link: &ShareLink, now: OffsetDateTime) -> Line {
    let password = if link.has_password { "yes" } else { "-" };
    vec![
        Span::muted(link.id.to_string()),
        Span::new(role(link), Tone::Strong),
        Span::muted(when(link.expires_at)),
        Span::plain(downloads(link)),
        Span::plain(password),
        Span::status(status(link, now)),
    ]
}

/// The new link's URL and terms, in a panel.
fn created_panel(created: &CreatedShareLink) -> Option<String> {
    let password = if created.link.has_password {
        "yes"
    } else {
        "no"
    };
    pretty::panel(
        "share link",
        &[
            ("url", Span::new(created.url.clone(), Tone::Link)),
            ("role", Span::new(role(&created.link), Tone::Strong)),
            ("expires", Span::muted(when(created.link.expires_at))),
            ("downloads", Span::plain(downloads(&created.link))),
            ("password", Span::plain(password)),
        ],
    )
}

/// `revoked`, `expired`, `expiring` (within a week) or `active`.
fn status(link: &ShareLink, now: OffsetDateTime) -> &'static str {
    if link.revoked_at.is_some() {
        "revoked"
    } else {
        expiry_status(link.expires_at, now, "active")
    }
}

/// `<n>` or `<n>/<max>`.
fn downloads(link: &ShareLink) -> String {
    match link.max_downloads {
        Some(max) => format!("{}/{max}", link.downloads),
        None => link.downloads.to_string(),
    }
}

fn role(link: &ShareLink) -> &'static str {
    match link.role {
        ApiLinkRole::View => "view",
        ApiLinkRole::Comment => "comment",
        ApiLinkRole::Edit => "edit",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pretty::{strip, visible};

    fn link(expires_in_days: Option<i64>, revoked: bool) -> ShareLink {
        let now = OffsetDateTime::UNIX_EPOCH;
        ShareLink {
            id: Uuid::nil(),
            file_id: Uuid::nil(),
            role: ApiLinkRole::View,
            expires_at: expires_in_days.map(|d| now + time::Duration::days(d)),
            has_password: revoked,
            max_downloads: revoked.then_some(5),
            downloads: 2,
            created_by: "alice".into(),
            created_at: now,
            revoked_at: revoked.then_some(now),
        }
    }

    #[test]
    fn the_plain_line_is_unchanged() {
        assert_eq!(
            describe(&link(None, true)),
            format!(
                "{}  view  expires never  2/5 downloads  password  revoked 1970-01-01T00:00:00Z",
                Uuid::nil()
            )
        );
    }

    #[test]
    fn link_list_on_a_terminal_colors_the_status() {
        let now = OffsetDateTime::UNIX_EPOCH;
        let links = [
            link(None, false),
            link(Some(3), false),
            link(Some(-1), false),
            link(None, true),
        ];
        let rows: Vec<Line> = links.iter().map(|l| row(l, now)).collect();
        let text = visible(&pretty::table(&COLUMNS, &rows).unwrap());
        let printed: Vec<&str> = text.lines().collect();
        assert_eq!(
            printed[0],
            "[1]ID                                    ROLE  EXPIRES               DOWNLOADS  PASSWORD  STATUS[/]"
        );
        assert!(
            printed[1].ends_with("  -         [1;32]active[/]"),
            "{}",
            printed[1]
        );
        assert!(printed[2].ends_with("[1;33]expiring[/]"), "{}", printed[2]);
        assert!(printed[3].ends_with("[1;31]expired[/]"), "{}", printed[3]);
        assert!(
            printed[4].contains("      2/5  yes       [1;31]revoked[/]"),
            "{}",
            printed[4]
        );
    }

    #[test]
    fn a_new_link_is_a_panel_with_its_url() {
        let created = CreatedShareLink {
            link: link(None, false),
            url: "https://d/s/t".into(),
            token: "t".into(),
        };
        let text = created_panel(&created).unwrap();
        assert_eq!(
            strip(&text),
            "╭ share link ──────────────╮\n\
             │ url        https://d/s/t │\n\
             │ role       view          │\n\
             │ expires    never         │\n\
             │ downloads  2             │\n\
             │ password   no            │\n\
             ╰──────────────────────────╯"
        );
        assert!(
            visible(&text).contains("[4;36]https://d/s/t[/]"),
            "{text:?}"
        );
    }
}
