//! Where the client keeps its local state (tokens, the upload resume cache, change-feed cursors)
//! and how it writes it: whole-file replacement through a temporary file, readable by the user
//! only.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A per-user base directory, after the XDG base-directory convention on every platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BaseDir {
    /// `$XDG_CONFIG_HOME`, else `~/.config` (the token file store).
    Config,
    /// `$XDG_CACHE_HOME`, else `~/.cache` (the upload resume cache).
    Cache,
    /// `$XDG_STATE_HOME`, else `~/.local/state` (change-feed cursors).
    State,
}

impl BaseDir {
    fn variable(self) -> &'static str {
        match self {
            Self::Config => "XDG_CONFIG_HOME",
            Self::Cache => "XDG_CACHE_HOME",
            Self::State => "XDG_STATE_HOME",
        }
    }

    fn under_home(self) -> &'static str {
        match self {
            Self::Config => ".config",
            Self::Cache => ".cache",
            Self::State => ".local/state",
        }
    }
}

/// `<base>/rustdrive/<name>`; `None` when neither the XDG variable nor a home directory is set.
pub(crate) fn rustdrive_path(base: BaseDir, name: &str) -> Option<PathBuf> {
    base_dir(base, |var| std::env::var_os(var)).map(|dir| dir.join("rustdrive").join(name))
}

/// The base directory from the environment `env`. A relative XDG value is ignored, as the
/// specification says.
fn base_dir(base: BaseDir, env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    if let Some(dir) = env(base.variable()).map(PathBuf::from)
        && dir.is_absolute()
    {
        return Some(dir);
    }
    let home = env("HOME").or_else(|| env("USERPROFILE"))?;
    Some(PathBuf::from(home).join(base.under_home()))
}

/// The file's bytes, or `None` when it does not exist.
pub(crate) fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Replaces `path` with `bytes`: written to a temporary file beside it (mode 0600 on Unix), then
/// renamed over it, so a reader never sees half a file and the result is never readable by
/// others, whatever the old file's mode was. Missing parent directories are created (0700).
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    create_private_dir(dir)?;
    let file_name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let mut temp_name = file_name.to_os_string();
    temp_name.push(format!(".{}-{}.tmp", std::process::id(), next_temp_id()));
    let temp = dir.join(temp_name);
    let written = write_new_private(&temp, bytes).and_then(|()| fs::rename(&temp, path));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

/// Removes the file; a file that is already gone is not an error.
pub(crate) fn remove_optional(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Unique within the process; with the process ID, unique among concurrent writers (the CLI
/// and the TUI may write the same file).
fn next_temp_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn write_new_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

pub(crate) fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[test]
    fn xdg_variables_win_over_the_home_directory() {
        let vars = [("HOME", "/home/ana"), ("XDG_STATE_HOME", "/var/state/ana")];
        assert_eq!(
            base_dir(BaseDir::State, env(&vars)),
            Some(PathBuf::from("/var/state/ana"))
        );
        assert_eq!(
            base_dir(BaseDir::Cache, env(&vars)),
            Some(PathBuf::from("/home/ana/.cache"))
        );
        assert_eq!(
            base_dir(BaseDir::Config, env(&vars)),
            Some(PathBuf::from("/home/ana/.config"))
        );
    }

    #[test]
    fn a_relative_xdg_value_is_ignored() {
        let vars = [("HOME", "/home/ana"), ("XDG_STATE_HOME", "state")];
        assert_eq!(
            base_dir(BaseDir::State, env(&vars)),
            Some(PathBuf::from("/home/ana/.local/state"))
        );
    }

    #[test]
    fn no_home_means_no_directory() {
        assert_eq!(base_dir(BaseDir::Config, env(&[])), None);
    }

    #[test]
    fn written_files_replace_the_old_one_and_are_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("state.json");
        assert_eq!(read_optional(&path).unwrap(), None);
        write_private(&path, b"one").unwrap();
        write_private(&path, b"two").unwrap();
        assert_eq!(read_optional(&path).unwrap().as_deref(), Some(&b"two"[..]));
        let leftovers = fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(
            leftovers, 1,
            "the temporary file is renamed, not left behind"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        remove_optional(&path).unwrap();
        remove_optional(&path).unwrap();
        assert_eq!(read_optional(&path).unwrap(), None);
    }
}
