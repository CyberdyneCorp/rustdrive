//! What a command needs from the machine it runs on: the token store, the server `login`
//! remembered, the upload resume cache and the HTTP client, gathered in [`Environment`] so the
//! end-to-end tests run every command against temporary directories instead of the user's
//! keychain and home (decision C14).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustdrive_client::auth::{TokenSource, TokenStore, default_store, server_key};
use rustdrive_client::resume::ResumeCache;
use rustdrive_client::{Client, types::me::Me};
use serde::{Deserialize, Serialize};

use crate::args::ClientGlobals;
use crate::exit::{Exit, Failure};
use crate::output::Output;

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
    pub http: reqwest::Client,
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
            http: reqwest::Client::new(),
        }
    }

    /// Everything under `dir`, with tokens in a 0600 file: for tests.
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            store: Some(Arc::new(rustdrive_client::auth::FileTokenStore::new(
                dir.join("tokens.json"),
            ))),
            settings: Some(dir.join(SETTINGS_FILE)),
            resume: Some(ResumeCache::new(dir.join("uploads.json"))),
            http: reqwest::Client::new(),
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
        let mut client = tokens.client().await?;
        if let Some(org) = &self.globals.org {
            client = client.with_tenant(org);
        }
        Ok(Connection {
            client,
            server,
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
    me: Option<Me>,
}

impl Connection {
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
            output: Output { json: false },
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
    fn a_corrupt_settings_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let env = Environment::in_dir(dir.path());
        std::fs::write(dir.path().join(SETTINGS_FILE), b"not json").unwrap();
        assert!(env.remembered_server().is_err());
    }
}
