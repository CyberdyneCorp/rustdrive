//! What a command needs from the machine it runs on: the token store, the server `login`
//! remembered, the upload resume cache, the change-feed cursors and the HTTP client, gathered in
//! [`Environment`] so the end-to-end tests run every command against temporary directories
//! instead of the user's keychain and home (decision C14).
//!
//! [`Context::connect`] opens the signed-in [`Connection`] every remote command works with.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustdrive_client::auth::{TokenSource, TokenStore, default_store, server_key};
use rustdrive_client::resume::ResumeCache;
use rustdrive_client::{Client, types::me::Me};
use serde::{Deserialize, Serialize};

use crate::args::ClientGlobals;
use crate::exit::{Exit, Failure};
use crate::output::Output;
use crate::pretty::Terminal;

/// The remembered server, beside the token file.
const SETTINGS_FILE: &str = "cli.json";

/// Where a command keeps its local state.
#[derive(Debug, Clone)]
pub struct Environment {
    /// `None`: the OS default ([`default_store`]), opened on first use, so commands that never
    /// sign in never probe the keychain.
    pub store: Option<Arc<dyn TokenStore>>,
    /// The file holding the server `login` signed in to; `None` remembers nothing.
    pub settings: Option<PathBuf>,
    /// The tus resume cache; `None` disables resuming.
    pub resume: Option<ResumeCache>,
    /// The directory of change-feed cursor files; `None`: the client's default
    /// (`$XDG_STATE_HOME/rustdrive`).
    pub state: Option<PathBuf>,
    pub http: reqwest::Client,
    /// Which streams are terminals and what `NO_COLOR` and `TERM` say: whether `--color auto`
    /// styles the output (visual-refresh V4).
    pub terminal: Terminal,
}

impl Environment {
    /// The user's real state: the keychain or `~/.config/rustdrive/tokens.json`,
    /// `~/.config/rustdrive/cli.json` and `~/.cache/rustdrive/uploads.json` (XDG variables
    /// honoured).
    pub fn from_os() -> Self {
        Self {
            store: None,
            settings: config_dir().map(|dir| dir.join(SETTINGS_FILE)),
            resume: ResumeCache::default_location(),
            state: None,
            http: reqwest::Client::new(),
            terminal: Terminal::detect(),
        }
    }

    /// Everything under `dir`, with tokens in a 0600 file and no terminal (so output is plain
    /// unless `--color always`): for tests.
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            store: Some(Arc::new(rustdrive_client::auth::FileTokenStore::new(
                dir.join("tokens.json"),
            ))),
            settings: Some(dir.join(SETTINGS_FILE)),
            resume: Some(ResumeCache::new(dir.join("uploads.json"))),
            state: Some(dir.join("state")),
            http: reqwest::Client::new(),
            terminal: Terminal::default(),
        }
    }

    pub fn store(&self) -> Result<Arc<dyn TokenStore>, Failure> {
        match &self.store {
            Some(store) => Ok(store.clone()),
            None => default_store().map_err(Failure::from),
        }
    }

    /// The server `login` last signed in to.
    pub fn remembered_server(&self) -> Result<Option<String>, Failure> {
        let Some(path) = &self.settings else {
            return Ok(None);
        };
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(local_failure(path, &e)),
        };
        let settings: Settings = serde_json::from_slice(&bytes).map_err(|e| {
            Failure::new(
                Exit::Failure,
                format!("{} is not valid: {e}", path.display()),
            )
        })?;
        Ok(settings.server)
    }

    /// Remembers `server` for later commands without `--server`.
    pub fn remember_server(&self, server: &str) -> Result<(), Failure> {
        let Some(path) = &self.settings else {
            return Ok(());
        };
        let settings = Settings {
            server: Some(server_key(server)),
        };
        let bytes = serde_json::to_vec_pretty(&settings)
            .map_err(|e| Failure::new(Exit::Failure, e.to_string()))?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| local_failure(dir, &e))?;
        }
        std::fs::write(path, bytes).map_err(|e| local_failure(path, &e))
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Settings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    server: Option<String>,
}

fn local_failure(path: &Path, err: &io::Error) -> Failure {
    Failure::new(Exit::Failure, format!("{}: {err}", path.display()))
}

