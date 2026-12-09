//! The streamed multipart bodies of `add` (Kubo and Cluster read the same format).
//!
//! A file is one part. A directory is one part per file, named by its path; the node creates
//! the intermediate directories itself, provided the files of one directory arrive together,
//! which sorting the paths guarantees (every path under `a/` sorts between `a/` and `a0`).
//! Names are percent-encoded here and sent as is: the node `QueryUnescape`s them, so a `+` or
//! a space left raw would be read wrongly.

use std::fmt::Write as _;

use reqwest::Body;
use reqwest::multipart::{Form, Part};
use rustdrive_application::AppError;
use rustdrive_application::ports::DirectoryEntry;
use rustdrive_application::ports::blob_store::ByteStream;

const OCTET_STREAM: &str = "application/octet-stream";

/// One file, streamed with its length.
pub(crate) fn file(content: ByteStream, len: u64) -> Result<Form, AppError> {
    let part = part(content, len, "file")?;
    Ok(Form::new().percent_encode_noop().part("file", part))
}

/// The files of a directory, sorted by path.
pub(crate) fn directory(mut entries: Vec<DirectoryEntry>) -> Result<Form, AppError> {
    entries.sort_by(|a, b| a.path.as_str().cmp(b.path.as_str()));
    let mut form = Form::new().percent_encode_noop();
    for entry in entries {
        let name = encode_path(entry.path.as_str());
        form = form.part("file", part(entry.content, entry.size, &name)?);
    }
    Ok(form)
}

fn part(content: ByteStream, len: u64, name: &str) -> Result<Part, AppError> {
    Part::stream_with_length(Body::wrap_stream(content), len)
        .file_name(name.to_owned())
        .mime_str(OCTET_STREAM)
        .map_err(AppError::internal)
}

/// Percent-encodes everything but unreserved characters and `/`.
pub(crate) fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_encoded_for_query_unescape() {
        assert_eq!(encode_path("a b+c/d.html"), "a%20b%2Bc/d.html");
        assert_eq!(encode_path("é/\"x\""), "%C3%A9/%22x%22");
        assert_eq!(encode_path("css/site-1_v~2.css"), "css/site-1_v~2.css");
    }
}
