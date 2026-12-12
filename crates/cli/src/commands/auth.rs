//! `login`, `logout` and `whoami` (task 3.1) on the client's device flow and token store
//! (decision C10).

use rustdrive_client::auth::{
    AuthError, LoginOptions, TokenStore, logout as revoke_session, start_login,
};
use rustdrive_client::types::me::Me;
use serde::Serialize;

use crate::args::LoginArgs;
use crate::exit::{Exit, Failure};
use crate::output::Io;
use crate::pretty::{self, Span, Tone};
use crate::session::Context;

/// What `login` prints once signed in.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LoggedIn {
    server: String,
    issuer: String,
}

/// What `logout` prints.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LoggedOut {
    server: String,
    /// Whether a session was stored.
    signed_out: bool,
}

/// Signs in with the device flow: prints the verification URL and code on stderr, waits for
/// the decision, then stores the session and remembers the server. A denied or expired
/// request stores nothing; an approved one replaces an earlier session for the server after
/// revoking its refresh token.
pub async fn login(args: LoginArgs, ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    let server = match ctx.server() {
        Err(failure) if failure.exit == Exit::Unauthenticated => {
            return Err(Failure::new(
                Exit::Usage,
                "which server? pass `--server URL` (it is remembered for later commands)",
            ));
        }
        other => other?,
    };
    let store = ctx.env.store()?;
    let options = LoginOptions {
        server: server.clone(),
        issuer: args.issuer,
        client_id: args.client_id,
        scope: LoginOptions::login_scope(args.admin),
    };
    let pending = start_login(&ctx.env.http, &options).await?;
    let authorization = pending.authorization();
    let url = authorization
        .verification_uri_complete
        .as_deref()
        .unwrap_or(&authorization.verification_uri);
    writeln!(
        io.err,
        "To sign in, open {url}\nand enter the code {}",
        authorization.user_code
    )
    .map_err(|e| Failure::new(Exit::Failure, e.to_string()))?;
    let session = pending.finish().await?;
    replace_session(ctx, store.as_ref(), &server, io).await?;
    store.save(&session)?;
    ctx.env.remember_server(&server)?;
    let done = LoggedIn {
        server,
        issuer: session.issuer,
    };
    ctx.output.show(
        io,
        &done,
        |d| format!("Signed in to {}.", d.server),
        |d| signed("Signed in", " to ", &d.server, Tone::Good),
    )
}

/// `<status> <preposition> <server>.`, the status in `tone` and the server as a link.
fn signed(status: &str, preposition: &str, server: &str, tone: Tone) -> Option<String> {
    pretty::line(vec![
        Span::new(status, tone),
        Span::plain(preposition),
        Span::new(server, Tone::Link),
        Span::plain("."),
    ])
}

/// Forgets an earlier session for `server` and revokes its refresh token. A revocation that
/// fails only warns: the new session is already granted, and the old one is forgotten anyway.
async fn replace_session(
    ctx: Context<'_>,
    store: &dyn TokenStore,
    server: &str,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    match revoke_session(&ctx.env.http, store, server).await {
        Ok(_) => Ok(()),
        Err(e @ AuthError::Store(_)) => Err(Failure::from(e)),
        Err(other) => writeln!(
            io.err,
            "warning: the previous session's refresh token was not revoked: {other}"
        )
        .map_err(|e| Failure::new(Exit::Failure, e.to_string())),
    }
}

/// Forgets the session and revokes its refresh token.
pub async fn logout(ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    let server = ctx.server()?;
    let store = ctx.env.store()?;
    let signed_out = revoke_session(&ctx.env.http, store.as_ref(), &server)
        .await
        .map_err(|e| match e {
            AuthError::Store(_) => Failure::from(e),
            other => Failure::new(
                Exit::Failure,
                format!("signed out locally, but the refresh token was not revoked: {other}"),
            ),
        })?;
    let done = LoggedOut { server, signed_out };
    ctx.output.show(
        io,
        &done,
        |d| {
            if d.signed_out {
                format!("Signed out of {}.", d.server)
            } else {
                format!("Not signed in to {}.", d.server)
            }
        },
        |d| {
            if d.signed_out {
                signed("Signed out", " of ", &d.server, Tone::Good)
            } else {
                signed("Not signed in", " to ", &d.server, Tone::Warn)
            }
        },
    )
}

/// Prints the caller as the server sees them (`GET /v1/me`).
pub async fn whoami(ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    let mut connection = ctx.connect().await?;
    let me = connection.me().await?.clone();
    ctx.output.show(io, &me, render_me, styled_me)
}

/// A panel: the user bold, the organization dim.
fn styled_me(me: &Me) -> Option<String> {
    let list = |items: &[String]| {
        if items.is_empty() {
            Span::muted("-")
        } else {
            Span::plain(items.join(" "))
        }
    };
    pretty::panel(
        "rustdrive",
        &[
            ("user", Span::new(me.subject.clone(), Tone::Strong)),
            ("organization", Span::muted(me.tenant_id.to_string())),
            ("roles", list(&me.roles)),
            ("scopes", list(&me.scopes)),
        ],
    )
}

fn render_me(me: &Me) -> String {
    let list = |items: &[String]| {
        if items.is_empty() {
            "-".to_owned()
        } else {
            items.join(" ")
        }
    };
    format!(
        "user:         {}\norganization: {}\nroles:        {}\nscopes:       {}",
        me.subject,
        me.tenant_id,
        list(&me.roles),
        list(&me.scopes)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn whoami_names_the_user_and_the_organization() {
        let me = Me {
            install_permissions: Vec::new(),
            subject: "alice".into(),
            tenant_id: Uuid::nil(),
            roles: vec!["member".into()],
            permissions: vec![],
            scopes: vec!["rustdrive:read".into(), "rustdrive:write".into()],
        };
        let text = render_me(&me);
        assert!(text.starts_with("user:         alice\n"), "{text}");
        assert!(text.contains(&format!("organization: {}", Uuid::nil())));
        assert!(text.ends_with("scopes:       rustdrive:read rustdrive:write"));
        let none = render_me(&Me {
            roles: vec![],
            ..me
        });
        assert!(none.contains("roles:        -"), "{none}");
    }

    #[test]
    fn whoami_on_a_terminal_is_a_panel() {
        let me = Me {
            install_permissions: Vec::new(),
            subject: "alice".into(),
            tenant_id: Uuid::nil(),
            roles: vec![],
            permissions: vec![],
            scopes: vec!["rustdrive:read".into()],
        };
        let text = styled_me(&me).unwrap();
        let org = Uuid::nil();
        assert_eq!(
            crate::pretty::strip(&text),
            format!(
                "╭ rustdrive ─────────────────────────────────────────╮\n\
                 │ user          alice                                │\n\
                 │ organization  {org} │\n\
                 │ roles         -                                    │\n\
                 │ scopes        rustdrive:read                       │\n\
                 ╰────────────────────────────────────────────────────╯"
            )
        );
        let visible = crate::pretty::visible(&text);
        assert!(
            visible.contains("[36]user[/]          [1]alice[/]"),
            "{visible}"
        );
        assert!(visible.contains(&format!("[2]{org}[/]")), "{visible}");
    }

    #[test]
    fn sign_in_and_out_messages_are_colored() {
        let text = signed("Signed in", " to ", "https://d", Tone::Good).unwrap();
        assert_eq!(
            crate::pretty::visible(&text),
            "[1;32]Signed in[/] to [4;36]https://d[/]."
        );
    }
}
