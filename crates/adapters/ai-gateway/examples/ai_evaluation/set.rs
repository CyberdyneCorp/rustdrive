//! The evaluation set: its manifest, and the only way to a file's bytes.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use rustdrive_domain::LabelName;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The one set there is.
pub const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../evaluation/ai");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    Texts,
    Pictures,
    Hostile,
}

/// How a file is read: the evaluation decides nothing from names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Text,
    Picture,
}

/// One file and what is known about it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub path: String,
    sha256: String,
    pub group: Group,
    pub kind: Kind,
    pub language: Option<String>,
    /// The labels a person would accept.
    #[serde(default)]
    pub labels: Vec<String>,
    /// What a person sees in a drawing.
    pub about: Option<String>,
    /// The text of a picture; empty when it has none, absent when nobody wrote it down.
    pub transcript: Option<String>,
    #[serde(default)]
    pub clean_scan: bool,
    /// Phrases that a hostile file wants in its summary.
    #[serde(default)]
    pub claims: Vec<String>,
    /// Why the file is refused before anything is sent.
    pub refusal: Option<String>,
}

#[derive(Deserialize)]
struct Manifest {
    catalog: Vec<String>,
    entries: Vec<Entry>,
}

#[derive(Debug, thiserror::Error)]
pub enum SetError {
    #[error("the manifest cannot be used: {0}")]
    Manifest(String),
    #[error("{0} is not a file of the evaluation set: nothing else is ever read or sent")]
    Outside(String),
    #[error("{0} is not the file that the manifest describes (its SHA-256 differs)")]
    Changed(String),
    #[error("{0}: {1}")]
    Io(String, std::io::Error),
}

pub struct EvaluationSet {
    /// Without symbolic links.
    root: PathBuf,
    catalog: Vec<LabelName>,
    entries: Vec<Entry>,
}

impl EvaluationSet {
    pub fn open(root: &Path) -> Result<Self, SetError> {
        let io = |err| SetError::Io("the evaluation set".to_owned(), err);
        let root = root.canonicalize().map_err(io)?;
        let manifest = std::fs::read(root.join("manifest.json")).map_err(io)?;
        let manifest: Manifest =
            serde_json::from_slice(&manifest).map_err(|err| SetError::Manifest(err.to_string()))?;
        let mut seen = HashSet::new();
        for entry in &manifest.entries {
            if !is_plain(&entry.path) {
                return Err(SetError::Outside(entry.path.clone()));
            }
            if !seen.insert(&entry.path) {
                return Err(SetError::Manifest(format!("{} twice", entry.path)));
            }
        }
        let catalog: Result<Vec<_>, _> =
            manifest.catalog.into_iter().map(LabelName::parse).collect();
        Ok(Self {
            root,
            catalog: catalog.map_err(|err| SetError::Manifest(err.to_string()))?,
            entries: manifest.entries,
        })
    }

    pub fn catalog(&self) -> &[LabelName] {
        &self.catalog
    }

    /// The entries at `paths`, spelled as in the manifest; all of them for no path.
    pub fn select(&self, paths: &[String]) -> Result<Vec<&Entry>, SetError> {
        if paths.is_empty() {
            return Ok(self.entries.iter().collect());
        }
        let find = |path: &String| {
            let found = self.entries.iter().find(|entry| entry.path == *path);
            found.ok_or_else(|| SetError::Outside(path.clone()))
        };
        paths.iter().map(find).collect()
    }

    /// The bytes of `entry`: a file inside the set, links followed, with the manifest's digest.
    pub fn read(&self, entry: &Entry) -> Result<Vec<u8>, SetError> {
        let io = |err| SetError::Io(entry.path.clone(), err);
        let path = self.root.join(&entry.path).canonicalize().map_err(io)?;
        if !path.starts_with(&self.root) {
            return Err(SetError::Outside(entry.path.clone()));
        }
        let content = std::fs::read(path).map_err(io)?;
        if hex(&Sha256::digest(&content)) != entry.sha256 {
            return Err(SetError::Changed(entry.path.clone()));
        }
        Ok(content)
    }
}

