//! `sync <local> <remote>` (task 3.6): make a remote folder match a local one.
//!
//! The plan comes first and `--dry-run` stops there, so a dry run is the same code without the
//! execute step. Files compare by size, then by the SHA-256 that `sync` records in the
//! `cli.sync` namespace after each upload (decision C13): another size is changed; the same
//! size costs one read of `cli.sync` and a local hash; no `cli.sync` counts as changed, so a
//! file uploaded by other means is uploaded once, then stable. The record also names the
//! version it describes, so a newer version uploaded by someone else counts as changed. A file
//! whose hash after the upload differs from the hash before it changed while it was sent: it
//! gets no record, so the next run uploads it again. Remote nodes missing locally are
//! trashed only with `--delete` (a folder's descendants go with it). Symbolic links and
//! unfinished downloads (`*.rustdrive-part`) are skipped.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use rustdrive_client::UploadTarget;
use rustdrive_client::types::files::{CreateFileRequest, CreateKind, File, FileKind};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::cp::{local_failure, upload};
use crate::args::SyncArgs;
use crate::exit::{Exit, Failure};
use crate::output::Io;
use crate::paths::RemotePath;
use crate::pretty::{self, Line, Span, Tone};
use crate::remote::Lookup;
use crate::session::{Connection, Context};

/// The namespace `sync` records content hashes in.
pub const SYNC_NAMESPACE: &str = "cli.sync";
const PART_SUFFIX: &str = ".rustdrive-part";
const HASH_BUFFER: usize = 1 << 20;

/// A local file or folder, by its `/`-separated path below the synced folder.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalEntry {
    rel: String,
    path: PathBuf,
    /// `None` for a folder.
    size: Option<u64>,
}

/// What one plan step does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    Mkdir,
    Upload,
    Update,
    Trash,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Action {
    step: Step,
    rel: String,
    /// The local file of an upload or update.
    local: Option<PathBuf>,
    /// The remote node of an update or trash.
    remote: Option<Uuid>,
    /// The local file's content, when the plan already hashed it.
    content: Option<Content>,
}

impl Action {
    fn new(step: Step, rel: &str) -> Self {
        Self {
            step,
            rel: rel.to_owned(),
            local: None,
            remote: None,
            content: None,
        }
    }
}

/// A local file's SHA-256 (hex) and the byte count that was hashed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Content {
    sha256: String,
    size: u64,
}

/// Files of equal size whose `cli.sync` hash decides.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    rel: String,
    local: PathBuf,
    remote: Uuid,
    /// The remote file's current version.
    version: Option<Uuid>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Diff {
    actions: Vec<Action>,
    candidates: Vec<Candidate>,
    unchanged: usize,
}

/// What `sync` prints.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    dry_run: bool,
    actions: Vec<ReportedAction>,
    unchanged: usize,
}

#[derive(Debug, Serialize)]
struct ReportedAction {
    action: Step,
    path: String,
}

pub async fn run(args: SyncArgs, ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    let local = scan_local(&args.local)?;
    let mut connection = ctx.connect().await?;
    let root = remote_root(&mut connection, &args.remote).await?;
    let remote = match &root {
        Some(root) => scan_remote(&connection, root.id).await?,
        None => BTreeMap::new(),
    };
    let mut diff = diff(&local, &remote, args.delete)?;
    if root.is_none() {
        diff.actions.insert(0, Action::new(Step::Mkdir, ""));
    }
    let mut actions = settle(&connection, diff.candidates, &mut diff.unchanged).await?;
    diff.actions.append(&mut actions);
    order(&mut diff.actions);
    if !args.dry_run {
        let folders = folder_ids(root.as_ref(), &remote);
        execute(
            &mut connection,
            ctx,
            io,
            &args.remote,
            &diff.actions,
            folders,
        )
        .await?;
    }
    let report = Report {
        dry_run: args.dry_run,
        actions: diff
            .actions
            .iter()
            .map(|a| ReportedAction {
                action: a.step,
                path: remote_path(&args.remote, &a.rel),
            })
            .collect(),
        unchanged: diff.unchanged,
    };
    ctx.output.show(io, &report, render, styled)
}

