//! The fake's content area (preview): file bytes with a MIME type, metadata documents and
//! annotations. Nodes the caller cannot read are `NotFound`, as on the server.

use std::collections::HashMap;

use uuid::Uuid;

use super::{Call, FakeRemote, Inner};
use crate::remote::{
    AnnotationRow, FileDetails, MetadataDoc, RemoteEntry, RemoteError, RemoteResult,
};

#[derive(Debug, Default)]
pub(super) struct Content {
    nodes: HashMap<Uuid, Stored>,
}

#[derive(Debug, Default)]
struct Stored {
    mime_type: Option<String>,
    bytes: Vec<u8>,
    metadata: Vec<MetadataDoc>,
    annotations: Vec<AnnotationRow>,
}

impl FakeRemote {
    /// Gives a file its content and MIME type; its size becomes the content's length.
    pub fn set_content(&self, file: Uuid, mime_type: &str, bytes: &[u8]) {
        let mut inner = self.lock();
        inner.entry_mut(file).size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        let stored = inner.content.nodes.entry(file).or_default();
        stored.mime_type = Some(mime_type.to_owned());
        stored.bytes = bytes.to_vec();
    }

    /// Adds a metadata namespace's document, already formatted as indented JSON.
    pub fn add_metadata(&self, node: Uuid, namespace: &str, json: &str) {
        let mut inner = self.lock();
        let stored = inner.content.nodes.entry(node).or_default();
        stored.metadata.push(MetadataDoc {
            namespace: namespace.to_owned(),
            json: json.to_owned(),
        });
    }

    pub fn add_annotation(&self, file: Uuid, annotation: AnnotationRow) {
        let mut inner = self.lock();
        let stored = inner.content.nodes.entry(file).or_default();
        stored.annotations.push(annotation);
    }

    /// The sample content of `rustdrive tui --demo`: a Markdown README with metadata.
    /// The listed size stays as the demo drive sets it, so the browser's frames do not change.
    pub(super) fn add_demo_content(&self, readme: Uuid) {
        {
            let mut inner = self.lock();
            let stored = inner.content.nodes.entry(readme).or_default();
            stored.mime_type = Some("text/markdown".to_owned());
            stored.bytes = DEMO_README.as_bytes().to_vec();
        }
        self.add_metadata(readme, "docs", "{\n  \"audience\": \"everyone\"\n}");
    }

    pub(super) fn details(&self, file: Uuid) -> RemoteResult<FileDetails> {
        let inner = self.begin(Call::FileDetails(file))?;
        let entry = inner.readable(file)?;
        let stored = inner.content.nodes.get(&file);
        Ok(FileDetails {
            id: entry.id,
            name: entry.name.clone(),
            kind: entry.kind,
            mime_type: stored.and_then(|s| s.mime_type.clone()),
            size: entry.size,
            metadata: stored.map(|s| s.metadata.clone()).unwrap_or_default(),
        })
    }

    pub(super) fn text(&self, file: Uuid, limit: u64) -> RemoteResult<Option<String>> {
        let inner = self.begin(Call::ReadText(file))?;
        inner.readable(file)?;
        let bytes = inner.content.nodes.get(&file).map_or(&[][..], |s| &s.bytes);
        let end = usize::try_from(limit).map_or(bytes.len(), |limit| limit.min(bytes.len()));
        Ok(String::from_utf8(bytes[..end].to_vec()).ok())
    }

    pub(super) fn bytes(&self, file: Uuid, limit: u64) -> RemoteResult<Vec<u8>> {
        let inner = self.begin(Call::ReadBytes(file))?;
        inner.readable(file)?;
        let bytes = inner.content.nodes.get(&file).map_or(&[][..], |s| &s.bytes);
        let end = usize::try_from(limit).map_or(bytes.len(), |limit| limit.min(bytes.len()));
        Ok(bytes[..end].to_vec())
    }

    pub(super) fn annotation_rows(&self, file: Uuid) -> RemoteResult<Vec<AnnotationRow>> {
        let inner = self.begin(Call::Annotations(file))?;
        inner.readable(file)?;
        let stored = inner.content.nodes.get(&file);
        Ok(stored.map(|s| s.annotations.clone()).unwrap_or_default())
    }
}

impl Inner {
    /// The entry `id`, or `NotFound` when it does not exist or the caller cannot read it.
    pub(super) fn readable(&self, id: Uuid) -> RemoteResult<&RemoteEntry> {
        self.folders
            .values()
            .flatten()
            .find(|(entry, readable)| entry.id == id && *readable)
            .map(|(entry, _)| entry)
            .ok_or(RemoteError::NotFound)
    }

    fn entry_mut(&mut self, id: Uuid) -> &mut RemoteEntry {
        self.folders
            .values_mut()
            .flatten()
            .map(|(entry, _)| entry)
            .find(|entry| entry.id == id)
            .expect("the node exists in the fake")
    }
}

const DEMO_README: &str = "# My Drive

Files you keep here are **private** until you share them.

## Getting started

- Press `p` to preview a file
- Press `s` to share it

```sh
rustdrive tui --demo
```
";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::DriveRemote;

    #[tokio::test]
    async fn details_text_and_annotations_of_a_readable_file() {
        let fake = FakeRemote::with_root("root");
        let file = fake.add_file(fake.root_id(), "a.md", 1);
        fake.set_content(file, "text/markdown", b"# Hi");
        fake.add_metadata(file, "legal", "{}");
        let details = fake.file_details(file).await.unwrap();
        assert_eq!(details.size, 4);
        assert_eq!(details.mime_type.as_deref(), Some("text/markdown"));
        assert_eq!(details.metadata[0].namespace, "legal");
        assert_eq!(
            fake.read_text(file, 2).await.unwrap().as_deref(),
            Some("# ")
        );
        assert_eq!(fake.annotations(file).await.unwrap(), []);
    }

    #[tokio::test]
    async fn bytes_that_are_not_utf8_are_no_text() {
        let fake = FakeRemote::with_root("root");
        let file = fake.add_file(fake.root_id(), "a.bin", 1);
        fake.set_content(file, "application/octet-stream", &[0xff, 0xfe, 0x00]);
        assert_eq!(fake.read_text(file, 1024).await.unwrap(), None);
    }

    #[tokio::test]
    async fn an_unreadable_file_is_not_found() {
        let fake = FakeRemote::with_root("root");
        let secret = fake.add_unreadable_file(fake.root_id(), "secret.txt");
        assert_eq!(fake.file_details(secret).await, Err(RemoteError::NotFound));
        assert_eq!(fake.read_text(secret, 10).await, Err(RemoteError::NotFound));
        assert_eq!(fake.annotations(secret).await, Err(RemoteError::NotFound));
    }
}
