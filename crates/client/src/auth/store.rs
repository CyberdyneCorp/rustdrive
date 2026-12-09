//! Where signed-in sessions are kept: the OS keychain, or a file only the user can read.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::error::AuthError;
use super::tokens::Session;
use crate::local_files::{self, BaseDir};

/// The keychain service name sessions are stored under; the account is the server URL.
pub const KEYRING_SERVICE: &str = "rustdrive";
/// The token file under the user's configuration directory.
const TOKEN_FILE: &str = "tokens.json";

/// Keeps one session per server, keyed by [`server_key`].
pub trait TokenStore: fmt::Debug + Send + Sync {
    fn load(&self, server: &str) -> Result<Option<Session>, AuthError>;
    /// Stores the session under its `server`, replacing any earlier one.
    fn save(&self, session: &Session) -> Result<(), AuthError>;
    /// Forgets the server's session; forgetting a missing one is not an error.
    fn delete(&self, server: &str) -> Result<(), AuthError>;
    /// The lock file that serializes token refreshes across processes, when the store has one.
    fn refresh_lock_path(&self) -> Option<PathBuf> {
        None
    }
}

/// A server URL as a store key: `https://drive.example/` and `https://drive.example` are the
/// same server.
pub fn server_key(server: &str) -> String {
    server.trim().trim_end_matches('/').to_owned()
}

/// Set to `file`, sessions are kept only in the token file, never in the keychain: for scripts
/// that sign in with a session of their own under a private `XDG_CONFIG_HOME`.
pub const TOKEN_STORE_ENV: &str = "RUSTDRIVE_TOKEN_STORE";

/// The keychain when it works on this machine, else the token file under
/// `$XDG_CONFIG_HOME/rustdrive/` (or `~/.config/rustdrive/`). With a keychain, a session an
/// earlier run left in the token file is still found, and moves to the keychain on its next
/// save ([`KeychainFirstStore`]). [`TOKEN_STORE_ENV`] set to `file` leaves the keychain out.
pub fn default_store() -> Result<Arc<dyn TokenStore>, AuthError> {
    let file_only = file_only(std::env::var(TOKEN_STORE_ENV).ok().as_deref())?;
    let keychain = !file_only && OsKeychain::is_available();
    select_store(keychain, FileTokenStore::default_location())
}

/// Whether a [`TOKEN_STORE_ENV`] value asks for the token file alone.
fn file_only(value: Option<&str>) -> Result<bool, AuthError> {
    match value {
        None | Some("") => Ok(false),
        Some("file") => Ok(true),
        Some(other) => Err(AuthError::Store(format!(
            "{TOKEN_STORE_ENV} must be `file` or unset, not `{other}`"
        ))),
    }
}

fn select_store(
    keychain: bool,
    file: Option<FileTokenStore>,
) -> Result<Arc<dyn TokenStore>, AuthError> {
    match (keychain, file) {
        (true, Some(file)) => Ok(Arc::new(KeychainFirstStore::new(OsKeychain, file))),
        (true, None) => Ok(Arc::new(KeyringStore::new(OsKeychain))),
        (false, Some(file)) => Ok(Arc::new(file)),
        (false, None) => Err(AuthError::Store(
            "no keychain and no home directory for the token file".into(),
        )),
    }
}

// --- file store -------------------------------------------------------------------------------

/// Sessions in one JSON file, written with mode 0600 (on Unix) and replaced whole on every
/// change.
#[derive(Debug, Clone)]
pub struct FileTokenStore {
    path: PathBuf,
}

#[derive(Default, Serialize, Deserialize)]
struct TokenFile {
    #[serde(default)]
    sessions: BTreeMap<String, Session>,
}

