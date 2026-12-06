//! Remote paths (`<drive>:/<path>`) and the local-or-remote arguments of `cp` and `sync`.
//!
//! The part before `:/` names the drive: [`PERSONAL_DRIVE`] (`drive`) is the caller's personal
//! drive, any other name a shared drive of that name. The path is absolute within the drive;
//! `.` and `..` segments are refused rather than resolved, so a path means what it says. A
//! one-letter drive (`C:/x`) is a Windows path, never a remote one.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

/// The drive name of the caller's personal drive.
pub const PERSONAL_DRIVE: &str = "drive";

/// A path in a drive, such as `drive:/reports/q3.pdf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePath {
    /// [`PERSONAL_DRIVE`] or a shared drive's name.
    pub drive: String,
    /// The path's segments; empty for the drive's root.
    pub segments: Vec<String>,
    /// Whether the argument ended in `/` below the root: it names a folder.
    pub folder: bool,
}

impl RemotePath {
    /// The root of the caller's personal drive (`drive:/`).
    pub fn personal_root() -> Self {
        Self {
            drive: PERSONAL_DRIVE.to_owned(),
            segments: Vec::new(),
            folder: false,
        }
    }

    pub fn is_personal(&self) -> bool {
        self.drive == PERSONAL_DRIVE
    }

    pub fn is_root(&self) -> bool {
        self.segments.is_empty()
    }

    /// The last segment: the file or folder name; `None` for the root.
    pub fn name(&self) -> Option<&str> {
        self.segments.last().map(String::as_str)
    }
}

/// Why an argument is not a remote path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathError(String);

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PathError {}

impl FromStr for RemotePath {
    type Err = PathError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (drive, path) = split_remote(s).ok_or_else(|| {
            PathError(format!(
                "`{s}` is not a remote path; remote paths look like {PERSONAL_DRIVE}:/folder/file"
            ))
        })?;
        if path.starts_with("//") {
            return Err(PathError(format!(
                "`{s}` is a URL, not a remote path; remote paths look like \
                 {PERSONAL_DRIVE}:/folder/file"
            )));
        }
        let segments: Vec<String> = path
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(str::to_owned)
            .collect();
        if segments.iter().any(|s| s == "." || s == "..") {
            return Err(PathError(format!(
                "`{s}`: `.` and `..` are not allowed in remote paths"
            )));
        }
        let folder = !segments.is_empty() && path.ends_with('/');
        Ok(Self {
            drive: drive.to_owned(),
            segments,
            folder,
        })
    }
}

impl fmt::Display for RemotePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:/{}", self.drive, self.segments.join("/"))
    }
}

/// `<drive>` and the path after `:` when `s` is remote: the drive part is at least two
/// characters without a path separator, and the path starts with `/`.
fn split_remote(s: &str) -> Option<(&str, &str)> {
    let (drive, path) = s.split_once(':')?;
    let drive_ok = drive.chars().count() >= 2 && !drive.contains(['/', '\\']);
    (drive_ok && path.starts_with('/')).then_some((drive, path))
}

/// A `cp` or `sync` argument: a local path or a remote one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    Local(PathBuf),
    Remote(RemotePath),
}

impl FromStr for Location {
    type Err = PathError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if split_remote(s).is_some() {
            s.parse().map(Self::Remote)
        } else {
            Ok(Self::Local(PathBuf::from(s)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(s: &str) -> RemotePath {
        s.parse().unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn remote_paths_name_drive_and_segments() {
        let p = remote("drive:/reports//q3.pdf");
        assert!(p.is_personal());
        assert_eq!(p.segments, ["reports", "q3.pdf"]);
        assert_eq!(p.name(), Some("q3.pdf"));
        assert_eq!(p.to_string(), "drive:/reports/q3.pdf");
        let team = remote("Team A:/");
        assert_eq!(team.drive, "Team A");
        assert!(team.is_root() && !team.is_personal());
        assert_eq!(remote("drive:/"), RemotePath::personal_root());
        assert!(!p.folder && !team.folder);
        assert!(remote("drive:/reports/").folder);
    }

    #[test]
    fn non_remote_arguments_are_refused_with_the_expected_form() {
        for s in [
            "report.pdf",
            "drive:report.pdf",
            ":/x",
            "C:/x",
            "./a:/b",
            "a\\b:/c",
        ] {
            let err = s.parse::<RemotePath>().unwrap_err().to_string();
            assert!(err.contains("drive:/folder/file"), "{s}: {err}");
        }
    }

    /// `https://host/file` would otherwise read as drive `https`, folder `host`.
    #[test]
    fn urls_are_refused_as_remote_paths() {
        for s in ["https://host/file", "s3://bucket/key", "drive://x"] {
            let err = s.parse::<RemotePath>().unwrap_err().to_string();
            assert!(err.contains("is a URL"), "{s}: {err}");
            assert!(err.contains("drive:/folder/file"), "{s}: {err}");
            assert!(s.parse::<Location>().is_err(), "{s}");
        }
    }

    #[test]
    fn dot_segments_are_refused() {
        assert!("drive:/a/../b".parse::<RemotePath>().is_err());
        assert!("drive:/./b".parse::<RemotePath>().is_err());
    }

    #[test]
    fn locations_are_remote_only_in_remote_form() {
        assert_eq!(
            "drive:/a".parse::<Location>(),
            Ok(Location::Remote(remote("drive:/a")))
        );
        for local in ["./docs", "/tmp/x", "C:/Users/x", "notes:draft.txt"] {
            assert_eq!(
                local.parse::<Location>(),
                Ok(Location::Local(PathBuf::from(local))),
                "{local}"
            );
        }
        assert!("drive:/a/..".parse::<Location>().is_err());
    }
}
