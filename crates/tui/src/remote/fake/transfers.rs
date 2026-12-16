//! The fake's transfers: uploads in [`CHUNK`]-sized steps that resume like the tus resume cache
//! (the same file to the same folder continues from the server's offset), downloads into the
//! fake's local disk through a partial file, folders the caller may only read, and the saved
//! queue.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use uuid::Uuid;

use super::files::local_entry;
use super::{Call, FakeRemote, Inner};
use crate::remote::{EntryKind, RemoteError, RemoteResult, Step, Transfer, Upload};

/// Bytes per fake chunk, so a few KiB already take several steps.
pub const CHUNK: u64 = 16 * 1024;

#[derive(Debug, Default)]
pub(super) struct Transfers {
    uploads: HashMap<Uuid, FakeUpload>,
    /// Like the resume cache: the upload started for a source and destination.
    resumable: HashMap<(PathBuf, Uuid, String), Uuid>,
    /// Bytes in each download's partial file.
    partial: HashMap<PathBuf, u64>,
    read_only: HashSet<Uuid>,
    saved: Vec<Transfer>,
}

#[derive(Debug)]
struct FakeUpload {
    source: PathBuf,
    folder: Uuid,
    name: String,
    size: u64,
    offset: u64,
}

impl FakeRemote {
    /// The caller may read `folder` but not write in it: uploads into it are refused.
    pub fn make_read_only(&self, folder: Uuid) {
        self.lock().transfers.read_only.insert(folder);
    }

    /// The server's offset of the upload in progress for `source`, if any.
    pub fn upload_offset(&self, source: &Path) -> Option<u64> {
        let inner = self.lock();
        let upload = inner
            .transfers
            .uploads
            .values()
            .find(|u| u.source == source)?;
        Some(upload.offset)
    }

    /// The transfers saved by the last `save_queue`.
    pub fn saved(&self) -> Vec<Transfer> {
        self.lock().transfers.saved.clone()
    }

    pub(super) fn begin_upload(
        &self,
        source: &Path,
        folder: Uuid,
        name: &str,
    ) -> RemoteResult<Upload> {
        let call = Call::StartUpload {
            source: source.to_owned(),
            folder,
        };
        let mut inner = self.begin(call)?;
        if !inner.folders.contains_key(&folder) {
            return Err(RemoteError::NotFound);
        }
        if inner.transfers.read_only.contains(&folder) {
            return Err(RemoteError::Forbidden {
                message: "you can only read this folder".into(),
            });
        }
        let size = inner
            .local
            .file(source)
            .map(|f| f.size)
            .ok_or_else(|| RemoteError::Local {
                message: format!("{}: no such file", source.display()),
            })?;
        let key = (source.to_owned(), folder, name.to_owned());
        if let Some(id) = inner.transfers.resumable.get(&key).copied() {
            let offset = inner.transfers.uploads.get(&id).map_or(0, |u| u.offset);
            return Ok(Upload { id, offset });
        }
        if let Some(refused) = super::usage::refusal(&inner, size) {
            return Err(refused);
        }
        let id = inner.id();
        inner.transfers.resumable.insert(key, id);
        inner.transfers.uploads.insert(
            id,
            FakeUpload {
                source: source.to_owned(),
                folder,
                name: name.to_owned(),
                size,
                offset: 0,
            },
        );
        Ok(Upload { id, offset: 0 })
    }

    pub(super) fn send_chunk(
        &self,
        source: &Path,
        upload: Uuid,
        offset: u64,
    ) -> RemoteResult<Step> {
        let call = Call::UploadChunk {
            source: source.to_owned(),
            offset,
        };
        let mut inner = self.begin(call)?;
        let state = inner
            .transfers
            .uploads
            .get_mut(&upload)
            .ok_or(RemoteError::NotFound)?;
        if state.offset != offset {
            return Err(RemoteError::Rejected {
                status: 409,
                message: format!("the upload is at offset {}", state.offset),
            });
        }
        state.offset = (offset + CHUNK).min(state.size);
        let step = Step {
            offset: state.offset,
            complete: state.offset == state.size,
        };
        if step.complete {
            finish_upload(&mut inner, upload);
        }
        Ok(step)
    }

    /// Whether the resume cache names an upload for `source`.
    pub fn resumable(&self, source: &Path) -> bool {
        let inner = self.lock();
        inner.transfers.resumable.keys().any(|(s, ..)| s == source)
    }