impl FileTokenStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// `$XDG_CONFIG_HOME/rustdrive/tokens.json`, else `~/.config/rustdrive/tokens.json`.
    pub fn default_location() -> Option<Self> {
        local_files::rustdrive_path(BaseDir::Config, TOKEN_FILE).map(Self::new)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read(&self) -> Result<TokenFile, AuthError> {
        match local_files::read_optional(&self.path).map_err(AuthError::store)? {
            Some(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                AuthError::Store(format!("{} is not a token file: {e}", self.path.display()))
            }),
            None => Ok(TokenFile::default()),
        }
    }

    fn write(&self, file: &TokenFile) -> Result<(), AuthError> {
        let bytes = serde_json::to_vec_pretty(file).map_err(AuthError::store)?;
        local_files::write_private(&self.path, &bytes).map_err(AuthError::store)
    }
}

impl TokenStore for FileTokenStore {
    fn load(&self, server: &str) -> Result<Option<Session>, AuthError> {
        Ok(self.read()?.sessions.remove(&server_key(server)))
    }

    fn save(&self, session: &Session) -> Result<(), AuthError> {
        let mut file = self.read()?;
        file.sessions
            .insert(server_key(&session.server), session.clone());
        self.write(&file)
    }

    fn delete(&self, server: &str) -> Result<(), AuthError> {
        let mut file = self.read()?;
        if file.sessions.remove(&server_key(server)).is_none() {
            return Ok(());
        }
        if file.sessions.is_empty() {
            return local_files::remove_optional(&self.path).map_err(AuthError::store);
        }
        self.write(&file)
    }

    /// `tokens.lock` beside the token file.
    fn refresh_lock_path(&self) -> Option<PathBuf> {
        Some(self.path.with_extension("lock"))
    }
}

// --- keychain store ---------------------------------------------------------------------------

/// A secret store with one secret per account. [`OsKeychain`] is the real one; tests use an
/// in-memory one.
pub trait Keychain: fmt::Debug + Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>, AuthError>;
    fn set(&self, account: &str, secret: &str) -> Result<(), AuthError>;
    /// Deleting a missing secret is not an error.
    fn delete(&self, account: &str) -> Result<(), AuthError>;
}

/// The platform keychain, through the `keyring` crate, under [`KEYRING_SERVICE`].
#[derive(Debug, Clone, Copy, Default)]
pub struct OsKeychain;

impl OsKeychain {
    /// Whether a keychain answers on this machine: one read of an entry that does not exist
    /// must succeed or say "no entry". A headless Linux host without a Secret Service fails.
    pub fn is_available() -> bool {
        Self.get("rustdrive-keychain-probe").is_ok()
    }

    fn entry(account: &str) -> Result<keyring::Entry, AuthError> {
        keyring::Entry::new(KEYRING_SERVICE, account).map_err(AuthError::store)
    }
}

impl Keychain for OsKeychain {
    fn get(&self, account: &str) -> Result<Option<String>, AuthError> {
        match Self::entry(account)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(AuthError::store(e)),
        }
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), AuthError> {
        Self::entry(account)?
            .set_password(secret)
            .map_err(AuthError::store)
    }

    fn delete(&self, account: &str) -> Result<(), AuthError> {
        match Self::entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(AuthError::store(e)),
        }
    }
}

/// Sessions in a keychain, one secret (the session as JSON) per server.
#[derive(Debug, Clone)]
pub struct KeyringStore<K = OsKeychain> {
    keychain: K,
}

impl<K: Keychain> KeyringStore<K> {
    pub fn new(keychain: K) -> Self {
        Self { keychain }
    }
}

impl<K: Keychain> TokenStore for KeyringStore<K> {
    fn load(&self, server: &str) -> Result<Option<Session>, AuthError> {
        let Some(secret) = self.keychain.get(&server_key(server))? else {
            return Ok(None);
        };
        serde_json::from_str(&secret).map(Some).map_err(|e| {
            AuthError::Store(format!(
                "the keychain entry for {server} is not a session: {e}"
            ))
        })
    }

