//! A post-commit hook that stores the text of a PDF in its metadata namespace, `hook.pdf_text`:
//! `{"pages": 3, "text": "...", "truncated": false}`. The text is cut to fit a metadata
//! document (64 KiB). A file that does not parse as a PDF fails the run, which the run record
//! shows. Bind it with the filter `mimeTypes: ["application/pdf"]`.

wit_bindgen::generate!({
    path: "../../../wit/rustdrive-hooks.wit",
    world: "upload-hook",
});

use lopdf::Document;
use rustdrive::hooks::host;
use serde_json::json;

/// The most a run may read (`hooks.max_read_bytes`).
const MAX_READ: u64 = 16 * 1024 * 1024;
/// Bytes asked of the host per call; it may answer fewer.
const CHUNK: u32 = 512 * 1024;
/// The most the content streams may decompress to, so a small zip bomb cannot exhaust memory.
const MAX_DECOMPRESSED: usize = 16 * 1024 * 1024;
/// The largest metadata document, minus room for the other keys.
const MAX_TEXT_BYTES: usize = 60 * 1024;

struct PdfText;

impl Guest for PdfText {
    fn pre_commit(_file: FileInfo) -> Verdict {
        Verdict::Accept
    }

    fn post_commit(file: FileInfo) -> Result<(), String> {
        let bytes = read_prefix(file.size.min(MAX_READ))?;
        let doc = Document::load_mem(&bytes).map_err(|e| format!("not a readable PDF: {e}"))?;
        let pages: Vec<u32> = doc.get_pages().keys().copied().collect();
        let text = doc
            .extract_text_with_limit(&pages, MAX_DECOMPRESSED)
            .map_err(|e| format!("the text could not be extracted: {e}"))?;
        let doc_json = metadata(pages.len(), text.trim());
        host::log(2, &format!("{}: {} pages", file.path, pages.len()));
        host::set_metadata(&doc_json)
    }
}

/// The first `len` bytes of the file.
fn read_prefix(len: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    while (bytes.len() as u64) < len {
        let want = (len - bytes.len() as u64).min(u64::from(CHUNK)) as u32;
        let chunk = host::read_chunk(bytes.len() as u64, want)?;
        if chunk.is_empty() {
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// The document, with the text halved until the serialized document fits; JSON escapes make
/// it longer than the text.
fn metadata(pages: usize, text: &str) -> String {
    let mut kept = prefix(text, MAX_TEXT_BYTES);
    loop {
        let truncated = kept.len() < text.len();
        let doc = json!({ "pages": pages, "text": kept, "truncated": truncated }).to_string();
        if doc.len() <= MAX_TEXT_BYTES + 1024 || kept.is_empty() {
            return doc;
        }
        kept = prefix(kept, kept.len() / 2);
    }
}

/// The longest prefix of `text` of at most `max` bytes that ends on a character boundary.
fn prefix(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

export!(PdfText);