fn render(report: &Report) -> String {
    let mut lines: Vec<String> = report
        .actions
        .iter()
        .map(|a| format!("{} {}", step_name(a.action), a.path))
        .collect();
    let summary = format!(
        "{} {}, {} unchanged",
        report.actions.len(),
        outcome(report),
        report.unchanged
    );
    lines.push(summary);
    lines.join("\n")
}

/// Each step's word colored (upload green, update yellow, trash red), the summary bold.
fn styled(report: &Report) -> Option<String> {
    let mut lines: Vec<Line> = report
        .actions
        .iter()
        .map(|a| {
            let step = step_name(a.action);
            vec![Span::status(step), Span::plain(format!(" {}", a.path))]
        })
        .collect();
    let tone = if report.dry_run {
        Tone::Warn
    } else {
        Tone::Good
    };
    lines.push(vec![
        Span::new(
            format!("{} {}", report.actions.len(), outcome(report)),
            tone,
        ),
        Span::muted(format!(", {} unchanged", report.unchanged)),
    ]);
    pretty::lines(&lines)
}

fn outcome(report: &Report) -> &'static str {
    if report.dry_run {
        "planned (dry run, nothing changed)"
    } else {
        "done"
    }
}

fn step_name(step: Step) -> &'static str {
    match step {
        Step::Mkdir => "mkdir",
        Step::Upload => "upload",
        Step::Update => "update",
        Step::Trash => "trash",
    }
}

fn remote_path(root: &RemotePath, rel: &str) -> String {
    let root = root.to_string();
    match (rel.is_empty(), root.ends_with('/')) {
        (true, _) => root,
        (false, true) => format!("{root}{rel}"),
        (false, false) => format!("{root}/{rel}"),
    }
}

// --- scanning ---------------------------------------------------------------------------------

/// Every file and folder under `root`, parents before children, by name.
fn scan_local(root: &Path) -> Result<Vec<LocalEntry>, Failure> {
    let metadata = fs::metadata(root).map_err(|e| local_failure(root, &e))?;
    if !metadata.is_dir() {
        return Err(Failure::new(
            Exit::Failure,
            format!("{} is not a folder", root.display()),
        ));
    }
    let mut entries = Vec::new();
    walk_local(root, "", &mut entries)?;
    Ok(entries)
}

fn walk_local(dir: &Path, prefix: &str, entries: &mut Vec<LocalEntry>) -> Result<(), Failure> {
    let mut children: Vec<_> = fs::read_dir(dir)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|e| local_failure(dir, &e))?;
    children.sort_by_key(fs::DirEntry::file_name);
    for child in children {
        let path = child.path();
        let name = child.file_name().into_string().map_err(|_| {
            Failure::new(
                Exit::Failure,
                format!("{}: the name is not UTF-8", path.display()),
            )
        })?;
        let kind = child.file_type().map_err(|e| local_failure(&path, &e))?;
        if kind.is_symlink() || name.ends_with(PART_SUFFIX) {
            continue;
        }
        let rel = join(prefix, &name);
        if kind.is_dir() {
            entries.push(LocalEntry {
                rel: rel.clone(),
                path: path.clone(),
                size: None,
            });
            walk_local(&path, &rel, entries)?;
        } else {
            let size = child
                .metadata()
                .map_err(|e| local_failure(&path, &e))?
                .len();
            entries.push(LocalEntry {
                rel,
                path,
                size: Some(size),
            });
        }
    }
    Ok(())
}

fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    }
}

/// The remote folder; `None` when it is missing but its parent exists (the plan creates it).
async fn remote_root(
    connection: &mut Connection,
    path: &RemotePath,
) -> Result<Option<File>, Failure> {
    match connection.lookup(path).await? {
        Lookup::Found(folder) if folder.kind == FileKind::Folder => Ok(Some(folder)),
        Lookup::Found(_) => Err(Failure::new(
            Exit::Failure,
            format!("{path} is not a folder"),
        )),
        Lookup::Missing { .. } => Ok(None),
    }
}

/// Every live node under `root`, by `/`-separated path.
async fn scan_remote(
    connection: &Connection,
    root: Uuid,
) -> Result<BTreeMap<String, File>, Failure> {
    let mut found = BTreeMap::new();
    let mut folders = vec![(root, String::new())];
    while let Some((folder, prefix)) = folders.pop() {
        for child in connection.children(folder, false).await? {
            let rel = join(&prefix, &child.name);
            if child.kind == FileKind::Folder {
                folders.push((child.id, rel.clone()));
            }
            found.insert(rel, child);
        }
    }
    Ok(found)
}

