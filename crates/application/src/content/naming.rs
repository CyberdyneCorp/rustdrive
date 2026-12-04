//! Object-key conventions in the blob store.
//!
//! Keys reveal neither content hashes nor tenant names: the tenant part is the tenant's random
//! short id, and the name part is a keyed hash or random hex.

use rustdrive_crypto::ObjectName;

/// Prefix of every blob object.
pub const BLOB_PREFIX: &str = "t/";
/// Prefix of every staging object.
pub const STAGING_PREFIX: &str = "staging/";

/// The blob key `t/{short_id}/{name}`.
pub fn blob_key(short_id: &str, name: &ObjectName) -> String {
    format!("{BLOB_PREFIX}{short_id}/{name}")
}

/// The staging key `staging/{short_id}/{token}`. `token` is an upload ID or random hex; it must
/// not contain `/`.
pub fn staging_key(short_id: &str, token: &str) -> String {
    debug_assert!(
        !token.contains('/'),
        "staging tokens are single path segments"
    );
    format!("{STAGING_PREFIX}{short_id}/{token}")
}

/// The blob key of a resumable upload's content, fixed by its staging key:
/// `staging/{short_id}/{token}` gives `t/{short_id}/u{token}`. A retried commit overwrites its
/// own copy instead of adding one, and whoever removes the upload knows the key. The `u` keeps
/// it apart from the 64-hex keyed and random names. `None` for a key that is not a staging key.
pub fn upload_blob_key(staging_key: &str) -> Option<String> {
    let rest = staging_key.strip_prefix(STAGING_PREFIX)?;
    let (short_id, token) = rest.split_once('/')?;
    Some(format!("{BLOB_PREFIX}{short_id}/u{token}"))
}

/// Whether `key` follows the staging convention, so a sweeper never deletes a blob.
pub fn is_staging_key(key: &str) -> bool {
    key.starts_with(STAGING_PREFIX)
}

#[cfg(test)]
mod tests {
    use rustdrive_crypto::{ContentHash, ObjectKeySecret};

    use super::*;

    #[test]
    fn blob_and_staging_keys_never_overlap() {
        let name = ObjectKeySecret::from_bytes([7; 32]).object_name(&ContentHash::of(b"x"));
        let blob = blob_key("abc", &name);
        assert_eq!(blob, format!("t/abc/{name}"));
        assert!(!is_staging_key(&blob));
        let staging = staging_key("abc", "0193-upload");
        assert_eq!(staging, "staging/abc/0193-upload");
        assert!(is_staging_key(&staging));
        let upload = upload_blob_key(&staging).unwrap();
        assert_eq!(upload, "t/abc/u0193-upload");
        assert!(!is_staging_key(&upload));
        assert_eq!(upload_blob_key(&blob), None);
    }

    #[test]
    fn blob_keys_do_not_contain_the_content_hash() {
        let hash = ContentHash::of(b"well-known file");
        let name = ObjectKeySecret::from_bytes([1; 32]).object_name(&hash);
        let key = blob_key("abc", &name);
        let hex_hash = hash.as_bytes().iter().fold(String::new(), |mut s, b| {
            let _ = std::fmt::Write::write_fmt(&mut s, format_args!("{b:02x}"));
            s
        });
        assert!(!key.contains(&hex_hash));
    }
}
