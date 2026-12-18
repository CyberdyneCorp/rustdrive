//! A `ThumbnailRenderer` that decodes nothing: it reads the whole stream, recognizes the four
//! picture formats by their first bytes as the real one does, and answers a fixed small "JPEG"
//! scaled to the size asked for. A test can script the next answers and change the decoder's
//! version, and counts the decodes.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use rustdrive_domain::{ThumbnailReason, ThumbnailSize};

use crate::error::AppError;
use crate::ports::blob_store::ByteStream;
use crate::ports::{RenderedThumbnail, Rendering, ThumbnailRenderer};

/// What every picture of the fake is: a JPEG's start and end markers.
pub const FAKE_JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0xFF, 0xD9];

#[derive(Debug)]
pub struct FakeThumbnailRenderer {
    version: AtomicU32,
    /// Answers given before looking at the content, first in first out.
    scripted: Mutex<VecDeque<Result<Rendering, AppError>>>,
    decodes: AtomicUsize,
}

impl Default for FakeThumbnailRenderer {
    fn default() -> Self {
        Self {
            version: AtomicU32::new(1),
            scripted: Mutex::new(VecDeque::new()),
            decodes: AtomicUsize::new(0),
        }
    }
}

impl FakeThumbnailRenderer {
    /// Installs a newer (or older) decoder.
    pub fn set_version(&self, version: u32) {
        self.version.store(version, Ordering::SeqCst);
    }

    /// The next decode answers `answer`, whatever the content.
    pub fn script(&self, answer: Result<Rendering, AppError>) {
        self.lock().push_back(answer);
    }

    /// How many decodes ran.
    pub fn decodes(&self) -> usize {
        self.decodes.load(Ordering::SeqCst)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<Result<Rendering, AppError>>> {
        self.scripted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// JPEG, PNG, GIF or WebP, by signature.
fn is_picture(head: &[u8]) -> bool {
    let webp = head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP";
    head.starts_with(&[0xFF, 0xD8, 0xFF])
        || head.starts_with(b"\x89PNG\r\n\x1a\n")
        || head.starts_with(b"GIF8")
        || webp
}

/// A 4:3 picture whose longer side is `size`.
fn picture(size: ThumbnailSize) -> Rendering {
    let width = size.get();
    Rendering::Ready(RenderedThumbnail {
        jpeg: Bytes::from_static(FAKE_JPEG),
        width,
        height: width / 4 * 3,
    })
}

#[async_trait]
impl ThumbnailRenderer for FakeThumbnailRenderer {
    fn decoder_version(&self) -> u32 {
        self.version.load(Ordering::SeqCst)
    }

    async fn render(
        &self,
        mut source: ByteStream,
        len: u64,
        size: ThumbnailSize,
    ) -> Result<Rendering, AppError> {
        self.decodes.fetch_add(1, Ordering::SeqCst);
        let mut content = Vec::new();
        while let Some(chunk) = source.next().await {
            let chunk = chunk
                .map_err(|e| AppError::unavailable("reading the file failed").with_source(e))?;
            content.extend_from_slice(&chunk);
        }
        if let Some(answer) = self.lock().pop_front() {
            return answer;
        }
        if content.len() as u64 != len {
            return Ok(Rendering::Refused(ThumbnailReason::Damaged));
        }
        Ok(if is_picture(&content) {
            picture(size)
        } else {
            Rendering::Refused(ThumbnailReason::Unsupported)
        })
    }
}

#[cfg(test)]
mod tests {
    use futures::stream;

    use super::*;

    fn bytes(content: &'static [u8]) -> (ByteStream, u64) {
        let chunks = content.chunks(3).map(|c| Ok(Bytes::from_static(c)));
        (
            Box::pin(stream::iter(chunks.collect::<Vec<_>>())),
            content.len() as u64,
        )
    }

    async fn render(fake: &FakeThumbnailRenderer, content: &'static [u8]) -> Rendering {
        let (source, len) = bytes(content);
        fake.render(source, len, ThumbnailSize::DEFAULT)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn pictures_are_recognized_by_their_content() {
        let fake = FakeThumbnailRenderer::default();
        for content in [
            &b"\xFF\xD8\xFF\xE0 a jpeg"[..],
            b"\x89PNG\r\n\x1a\n a png",
            b"GIF89a a gif",
            b"RIFF\0\0\0\0WEBPVP8 a webp",
        ] {
            assert_eq!(
                render(&fake, content).await,
                picture(ThumbnailSize::DEFAULT)
            );
        }
        let svg = render(&fake, b"<svg xmlns='http://www.w3.org/2000/svg'/>").await;
        assert_eq!(svg, Rendering::Refused(ThumbnailReason::Unsupported));
        assert_eq!(fake.decodes(), 5);
    }

    #[tokio::test]
    async fn scripted_answers_and_versions_come_first() {
        let fake = FakeThumbnailRenderer::default();
        assert_eq!(fake.decoder_version(), 1);
        fake.set_version(2);
        assert_eq!(fake.decoder_version(), 2);
        fake.script(Ok(Rendering::Refused(ThumbnailReason::Timeout)));
        let timeout = render(&fake, b"\xFF\xD8\xFF").await;
        assert_eq!(timeout, Rendering::Refused(ThumbnailReason::Timeout));
        assert!(matches!(
            render(&fake, b"\xFF\xD8\xFF").await,
            Rendering::Ready(_)
        ));
    }
}