/// `$XDG_CONFIG_HOME/rustdrive`, else `~/.config/rustdrive` (where the token file lives too).
fn config_dir() -> Option<PathBuf> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute());
    let base = xdg.or_else(|| {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
        Some(PathBuf::from(home).join(".config"))
    })?;
    Some(base.join("rustdrive"))
}

/// One command run: its options, environment and output mode.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    pub globals: &'a ClientGlobals,
    pub env: &'a Environment,
    pub output: Output,
}

impl Context<'_> {
    /// `--server`, else the server `login` remembered.
    pub fn server(&self) -> Result<String, Failure> {
        if let Some(server) = &self.globals.server {
            return Ok(server_key(server));
        }
        self.env.remembered_server()?.ok_or_else(|| {
            Failure::new(
                Exit::Unauthenticated,
                "not signed in; run `rustdrive login --server URL`",
            )
        })
    }

    /// An API client for the signed-in session, its access token refreshed when due.
    pub async fn connect(&self) -> Result<Connection, Failure> {
        let server = self.server()?;
        let mut tokens = TokenSource::load(self.env.http.clone(), self.env.store()?, &server)?;
        let tenant = self.globals.org.clone();
        let client = signed_in(&mut tokens, tenant.as_deref()).await?;
        let org = tenant
            .clone()
            .or_else(|| org_claim(&tokens.session().tokens.access_token));
        Ok(Connection {
            client,
            server,
            tokens,
            tenant,
            org,
            me: None,
        })
    }
}

/// A signed-in API client, with what the command learned about the caller.
#[derive(Debug)]
pub struct Connection {
    pub client: Client,
    /// The server's base URL, as the token store and resume cache key it.
    pub server: String,
    /// The session the client's access token comes from.
    tokens: TokenSource,
    /// `--org`: the tenant every request names.
    tenant: Option<String>,
    /// `--org`, else the `org` claim of the access token when it is a JWT.
    org: Option<String>,
    me: Option<Me>,
}

/// An API client with the session's fresh access token, naming `tenant` when given.
async fn signed_in(tokens: &mut TokenSource, tenant: Option<&str>) -> Result<Client, Failure> {
    let client = tokens.client().await?;
    Ok(match tenant {
        Some(tenant) => client.with_tenant(tenant),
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

impl Connection {
    /// After a 401: refreshes the access token, even one that looks valid here (clock skew,
    /// no known expiry, a rotated signing key), and replaces [`Connection::client`] with one
    /// using the new token. Exit 3 when the refresh fails, hands back the refused token, or
    /// the server refuses the new one as well, so a caller retrying after each 401 always
    /// makes progress or stops.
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_is_remembered_without_a_trailing_slash() {
        let dir = tempfile::tempdir().unwrap();
        let env = Environment::in_dir(dir.path());
        assert_eq!(env.remembered_server().unwrap(), None);
        env.remember_server("https://drive.example/").unwrap();
        assert_eq!(
            env.remembered_server().unwrap().as_deref(),
            Some("https://drive.example")
        );
    }

    #[test]
    fn without_a_server_commands_ask_for_a_login() {
        let dir = tempfile::tempdir().unwrap();
        let env = Environment::in_dir(dir.path());
        let globals = ClientGlobals::default();
        let ctx = Context {
            globals: &globals,
            env: &env,
            output: Output::default(),
        };
        let failure = ctx.server().unwrap_err();
        assert_eq!(failure.exit, Exit::Unauthenticated);
        assert!(failure.message.contains("rustdrive login"), "{failure}");
        let globals = ClientGlobals {
            server: Some("https://other/".into()),
            ..ClientGlobals::default()
        };
        env.remember_server("https://drive.example").unwrap();
        let ctx = Context {
            globals: &globals,
            ..ctx
        };
        assert_eq!(ctx.server().unwrap(), "https://other");
    }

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

    #[test]
    fn a_corrupt_settings_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let env = Environment::in_dir(dir.path());
        std::fs::write(dir.path().join(SETTINGS_FILE), b"not json").unwrap();
        assert!(env.remembered_server().is_err());
    }
}
