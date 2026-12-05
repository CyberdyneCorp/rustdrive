//! S3 `ETag`s (decision C10 of D-4a.6). Neither reveals a hash of the plaintext.

use rustdrive_domain::{Node, Version};
use sha2::{Digest, Sha256};

/// The `ETag` of an object version, unquoted: hex SHA-256 of the version ID's 16 bytes followed
/// by the blob ID's 16 bytes. Stable for a version, the same rule for single-part and
/// multipart objects, and different for a copy (a new version of the same blob).
pub fn object_etag(version: &Version) -> String {
    let mut hash = Sha256::new();
    hash.update(version.id.as_uuid().as_bytes());
    hash.update(version.blob.as_uuid().as_bytes());
    hex(&hash.finalize())
}

/// The `ETag` of a folder marker (`a/b/`), unquoted: hex SHA-256 of the folder's ID. A folder
/// has no version; this is stable for the folder.
pub fn folder_etag(folder: &Node) -> String {
    hex(&Sha256::digest(folder.id.as_uuid().as_bytes()))
}

/// The `ETag` of a staged part, unquoted: hex SHA-256 of its staging key, which is random per
/// upload of the part, so a resent part gets a new `ETag`.
pub fn part_etag(staging_key: &str) -> String {
    hex(&Sha256::digest(staging_key.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    bytes
        .iter()
        .flat_map(|b| [DIGITS[usize::from(b >> 4)], DIGITS[usize::from(b & 0xf)]])
        .map(char::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etags_are_64_lowercase_hex_digits() {
        let etag = part_etag("staging/t0/abc");
        assert_eq!(etag.len(), 64);
        assert!(
            etag.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_ne!(etag, part_etag("staging/t0/abd"));
        assert_eq!(hex(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
    }
}
