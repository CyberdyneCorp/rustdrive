//! The signed-in API client a client command works with, and remote paths (`drive:/a/b`)
//! resolved to the nodes they name.
//!
//! [`Env`] says where sessions and change-feed cursors are kept: the keychain or the token file
//! and `$XDG_STATE_HOME/rustdrive` by default; the end-to-end tests point both at a temporary
//! directory (decision C14).

use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustdrive_client::auth::{TokenSource, TokenStore, default_store};
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::drives::{Drive, DriveKind};
use rustdrive_client::types::files::{FileKind, ListFilesQuery};
use rustdrive_client::types::me::Me;
use rustdrive_client::{Client, collect_all};
use uuid::Uuid;

use crate::args::ClientGlobals;
use crate::exit::{Exit, Failure};
use crate::paths::{PERSONAL_DRIVE, RemotePath};

/// Children asked for per page while walking a path.
const WALK_PAGE_SIZE: u16 = 1000;

/// Where a command finds its session and keeps its state.
#[derive(Debug, Clone, Default)]
pub struct Env {
    /// The session store; [`default_store`] when `None`.
    pub tokens: Option<Arc<dyn TokenStore>>,
    /// The directory of change-feed cursor files; the client's default when `None`.
    pub state_dir: Option<PathBuf>,
}

/// An API client with the caller's fresh access token, for the server and organization the
/// global options name.
#[derive(Debug)]
pub struct Remote {
    pub client: Client,
    /// The session the client's access token comes from.
    tokens: TokenSource,
    /// `--org`: the tenant every request names.
    tenant: Option<String>,
    /// `--org`, else the `org` claim of the access token when it is a JWT.
    org: Option<String>,
    me: Option<Me>,
}

/// Signs in with the stored session of `--server`: exit 3 when there is none.
pub async fn connect(globals: &ClientGlobals, env: &Env) -> Result<Remote, Failure> {
    let server = globals.server.as_deref().ok_or_else(|| {
        Failure::new(
            Exit::Unauthenticated,
            "no server: pass --server URL or set RUSTDRIVE_SERVER \
             (sign in first with `rustdrive login --server URL`)",
        )
    })?;
    let store = match &env.tokens {
        Some(store) => store.clone(),
        None => default_store()?,
    };
    let mut tokens = TokenSource::load(reqwest::Client::new(), store, server)?;
    let client = signed_in(&mut tokens, globals.org.as_deref()).await?;
    let org = globals
        .org
        .clone()
        .or_else(|| org_claim(&tokens.session().tokens.access_token));
    Ok(Remote {
        client,
        tokens,
        tenant: globals.org.clone(),
        org,
        me: None,
    })
}

/// An API client with the session's fresh access token, naming `tenant` when given.
async fn signed_in(tokens: &mut TokenSource, tenant: Option<&str>) -> Result<Client, Failure> {
    let client = tokens.client().await?;
    Ok(match tenant {
        Some(tenant) => client.with_tenant(tenant.to_owned()),
        None => client,
    })
}

/// Exit 3, telling the user to sign in again.
fn sign_in_again(reason: &str) -> Failure {
    Failure::new(
        Exit::Unauthenticated,
        format!("{reason}; run `rustdrive login` again"),
    )
}

/// The `org` claim of a JWT access token, read without verifying it: the server checks the
/// token, this only names the caller's organization (`share add --everyone`).
fn org_claim(token: &str) -> Option<String> {
    let payload = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    // Pyloros sends `"org": {"id": …, "name": …}`.
    let org = claims.get("org")?;
    org.get("id").unwrap_or(org).as_str().map(str::to_owned)
}

impl Remote {
    /// After a 401: refreshes the access token, even one that looks valid here (clock skew,
    /// no known expiry, a rotated signing key), and replaces [`Remote::client`] with one using
    /// the new token. Exit 3 when the refresh fails, hands back the refused token, or the
    /// server refuses the new one as well, so a caller retrying after each 401 always makes
    /// progress or stops.
    pub async fn reauthenticate(&mut self) -> Result<(), Failure> {
        let refused = self.tokens.session().tokens.access_token.clone();
        self.tokens.refresh().await?;
        if self.tokens.session().tokens.access_token == refused {
            return Err(sign_in_again(
                "the server refused the access token and refreshing did not replace it",
            ));
        }
        let client = signed_in(&mut self.tokens, self.tenant.as_deref()).await?;
        match client.get_me().await {
            Err(e) if e.status() == Some(401) => {
                return Err(sign_in_again(
                    "the server refused the refreshed access token too",
                ));
            }
            other => other?,
        };
        self.client = client;
        Ok(())
    }