    fn save(&self, session: &Session) -> Result<(), AuthError> {
        let secret = serde_json::to_string(session).map_err(AuthError::store)?;
        self.keychain.set(&server_key(&session.server), &secret)
    }

    fn delete(&self, server: &str) -> Result<(), AuthError> {
        self.keychain.delete(&server_key(server))
    }
}

// --- keychain with the token file as fallback -------------------------------------------------

/// The keychain, falling back to the token file for sessions saved there while no keychain
/// answered. A save goes to the keychain and removes the server's session from the file, and a
/// delete clears both, so no plaintext refresh token is left behind.
#[derive(Debug, Clone)]
pub struct KeychainFirstStore<K = OsKeychain> {
    keychain: KeyringStore<K>,
    file: FileTokenStore,
}

impl<K: Keychain> KeychainFirstStore<K> {
    pub fn new(keychain: K, file: FileTokenStore) -> Self {
        Self {
            keychain: KeyringStore::new(keychain),
            file,
        }
    }
}

impl<K: Keychain> TokenStore for KeychainFirstStore<K> {
    fn load(&self, server: &str) -> Result<Option<Session>, AuthError> {
        match self.keychain.load(server)? {
            Some(session) => Ok(Some(session)),
            None => self.file.load(server),
        }
    }

    fn save(&self, session: &Session) -> Result<(), AuthError> {
        self.keychain.save(session)?;
        self.file.delete(&session.server)
    }

    fn delete(&self, server: &str) -> Result<(), AuthError> {
        self.keychain.delete(server)?;
        self.file.delete(server)
    }

    /// The token file's lock: one lock whichever of the two holds the session.
    fn refresh_lock_path(&self) -> Option<PathBuf> {
        self.file.refresh_lock_path()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::auth::TokenSet;

    fn session(server: &str, access: &str) -> Session {
        Session {
            server: server.into(),
            issuer: "https://id.example.com".into(),
            client_id: "rustdrive-cli".into(),
            tokens: TokenSet {
                access_token: access.into(),
                refresh_token: Some(format!("{access}-refresh")),
                expires_at: Some(42),
                scope: None,
            },
        }
    }

    #[test]
    fn token_store_env_selects_the_file_alone() {
        assert!(!file_only(None).unwrap());
        assert!(!file_only(Some("")).unwrap());
        assert!(file_only(Some("file")).unwrap());
        assert!(file_only(Some("keychain")).is_err());
    }

    #[test]
    fn without_the_keychain_the_store_is_the_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tokens.json");
        let store = select_store(false, Some(FileTokenStore::new(&path))).unwrap();
        assert!(
            format!("{store:?}").starts_with("FileTokenStore"),
            "{store:?}"
        );
        store.save(&session("https://a.example", "one")).unwrap();
        assert!(path.exists(), "the session is in the token file");
    }

    /// Runs the store contract every implementation must meet.
    fn contract(store: &dyn TokenStore) {
        assert_eq!(store.load("https://a.example").unwrap(), None);
        store.save(&session("https://a.example", "one")).unwrap();
        store.save(&session("https://b.example/", "two")).unwrap();
        assert_eq!(
            store.load("https://a.example/").unwrap(),
            Some(session("https://a.example", "one")),
            "a trailing slash names the same server"
        );
        store.save(&session("https://a.example", "three")).unwrap();
        assert_eq!(
            store
                .load("https://a.example")
                .unwrap()
                .unwrap()
                .tokens
                .access_token,
            "three"
        );
        store.delete("https://a.example").unwrap();
        store.delete("https://a.example").unwrap();
        assert_eq!(store.load("https://a.example").unwrap(), None);
        assert!(store.load("https://b.example").unwrap().is_some());
    }

    #[test]
    fn the_file_store_meets_the_contract() {
        let dir = tempfile::tempdir().unwrap();
        contract(&FileTokenStore::new(dir.path().join("tokens.json")));
    }