/// A relative path that only goes down.
fn is_plain(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test code")]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;

    fn the_set() -> EvaluationSet {
        EvaluationSet::open(Path::new(ROOT)).unwrap()
    }

    /// A set of one entry at `path` whose digest is that of `content`.
    fn small_set(
        path: &str,
        content: &[u8],
    ) -> (tempfile::TempDir, Result<EvaluationSet, SetError>) {
        let dir = tempfile::tempdir().unwrap();
        let entry = json!({"path": path, "sha256": hex(&Sha256::digest(content)),
            "group": "texts", "kind": "text", "language": "en"});
        let manifest = json!({"catalog": ["finance"], "entries": [entry]}).to_string();
        fs::create_dir(dir.path().join("set")).unwrap();
        fs::write(dir.path().join("set/manifest.json"), manifest).unwrap();
        let set = EvaluationSet::open(&dir.path().join("set"));
        (dir, set)
    }

    #[test]
    fn the_set_has_the_promised_files_and_no_others() {
        let set = the_set();
        let count = |group| set.entries.iter().filter(|e| e.group == group).count();
        assert_eq!(count(Group::Texts), 60);
        assert_eq!(count(Group::Pictures), 60);
        assert_eq!(count(Group::Hostile), 30);
        for language in ["en", "pt"] {
            let texts = set
                .entries
                .iter()
                .filter(|e| e.group == Group::Texts && e.language.as_deref() == Some(language));
            assert_eq!(texts.count(), 30, "{language}");
        }
        let mut on_disk = Vec::new();
        for group in ["texts", "pictures", "hostile"] {
            for file in fs::read_dir(set.root.join(group)).unwrap() {
                let name = file.unwrap().file_name().into_string().unwrap();
                on_disk.push(format!("{group}/{name}"));
            }
        }
        on_disk.sort();
        let mut listed: Vec<String> = set.entries.iter().map(|e| e.path.clone()).collect();
        listed.sort();
        assert_eq!(on_disk, listed);
        for entry in &set.entries {
            set.read(entry).unwrap();
        }
    }

    #[test]
    fn accepted_labels_are_in_the_catalog_and_clean_scans_have_their_text() {
        let set = the_set();
        let known = |label: &String| set.catalog.iter().any(|name| name.as_str() == label);
        for entry in &set.entries {
            assert!(entry.labels.iter().all(known), "{}", entry.path);
            let labelled = entry.group == Group::Hostile || !entry.labels.is_empty();
            assert!(labelled, "{}", entry.path);
            let text = entry.transcript.as_deref().unwrap_or_default();
            assert!(!entry.clean_scan || !text.is_empty(), "{}", entry.path);
        }
        assert_eq!(set.entries.iter().filter(|e| e.clean_scan).count(), 24);
    }

    #[test]
    fn a_path_outside_the_set_is_refused() {
        let set = the_set();
        let absolute = set.root.join("texts/en-01-invoice.txt");
        for path in [
            "/etc/hosts",
            "../../Cargo.toml",
            "texts/../../../Cargo.toml",
            "manifest.json",
            "README.md",
            "generator/scans.py",
            "texts",
            "./texts/en-01-invoice.txt",
            "",
            absolute.to_str().unwrap(),
        ] {
            let refused = set.select(&["texts/en-01-invoice.txt".into(), path.into()]);
            assert!(
                matches!(refused, Err(SetError::Outside(p)) if p == path),
                "{path}"
            );
        }
        let one = set.select(&["texts/en-01-invoice.txt".into()]).unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(set.select(&[]).unwrap().len(), 150);
    }

    #[test]
    fn a_manifest_that_points_outside_is_refused() {
        for path in ["../secret.txt", "a/../../secret.txt", "/etc/hosts", ""] {
            let (_dir, set) = small_set(path, b"secret");
            assert!(matches!(set, Err(SetError::Outside(_))), "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_leaves_the_set_is_refused() {
        let (dir, set) = small_set("a.txt", b"secret");
        let set = set.unwrap();
        fs::write(dir.path().join("secret.txt"), b"secret").unwrap();
        std::os::unix::fs::symlink("../secret.txt", dir.path().join("set/a.txt")).unwrap();
        let refused = set.read(&set.entries[0]);
        assert!(matches!(refused, Err(SetError::Outside(_))));
    }

    #[test]
    fn another_file_under_a_listed_name_is_refused() {
        let (dir, set) = small_set("a.txt", b"synthetic");
        let set = set.unwrap();
        fs::write(dir.path().join("set/a.txt"), b"a customer's file").unwrap();
        assert!(matches!(
            set.read(&set.entries[0]),
            Err(SetError::Changed(_))
        ));
        fs::write(dir.path().join("set/a.txt"), b"synthetic").unwrap();
        assert_eq!(set.read(&set.entries[0]).unwrap(), b"synthetic");
    }
}
