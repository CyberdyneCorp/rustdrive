//! A post-commit hook that stores a photo's EXIF fields in its metadata namespace,
//! `hook.exif_extractor`: one string per field of the primary image (`Make`, `Model`,
//! `DateTimeOriginal`, `ExposureTime`, ...), text fields as written and others as displayed
//! with their unit (`1/125 s`). A file without EXIF data gets no document. Bind it with a filter such as `mimeTypes: ["image/jpeg"]`.

wit_bindgen::generate!({
    path: "../../../wit/rustdrive-hooks.wit",
    world: "upload-hook",
});

use std::io::Cursor;

use exif::{In, Tag};
use rustdrive::hooks::host;
use serde_json::{Map, Value};

/// EXIF sits near the start of the file: an APP1 segment holds at most 64 KiB.
const MAX_READ: u64 = 256 * 1024;
/// Bytes asked of the host per call; it may answer fewer.
const CHUNK: u32 = 64 * 1024;
/// Longer values (thumbnails, vendor blobs) are left out.
const MAX_VALUE_CHARS: usize = 256;

struct ExifExtractor;

impl Guest for ExifExtractor {
    fn pre_commit(_file: FileInfo) -> Verdict {
        Verdict::Accept
    }

    fn post_commit(file: FileInfo) -> Result<(), String> {
        let head = read_prefix(file.size.min(MAX_READ))?;
        let Ok(exif) = exif::Reader::new().read_from_container(&mut Cursor::new(head)) else {
            host::log(1, &format!("{}: no EXIF data", file.path));
            return Ok(());
        };
        let fields = exif_fields(&exif);
        if fields.is_empty() {
            return Ok(());
        }
        host::log(2, &format!("{}: {} EXIF fields", file.path, fields.len()));
        host::set_metadata(&Value::Object(fields).to_string())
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

/// The known fields of the primary image, by tag name.
fn exif_fields(exif: &exif::Exif) -> Map<String, Value> {
    let mut fields = Map::new();
    for field in exif.fields() {
        let known = field.tag.description().is_some();
        if field.ifd_num != In::PRIMARY || !known || field.tag == Tag::MakerNote {
            continue;
        }
        let value = match &field.value {
            exif::Value::Ascii(parts) => ascii_text(parts),
            _ => field.display_value().with_unit(exif).to_string(),
        };
        if value.chars().count() <= MAX_VALUE_CHARS {
            fields.insert(field.tag.to_string(), Value::String(value));
        }
    }
    fields
}

/// The strings of a text field, without their padding, joined with `, `.
fn ascii_text(parts: &[Vec<u8>]) -> String {
    let parts: Vec<String> = parts
        .iter()
        .map(|part| {
            let text = String::from_utf8_lossy(part);
            text.trim_matches(|c: char| c == '\0' || c.is_whitespace())
                .to_string()
        })
        .collect();
    parts.join(", ")
}

export!(ExifExtractor);
