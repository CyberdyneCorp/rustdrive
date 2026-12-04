//! The content pipeline shared by upload, download, copy, versions and keys: encrypt to
//! staging, decrypt ranges, DEK wrap and unwrap through the KMS and the tenant KEK cache, and
//! object-key derivation.