// --- planning ---------------------------------------------------------------------------------

/// The plan before hashes: what clearly changed, and the equal-size files to compare.
fn diff(
    local: &[LocalEntry],
    remote: &BTreeMap<String, File>,
    delete: bool,
) -> Result<Diff, Failure> {
    let mut diff = Diff::default();
    for entry in local {
        compare_entry(entry, remote.get(&entry.rel), &mut diff)?;
    }
    if delete {
        diff.actions.extend(trashes(local, remote));
    }
    Ok(diff)
}

fn compare_entry(
    entry: &LocalEntry,
    remote: Option<&File>,
    diff: &mut Diff,
) -> Result<(), Failure> {
    let remote_kind = remote.map(|f| f.kind);
    match (entry.size, remote) {
        (None, None) => diff.actions.push(Action::new(Step::Mkdir, &entry.rel)),
        (None, Some(_)) if remote_kind == Some(FileKind::Folder) => {}
        (Some(_), None) => diff.actions.push(Action {
            local: Some(entry.path.clone()),
            ..Action::new(Step::Upload, &entry.rel)
        }),
        (Some(size), Some(file)) if file.kind == FileKind::File => {
            if file.size == size {
                diff.candidates.push(Candidate {
                    rel: entry.rel.clone(),
                    local: entry.path.clone(),
                    remote: file.id,
                    version: file.current_version_id,
                });
            } else {
                diff.actions
                    .push(update(&entry.rel, &entry.path, file.id, None));
            }
        }
        (_, Some(_)) => {
            return Err(Failure::new(
                Exit::Failure,
                format!(
                    "{}: a folder on one side and a file on the other; sync changed nothing",
                    entry.rel
                ),
            ));
        }
    }
    Ok(())
}

fn update(rel: &str, local: &Path, remote: Uuid, content: Option<Content>) -> Action {
    Action {
        local: Some(local.to_owned()),
        remote: Some(remote),
        content,
        ..Action::new(Step::Update, rel)
    }
}

/// Remote nodes missing locally, outermost only: trashing a folder trashes what is in it.
fn trashes(local: &[LocalEntry], remote: &BTreeMap<String, File>) -> Vec<Action> {
    let present: std::collections::HashSet<&str> = local.iter().map(|e| e.rel.as_str()).collect();
    let mut trashed: Vec<String> = Vec::new();
    let mut actions = Vec::new();
    for (rel, file) in remote {
        let inside_trashed = trashed.iter().any(|t| rel.starts_with(&format!("{t}/")));
        if present.contains(rel.as_str()) || inside_trashed {
            continue;
        }
        trashed.push(rel.clone());
        actions.push(Action {
            remote: Some(file.id),
            ..Action::new(Step::Trash, rel)
        });
    }
    actions
}

/// Decides the equal-size files: unchanged when `cli.sync` records the local hash and size for
/// the remote's current version.
async fn settle(
    connection: &Connection,
    candidates: Vec<Candidate>,
    unchanged: &mut usize,
) -> Result<Vec<Action>, Failure> {
    let mut actions = Vec::new();
    for candidate in candidates {
        let recorded = recorded_hash(connection, candidate.remote).await?;
        let content = hash_file(&candidate.local).await?;
        if recorded == Some(sync_record(&content, candidate.version)) {
            *unchanged += 1;
        } else {
            let action = update(
                &candidate.rel,
                &candidate.local,
                candidate.remote,
                Some(content),
            );
            actions.push(action);
        }
    }
    Ok(actions)
}