    /// The caller's organization; exit 1 when neither `--org` nor the token names it.
    pub fn org(&self) -> Result<&str, Failure> {
        self.org.as_deref().ok_or_else(|| {
            Failure::new(
                Exit::Failure,
                "the access token names no organization; pass --org",
            )
        })
    }

    /// The caller (`GET /v1/me`), fetched once.
    pub async fn me(&mut self) -> Result<&Me, Failure> {
        let me = match self.me.take() {
            Some(me) => me,
            None => self.client.get_me().await?,
        };
        Ok(self.me.insert(me))
    }

    /// The drive a remote path's drive part names: the caller's personal drive for
    /// [`PERSONAL_DRIVE`], else the one shared drive of that name.
    pub async fn drive(&mut self, name: &str) -> Result<Drive, Failure> {
        let drives = collect_all(|page_token| {
            let query = PageQuery {
                page_size: Some(WALK_PAGE_SIZE),
                page_token,
            };
            let client = &self.client;
            async move { client.list_drives(&query).await }
        })
        .await?;
        let subject = self.me().await?.subject.clone();
        let mut matching = drives.into_iter().filter(|d| {
            if name == PERSONAL_DRIVE {
                d.kind == DriveKind::Personal && d.owner.as_deref() == Some(subject.as_str())
            } else {
                d.kind == DriveKind::Shared && d.name == name
            }
        });
        let first = matching
            .next()
            .ok_or_else(|| not_found(format!("no drive named `{name}`")))?;
        if matching.next().is_some() {
            return Err(Failure::new(
                Exit::Failure,
                format!("several shared drives are named `{name}`"),
            ));
        }
        Ok(first)
    }

    /// The ID of the node `path` names, walking the folders from the drive's root.
    pub async fn resolve(&mut self, path: &RemotePath) -> Result<Uuid, Failure> {
        let mut node = self.drive(&path.drive).await?.root_id;
        for (depth, name) in path.segments.iter().enumerate() {
            let (id, kind) = self
                .child(node, name)
                .await?
                .ok_or_else(|| not_found(format!("`{path}` not found")))?;
            let last = depth + 1 == path.segments.len();
            if !last && kind != FileKind::Folder {
                return Err(not_found(format!("`{path}` not found: `{name}` is a file")));
            }
            node = id;
        }
        Ok(node)
    }

    /// The live child of `parent` called `name`, page by page until found.
    async fn child(&self, parent: Uuid, name: &str) -> Result<Option<(Uuid, FileKind)>, Failure> {
        let mut query = ListFilesQuery {
            parent_id: Some(parent),
            page_size: Some(WALK_PAGE_SIZE),
            ..ListFilesQuery::default()
        };
        loop {
            let page = self.client.list_files(&query).await?;
            if let Some(file) = page.files.into_iter().find(|f| f.name == name) {
                return Ok(Some((file.id, file.kind)));
            }
            match page.next_page_token {
                Some(token) => query.page_token = Some(token),
                None => return Ok(None),
            }
        }
    }
}

fn not_found(message: String) -> Failure {
    Failure::new(Exit::Failure, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_org_claim_is_read_from_a_jwt_payload() {
        let jwt = |claims: &str| format!("h.{}.s", URL_SAFE_NO_PAD.encode(claims));
        // Pyloros's shape, and a plain string.
        let pyloros = jwt(r#"{"sub":"alice","org":{"id":"acme","name":"Acme"}}"#);
        assert_eq!(org_claim(&pyloros).as_deref(), Some("acme"));
        let plain = jwt(r#"{"sub":"alice","org":"acme"}"#);
        assert_eq!(org_claim(&plain).as_deref(), Some("acme"));
        assert_eq!(org_claim(&jwt(r#"{"org":{"name":"Acme"}}"#)), None);
        for opaque in ["opaque-token", "a.!!!.c", "a.e30.c"] {
            assert_eq!(org_claim(opaque), None, "{opaque}");
        }
    }
}
