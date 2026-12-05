//! An advisory lock file that serializes token refreshes across processes (the CLI and the TUI
//! share one stored session), so two of them never present the same refresh token.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::time::Duration;

use tokio::time::Instant;

/// How long a refresh waits for another process's refresh before going ahead unlocked.
const LOCK_WAIT: Duration = Duration::from_secs(15);
/// How often a waiting refresh retries the lock.
const LOCK_POLL: Duration = Duration::from_millis(100);

/// Holds the lock until dropped (closing the file releases it).
#[derive(Debug)]
pub(crate) struct RefreshLock(#[allow(dead_code, reason = "held for its drop")] File);

/// Takes the lock at `path`, waiting up to [`LOCK_WAIT`]. `None` when it cannot be had (held
/// too long, or the file system has no locks): the refresh then goes ahead, and re-reading the
/// store after an `invalid_grant` still covers a lost race.
pub(crate) async fn acquire(path: &Path) -> Option<RefreshLock> {
    let file = open(path).ok()?;
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Some(RefreshLock(file)),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                tokio::time::sleep(LOCK_POLL).await;
            }
            Err(_) => return None,
        }
    }
}

fn open(path: &Path) -> std::io::Result<File> {
    if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        crate::local_files::create_private_dir(dir)?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_held_lock_makes_the_next_one_wait_then_give_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("tokens.lock");
        let held = acquire(&path).await.expect("the first lock is free");
        let started = Instant::now();
        assert!(acquire(&path).await.is_none(), "still held");
        assert!(started.elapsed() >= LOCK_WAIT);
        drop(held);
        assert!(acquire(&path).await.is_some(), "released on drop");
    }
}