/// The `cli.sync` document of a remote file, if it has one.
async fn recorded_hash(connection: &Connection, file: Uuid) -> Result<Option<Value>, Failure> {
    match connection.client.get_metadata(file, SYNC_NAMESPACE).await {
        Ok(doc) => Ok(Some(doc.doc)),
        Err(e) if e.status() == Some(404) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The `cli.sync` document of a file version with this content.
fn sync_record(content: &Content, version: Option<Uuid>) -> Value {
    json!({ "sha256": content.sha256, "size": content.size, "versionId": version })
}

/// The record to keep after an upload: `None` when the file changed while it was sent (the
/// hash before and after differ, or the server stored another size), so the next run uploads
/// it again instead of trusting a hash of bytes that were never sent.
fn verified_record(before: &Content, after: &Content, uploaded: &File) -> Option<Value> {
    (before == after && uploaded.size == after.size)
        .then(|| sync_record(after, uploaded.current_version_id))
}

/// Folders, then uploads and updates, then trashes; each group in path order, so parents come
/// before their children.
fn order(actions: &mut [Action]) {
    let rank = |step: Step| match step {
        Step::Mkdir => 0,
        Step::Upload | Step::Update => 1,
        Step::Trash => 2,
    };
    actions.sort_by(|a, b| (rank(a.step), &a.rel).cmp(&(rank(b.step), &b.rel)));
}

// --- executing --------------------------------------------------------------------------------

/// Folder IDs by path, the synced folder itself under `""`.
fn folder_ids(root: Option<&File>, remote: &BTreeMap<String, File>) -> HashMap<String, Uuid> {
    let mut ids: HashMap<String, Uuid> = remote
        .iter()
        .filter(|(_, f)| f.kind == FileKind::Folder)
        .map(|(rel, f)| (rel.clone(), f.id))
        .collect();
    if let Some(root) = root {
        ids.insert(String::new(), root.id);
    }
    ids
}

async fn execute(
    connection: &mut Connection,
    ctx: Context<'_>,
    io: &mut Io<'_>,
    root: &RemotePath,
    actions: &[Action],
    mut folders: HashMap<String, Uuid>,
) -> Result<(), Failure> {
    for action in actions {
        match action.step {
            Step::Mkdir => {
                let id = mkdir(connection, root, &action.rel, &folders).await?;
                folders.insert(action.rel.clone(), id);
            }
            Step::Upload | Step::Update => {
                send(connection, ctx, io, action, &folders).await?;
            }
            Step::Trash => {
                let id = required(action.remote, &action.rel)?;
                connection.client.trash_file(id).await?;
            }
        }
    }
    Ok(())
}

/// Creates the folder at `rel` (`""`: the synced folder itself, in its remote parent).
async fn mkdir(
    connection: &mut Connection,
    root: &RemotePath,
    rel: &str,
    folders: &HashMap<String, Uuid>,
) -> Result<Uuid, Failure> {
    let (parent_id, name) = if rel.is_empty() {
        match connection.lookup(root).await? {
            Lookup::Missing { parent, name } => (parent.id, name),
            Lookup::Found(folder) => return Ok(folder.id),
        }
    } else {
        let (parent, name) = split(rel);
        (folder_of(folders, parent)?, name.to_owned())
    };
    let request = CreateFileRequest {
        name,
        parent_id,
        kind: CreateKind::Folder,
        shortcut_target_id: None,
        description: None,
    };
    Ok(connection.client.create_file(&request, None).await?.id)
}

/// Uploads one file, then records its hash in `cli.sync` if it did not change meanwhile.
async fn send(
    connection: &Connection,
    ctx: Context<'_>,
    io: &mut Io<'_>,
    action: &Action,
    folders: &HashMap<String, Uuid>,
) -> Result<(), Failure> {
    let local = action
        .local
        .as_deref()
        .ok_or_else(|| Failure::new(Exit::Failure, "an upload without a local file"))?;
    let target = if let Some(file_id) = action.remote {
        UploadTarget::NewVersion { file_id }
    } else {
        let (parent, name) = split(&action.rel);
        UploadTarget::NewFile {
            parent_id: folder_of(folders, parent)?,
            name: name.to_owned(),
        }
    };
    let before = match &action.content {
        Some(content) => content.clone(),
        None => hash_file(local).await?,
    };
    let mut progress = ctx.output.progress(io);
    let file = upload(connection, ctx.env, local, target, &mut progress).await?;
    drop(progress);
    let after = hash_file(local).await?;
    let Some(record) = verified_record(&before, &after, &file) else {
        return Ok(());
    };
    connection
        .client
        .put_metadata(file.id, SYNC_NAMESPACE, &record, None)
        .await?;
    Ok(())
}

/// `("a/b", "c")` for `a/b/c`, `("", "c")` for `c`.
fn split(rel: &str) -> (&str, &str) {
    rel.rsplit_once('/').unwrap_or(("", rel))
}

fn folder_of(folders: &HashMap<String, Uuid>, rel: &str) -> Result<Uuid, Failure> {
    folders
        .get(rel)
        .copied()
        .ok_or_else(|| Failure::new(Exit::Failure, format!("no remote folder for `{rel}`")))
}

fn required(id: Option<Uuid>, rel: &str) -> Result<Uuid, Failure> {
    id.ok_or_else(|| Failure::new(Exit::Failure, format!("no remote node for `{rel}`")))
}

/// The content of a local file, hashed off the runtime thread.
async fn hash_file(path: &Path) -> Result<Content, Failure> {
    let owned = path.to_owned();
    tokio::task::spawn_blocking(move || sha256_file(&owned))
        .await
        .map_err(|e| Failure::new(Exit::Failure, e.to_string()))?
        .map_err(|e| local_failure(path, &e))
}

fn sha256_file(path: &Path) -> std::io::Result<Content> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; HASH_BUFFER];
    let mut size = 0;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            let sha256 = hex::encode(hasher.finalize());
            return Ok(Content { sha256, size });
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::OffsetDateTime;

    fn remote(id: u128, name: &str, kind: FileKind, size: u64) -> File {
        File {
            id: Uuid::from_u128(id),
            name: name.into(),
            kind,
            drive_id: Uuid::nil(),
            parent_id: None,
            mime_type: None,
            size,
            etag: "e".into(),
            current_version_id: None,
            shortcut_target_id: None,
            description: None,
            starred: false,
            trashed: false,
            trashed_at: None,
            confidential: false,
            has_thumbnail: false,
            can_describe: false,
            created_by: "alice".into(),
            created_at: OffsetDateTime::UNIX_EPOCH,
            modified_at: OffsetDateTime::UNIX_EPOCH,
            labels: None,
            metadata: None,
        }
    }

    fn local(rel: &str, size: Option<u64>) -> LocalEntry {
        LocalEntry {
            rel: rel.into(),
            path: PathBuf::from("/l").join(rel),
            size,
        }
    }

    fn steps(actions: &[Action]) -> Vec<(Step, &str)> {
        actions.iter().map(|a| (a.step, a.rel.as_str())).collect()
    }

    #[test]
    fn new_files_and_folders_are_created_and_other_sizes_updated() {
        let local = [
            local("a.txt", Some(3)),
            local("docs", None),
            local("docs/b.txt", Some(5)),
            local("same.txt", Some(7)),
        ];
        let remote = BTreeMap::from([
            ("a.txt".to_owned(), remote(1, "a.txt", FileKind::File, 4)),
            (
                "same.txt".to_owned(),
                remote(2, "same.txt", FileKind::File, 7),
            ),
        ]);
        let diff = diff(&local, &remote, false).unwrap();
        assert_eq!(
            steps(&diff.actions),
            [
                (Step::Update, "a.txt"),
                (Step::Mkdir, "docs"),
                (Step::Upload, "docs/b.txt")
            ]
        );
        assert_eq!(diff.actions[0].remote, Some(Uuid::from_u128(1)));
        assert_eq!(diff.candidates.len(), 1);
        assert_eq!(diff.candidates[0].rel, "same.txt");
    }

    #[test]
    fn remote_extras_are_trashed_only_with_delete_and_outermost_only() {
        let remote = BTreeMap::from([
            ("old".to_owned(), remote(1, "old", FileKind::Folder, 0)),
            (
                "old/x.txt".to_owned(),
                remote(2, "x.txt", FileKind::File, 1),
            ),
            ("keep".to_owned(), remote(3, "keep", FileKind::Folder, 0)),
            (
                "keep/gone.txt".to_owned(),
                remote(4, "gone.txt", FileKind::File, 1),
            ),
        ]);
        let local = [local("keep", None)];
        assert_eq!(diff(&local, &remote, false).unwrap().actions, []);
        let with_delete = diff(&local, &remote, true).unwrap();
        assert_eq!(
            steps(&with_delete.actions),
            [(Step::Trash, "keep/gone.txt"), (Step::Trash, "old")]
        );
    }

    #[test]
    fn a_file_against_a_folder_stops_the_sync() {
        let folder = BTreeMap::from([("a".to_owned(), remote(1, "a", FileKind::Folder, 0))]);
        let err = diff(&[local("a", Some(1))], &folder, false).unwrap_err();
        assert!(err.message.contains("changed nothing"), "{err}");
        let file = BTreeMap::from([("a".to_owned(), remote(1, "a", FileKind::File, 1))]);
        assert!(diff(&[local("a", None)], &file, false).is_err());
    }

    #[test]
    fn folders_come_first_then_transfers_then_trashes() {
        let mut actions = vec![
            Action::new(Step::Trash, "z"),
            Action::new(Step::Upload, "a/b/c.txt"),
            Action::new(Step::Mkdir, "a/b"),
            Action::new(Step::Mkdir, "a"),
            Action::new(Step::Update, "a/a.txt"),
        ];
        order(&mut actions);
        assert_eq!(
            steps(&actions),
            [
                (Step::Mkdir, "a"),
                (Step::Mkdir, "a/b"),
                (Step::Update, "a/a.txt"),
                (Step::Upload, "a/b/c.txt"),
                (Step::Trash, "z")
            ]
        );
    }

    #[test]
    fn the_local_scan_skips_links_and_partial_downloads() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/b.txt"), b"bb").unwrap();
        fs::write(dir.path().join("a.txt"), b"a").unwrap();
        fs::write(dir.path().join("c.txt.rustdrive-part"), b"x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("a.txt"), dir.path().join("link")).unwrap();
        let entries = scan_local(dir.path()).unwrap();
        let seen: Vec<_> = entries.iter().map(|e| (e.rel.as_str(), e.size)).collect();
        assert_eq!(
            seen,
            [("a.txt", Some(1)), ("sub", None), ("sub/b.txt", Some(2))]
        );
        assert!(scan_local(&dir.path().join("a.txt")).is_err());
    }

    #[test]
    fn the_record_is_hash_and_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("abc");
        fs::write(&path, b"abc").unwrap();
        let content = sha256_file(&path).unwrap();
        let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(
            content,
            Content {
                sha256: sha.into(),
                size: 3
            }
        );
        let version = Uuid::from_u128(9);
        assert_eq!(
            sync_record(&content, Some(version)),
            json!({"sha256": sha, "size": 3, "versionId": version})
        );
    }

    #[test]
    fn a_file_that_changed_during_its_upload_gets_no_record() {
        let content = |sha: &str, size| Content {
            sha256: sha.into(),
            size,
        };
        let mut uploaded = remote(1, "a.txt", FileKind::File, 3);
        uploaded.current_version_id = Some(Uuid::from_u128(7));
        let before = content("aaa", 3);
        assert_eq!(
            verified_record(&before, &content("aaa", 3), &uploaded),
            Some(sync_record(&before, uploaded.current_version_id))
        );
        assert_eq!(
            verified_record(&before, &content("bbb", 3), &uploaded),
            None
        );
        assert_eq!(
            verified_record(&before, &content("aaa", 4), &uploaded),
            None
        );
        uploaded.size = 4;
        assert_eq!(
            verified_record(&before, &content("aaa", 3), &uploaded),
            None
        );
    }

    #[test]
    fn reports_name_remote_paths() {
        let root: RemotePath = "drive:/docs".parse().unwrap();
        assert_eq!(remote_path(&root, ""), "drive:/docs");
        assert_eq!(remote_path(&root, "a/b.txt"), "drive:/docs/a/b.txt");
        let top = RemotePath::personal_root();
        assert_eq!(remote_path(&top, "a.txt"), "drive:/a.txt");
        let report = Report {
            dry_run: true,
            actions: vec![ReportedAction {
                action: Step::Upload,
                path: "drive:/docs/a.txt".into(),
            }],
            unchanged: 2,
        };
        assert_eq!(
            render(&report),
            "upload drive:/docs/a.txt\n1 planned (dry run, nothing changed), 2 unchanged"
        );
        assert_eq!(
            crate::pretty::visible(&styled(&report).unwrap()),
            "[1;32]upload[/] drive:/docs/a.txt\n\
             [1;33]1 planned (dry run, nothing changed)[2], 2 unchanged[/]"
        );
    }
}