    /// Discards `upload`, or the one the resume entry names for `transfer`.
    pub(super) fn drop_upload(
        &self,
        transfer: &Transfer,
        upload: Option<Uuid>,
    ) -> RemoteResult<()> {
        let key = (
            transfer.local.clone(),
            transfer.remote,
            transfer.name.clone(),
        );
        let cached = self.lock().transfers.resumable.get(&key).copied();
        let Some(upload) = upload.or(cached) else {
            return Ok(());
        };
        let mut inner = self.begin(Call::CancelUpload(upload))?;
        inner.transfers.uploads.remove(&upload);
        inner.transfers.resumable.retain(|_, id| *id != upload);
        Ok(())
    }

    pub(super) fn begin_download(&self, transfer: &Transfer) -> RemoteResult<u64> {
        let dest = &transfer.local;
        let call = Call::StartDownload {
            file: transfer.remote,
            dest: dest.clone(),
        };
        let inner = self.begin(call)?;
        readable_file(&inner, transfer.remote)?;
        if !dest.parent().is_some_and(|dir| inner.local.has_dir(dir)) {
            return Err(RemoteError::Local {
                message: format!("{}: no such directory", dest.display()),
            });
        }
        if inner.local.file(dest).is_some() {
            return Err(already_exists(dest));
        }
        Ok(inner.transfers.partial.get(dest).copied().unwrap_or(0))
    }

    pub(super) fn fetch_chunk(&self, transfer: &Transfer, offset: u64) -> RemoteResult<Step> {
        let (file, dest, size) = (transfer.remote, &transfer.local, transfer.size);
        let mut inner = self.begin(Call::DownloadChunk { file, offset })?;
        readable_file(&inner, file)?;
        let next = (offset + CHUNK).min(size);
        let complete = next == size;
        if complete {
            if inner.local.file(dest).is_some() {
                return Err(already_exists(dest));
            }
            inner.transfers.partial.remove(dest);
            if let (Some(dir), Some(name)) =
                (dest.parent(), dest.file_name().and_then(|n| n.to_str()))
            {
                inner.local.put(dir, local_entry(name, false, size, 3));
            }
        } else {
            inner.transfers.partial.insert(dest.clone(), next);
        }
        Ok(Step {
            offset: next,
            complete,
        })
    }

    pub(super) fn drop_download(&self, transfer: &Transfer) -> RemoteResult<()> {
        let dest = &transfer.local;
        let mut inner = self.begin(Call::CancelDownload(dest.clone()))?;
        inner.transfers.partial.remove(dest);
        Ok(())
    }

    /// Whether a partial file exists for a download into `dest`.
    pub fn has_partial(&self, dest: &Path) -> bool {
        self.lock().transfers.partial.contains_key(dest)
    }

    pub(super) fn saved_queue(&self) -> RemoteResult<Vec<Transfer>> {
        Ok(self.begin(Call::LoadQueue)?.transfers.saved.clone())
    }

    pub(super) fn keep_queue(&self, transfers: Vec<Transfer>) -> RemoteResult<()> {
        self.begin(Call::SaveQueue)?.transfers.saved = transfers;
        Ok(())
    }
}

/// The upload is complete: the file appears in its folder and the resume entry goes.
fn finish_upload(inner: &mut Inner, upload: Uuid) {
    let Some(done) = inner.transfers.uploads.remove(&upload) else {
        return;
    };
    inner.transfers.resumable.retain(|_, id| *id != upload);
    let entry = inner.entry(&done.name, EntryKind::File, done.size);
    inner.attach(done.folder, entry, true);
    super::usage::charge(inner, done.size);
}

fn already_exists(dest: &Path) -> RemoteError {
    RemoteError::Local {
        message: format!(
            "{}: already exists; a download never replaces a local file",
            dest.display()
        ),
    }
}

