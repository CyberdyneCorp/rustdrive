//! The fake's content area (preview): file bytes with a MIME type, thumbnails, metadata
//! documents and annotations. Nodes the caller cannot read are `NotFound`, as on the server.

use std::collections::HashMap;
use std::time::Duration;

use uuid::Uuid;

use super::{Call, FakeRemote, Inner};
use crate::remote::{
    AnnotationRow, FileDetails, InsightsAnswer, MetadataDoc, RemoteEntry, RemoteError,
    RemoteResult, ThumbnailAnswer,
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
    /// Set when the file offers a thumbnail (`hasThumbnail`).
    thumbnail: Option<Thumbnail>,
    /// What reads of the insights answer, in turn; the last one stays.
    insights: Vec<InsightsAnswer>,
}

/// A thumbnail the fake offers: `pending` answers of "being made", then the picture, or
/// `no_thumbnail` when there is none.
#[derive(Debug, Default)]
struct Thumbnail {
    picture: Option<Vec<u8>>,
    pending: u32,
    retry_after: Duration,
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

    /// Offers a thumbnail for `file`: `picture`, or none (the decoder refused the file).
    pub fn set_thumbnail(&self, file: Uuid, picture: Option<&[u8]>) {
        let mut inner = self.lock();
        let stored = inner.content.nodes.entry(file).or_default();
        let thumbnail = stored.thumbnail.get_or_insert_with(Thumbnail::default);
        thumbnail.picture = picture.map(<[u8]>::to_vec);
    }

    /// The next `times` thumbnail requests for `file` answer "being made, ask again after
    /// `retry_after`".
    pub fn delay_thumbnail(&self, file: Uuid, times: u32, retry_after: Duration) {
        let mut inner = self.lock();
        let stored = inner.content.nodes.entry(file).or_default();
        let thumbnail = stored.thumbnail.get_or_insert_with(Thumbnail::default);
        thumbnail.pending = times;
        thumbnail.retry_after = retry_after;
    }

    /// Reads of the insights of `file` answer `answers` in turn, and the last one from then on.
    /// Without this a file has none.
    pub fn set_insights(&self, file: Uuid, answers: &[InsightsAnswer]) {
        let mut inner = self.lock();
        inner.content.nodes.entry(file).or_default().insights = answers.to_vec();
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
            has_thumbnail: stored.is_some_and(|s| s.thumbnail.is_some()),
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

    pub(super) fn thumbnail_answer(&self, file: Uuid) -> RemoteResult<ThumbnailAnswer> {
        let mut inner = self.begin(Call::Thumbnail(file))?;
        inner.readable(file)?;
        let thumbnail = inner
            .content
            .nodes
            .get_mut(&file)
            .and_then(|s| s.thumbnail.as_mut());
        Ok(match thumbnail {
            Some(t) if t.pending > 0 => {
                t.pending -= 1;
                ThumbnailAnswer::Pending {
                    retry_after: t.retry_after,
                }
            }
            Some(Thumbnail {
                picture: Some(picture),
                ..
            }) => ThumbnailAnswer::Ready(picture.clone()),
            _ => ThumbnailAnswer::None,
        })
    }

    pub(super) fn insights_answer(&self, file: Uuid) -> RemoteResult<InsightsAnswer> {
        let mut inner = self.begin(Call::Insights(file))?;
        inner.readable(file)?;
        let Some(stored) = inner.content.nodes.get_mut(&file) else {
            return Ok(InsightsAnswer::None);
        };
        if stored.insights.len() > 1 {
            return Ok(stored.insights.remove(0));
        }
        let last = stored.insights.first().cloned();
        Ok(last.unwrap_or(InsightsAnswer::None))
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
        assert_eq!(fake.thumbnail(secret).await, Err(RemoteError::NotFound));
    }

    #[tokio::test]
    async fn a_thumbnail_is_pending_then_ready_and_offered_only_when_set() {
        let fake = FakeRemote::with_root("root");
        let photo = fake.add_file(fake.root_id(), "a.webp", 1);
        assert!(!fake.file_details(photo).await.unwrap().has_thumbnail);
        assert_eq!(fake.thumbnail(photo).await, Ok(ThumbnailAnswer::None));
        fake.set_thumbnail(photo, Some(b"jpeg"));
        fake.delay_thumbnail(photo, 1, Duration::from_secs(1));
        assert!(fake.file_details(photo).await.unwrap().has_thumbnail);
        assert_eq!(
            fake.thumbnail(photo).await,
            Ok(ThumbnailAnswer::Pending {
                retry_after: Duration::from_secs(1)
            })
        );
        assert_eq!(
            fake.thumbnail(photo).await,
            Ok(ThumbnailAnswer::Ready(b"jpeg".to_vec()))
        );
        fake.set_thumbnail(photo, None);
        assert_eq!(fake.thumbnail(photo).await, Ok(ThumbnailAnswer::None));
    }
}