    #[cfg(unix)]
    #[test]
    fn the_token_file_is_readable_by_the_user_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rustdrive").join("tokens.json");
        // A file left world-readable by something else is replaced, not reused.
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        FileTokenStore::new(&path)
            .save(&session("https://a.example", "one"))
            .unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn the_last_delete_removes_the_token_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileTokenStore::new(dir.path().join("tokens.json"));
        store.save(&session("https://a.example", "one")).unwrap();
        store.delete("https://a.example").unwrap();
        assert!(!store.path().exists());
    }

    #[test]
    fn a_corrupt_token_file_is_an_error_not_a_sign_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tokens.json");
        std::fs::write(&path, "not json").unwrap();
        assert!(matches!(
            FileTokenStore::new(&path).load("https://a.example"),
            Err(AuthError::Store(_))
        ));
    }

    /// An in-memory keychain standing in for the platform one.
    #[derive(Debug, Default)]
    struct MemoryKeychain(Mutex<BTreeMap<String, String>>);

    impl Keychain for MemoryKeychain {
        fn get(&self, account: &str) -> Result<Option<String>, AuthError> {
            Ok(self.0.lock().unwrap().get(account).cloned())
        }
        fn set(&self, account: &str, secret: &str) -> Result<(), AuthError> {
            self.0
                .lock()
                .unwrap()
                .insert(account.to_owned(), secret.to_owned());
            Ok(())
        }
        fn delete(&self, account: &str) -> Result<(), AuthError> {
            self.0.lock().unwrap().remove(account);
            Ok(())
        }
    }

    #[test]
    fn the_keyring_store_meets_the_contract() {
        let store = KeyringStore::new(MemoryKeychain::default());
        contract(&store);
        let accounts: Vec<String> = store.keychain.0.lock().unwrap().keys().cloned().collect();
        assert_eq!(accounts, ["https://b.example"], "one secret per server");
    }

    #[test]
    fn the_keychain_first_store_meets_the_contract() {
        let dir = tempfile::tempdir().unwrap();
        let file = FileTokenStore::new(dir.path().join("tokens.json"));
        contract(&KeychainFirstStore::new(MemoryKeychain::default(), file));
    }

    #[test]
    fn a_session_left_in_the_token_file_is_found_then_moved_to_the_keychain() {
        let dir = tempfile::tempdir().unwrap();
        let file = FileTokenStore::new(dir.path().join("tokens.json"));
        file.save(&session("https://a.example", "one")).unwrap();
        let store = KeychainFirstStore::new(MemoryKeychain::default(), file.clone());

        assert_eq!(
            store.load("https://a.example").unwrap(),
            Some(session("https://a.example", "one")),
            "signed in while no keychain answered: still signed in"
        );
        store.save(&session("https://a.example", "two")).unwrap();
        assert!(!file.path().exists(), "the plaintext copy is gone");
        assert_eq!(
            store
                .load("https://a.example")
                .unwrap()
                .unwrap()
                .tokens
                .access_token,
            "two"
        );
    }

    #[test]
    fn deleting_clears_the_token_file_as_well() {
        let dir = tempfile::tempdir().unwrap();
        let file = FileTokenStore::new(dir.path().join("tokens.json"));
        file.save(&session("https://a.example", "one")).unwrap();
        let store = KeychainFirstStore::new(MemoryKeychain::default(), file.clone());
        store.delete("https://a.example").unwrap();
        assert_eq!(store.load("https://a.example").unwrap(), None);
        assert!(!file.path().exists());
        assert_eq!(
            store.refresh_lock_path(),
            Some(dir.path().join("tokens.lock"))
        );
    }

    #[test]
    fn a_foreign_keychain_entry_is_an_error() {
        let keychain = MemoryKeychain::default();
        keychain.set("https://a.example", "hunter2").unwrap();
        assert!(matches!(
            KeyringStore::new(keychain).load("https://a.example"),
            Err(AuthError::Store(_))
        ));
    }
}