/// `file` is a file the caller can read; anything else is `NotFound`, as on the server.
fn readable_file(inner: &Inner, file: Uuid) -> RemoteResult<()> {
    let found =
        inner.folders.values().flatten().any(|(entry, readable)| {
            entry.id == file && *readable && entry.kind == EntryKind::File
        });
    if found {
        Ok(())
    } else {
        Err(RemoteError::NotFound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::fake::LOCAL_HOME;

    #[test]
    fn an_upload_resumes_from_the_server_offset_and_lands_in_its_folder() {
        let fake = FakeRemote::demo();
        let root = fake.root_id();
        let source = fake.add_local_file(Path::new(LOCAL_HOME), "big.bin", 2 * CHUNK + 5);
        let upload = fake.begin_upload(&source, root, "big.bin").unwrap();
        assert_eq!(upload.offset, 0);
        let step = fake.send_chunk(&source, upload.id, 0).unwrap();
        assert_eq!((step.offset, step.complete), (CHUNK, false));
        // A restart asks again and continues where the server is.
        let again = fake.begin_upload(&source, root, "big.bin").unwrap();
        assert_eq!(
            again,
            Upload {
                id: upload.id,
                offset: CHUNK
            }
        );
        assert!(matches!(
            fake.send_chunk(&source, upload.id, 0),
            Err(RemoteError::Rejected { status: 409, .. })
        ));
        fake.send_chunk(&source, upload.id, CHUNK).unwrap();
        let last = fake.send_chunk(&source, upload.id, 2 * CHUNK).unwrap();
        assert!(last.complete);
        assert_eq!(fake.upload_offset(&source), None);
        let inner = fake.lock();
        assert!(
            inner.folders[&root]
                .iter()
                .any(|(e, _)| e.name == "big.bin")
        );
    }

    #[test]
    fn uploads_into_a_read_only_folder_are_refused() {
        let fake = FakeRemote::demo();
        let root = fake.root_id();
        fake.make_read_only(root);
        let source = Path::new(LOCAL_HOME).join("notes.md");
        assert!(matches!(
            fake.begin_upload(&source, root, "notes.md"),
            Err(RemoteError::Forbidden { .. })
        ));
    }

    #[test]
    fn a_download_continues_its_partial_file_and_appears_locally() {
        let fake = FakeRemote::demo();
        let file = fake.add_file(fake.root_id(), "video.mp4", CHUNK + 1);
        let t = download(file, "video.mp4", CHUNK + 1);
        assert_eq!(fake.begin_download(&t).unwrap(), 0);
        fake.fetch_chunk(&t, 0).unwrap();
        assert_eq!(fake.begin_download(&t).unwrap(), CHUNK);
        assert!(fake.local_file(&t.local).is_none());
        assert!(fake.fetch_chunk(&t, CHUNK).unwrap().complete);
        assert_eq!(fake.local_file(&t.local).map(|f| f.size), Some(CHUNK + 1));
        let unknown = Transfer {
            remote: Uuid::nil(),
            ..download(file, "other.mp4", 1)
        };
        assert_eq!(fake.begin_download(&unknown), Err(RemoteError::NotFound));
    }

    #[test]
    fn a_download_never_replaces_a_local_file() {
        let fake = FakeRemote::demo();
        let file = fake.add_file(fake.root_id(), "notes.md", 10);
        let t = download(file, "notes.md", 10);
        assert!(matches!(
            fake.begin_download(&t),
            Err(RemoteError::Local { message }) if message.contains("already exists")
        ));
    }

    #[test]
    fn cancelling_without_an_upload_id_uses_the_resume_entry() {
        let fake = FakeRemote::demo();
        let root = fake.root_id();
        let source = fake.add_local_file(Path::new(LOCAL_HOME), "big.bin", 2 * CHUNK);
        let upload = fake.begin_upload(&source, root, "big.bin").unwrap();
        fake.send_chunk(&source, upload.id, 0).unwrap();
        let t = Transfer {
            direction: crate::remote::Direction::Upload,
            name: "big.bin".into(),
            size: 2 * CHUNK,
            local: source.clone(),
            remote: root,
            version: None,
        };
        fake.drop_upload(&t, None).unwrap();
        assert_eq!(fake.upload_offset(&source), None);
        assert!(!fake.resumable(&source));
        // Nothing left to discard is fine.
        fake.drop_upload(&t, None).unwrap();
    }

    fn download(file: Uuid, name: &str, size: u64) -> Transfer {
        Transfer {
            direction: crate::remote::Direction::Download,
            name: name.into(),
            size,
            local: Path::new(LOCAL_HOME).join(name),
            remote: file,
            version: Some(Uuid::from_u128(99)),
        }
    }
}
