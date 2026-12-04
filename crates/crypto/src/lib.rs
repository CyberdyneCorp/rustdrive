#![doc = include_str!("../../../docs/encryption.md")]

mod cipher;
mod error;
mod hash;
mod header;
mod keys;
mod layout;
mod stream;

pub use cipher::{CipherKind, KEY_LEN, TAG_LEN};
pub use error::CryptoError;
pub use hash::ResumableSha256;
pub use header::{
    DEFAULT_SEGMENT_SIZE, FORMAT_VERSION, Header, MAGIC, MAX_HEADER_LEN, MAX_SEGMENT_SIZE,
    MIN_SEGMENT_SIZE,
};
pub use keys::{
    ContentHash, ConvergenceSecret, Dek, Kek, Locator, ObjectKeySecret, ObjectName, WrappedDek,
};
pub use layout::{Layout, SegmentSpan};
pub use stream::{Decryptor, Encryptor, EncryptorState, SegmentCipher, decrypt, encrypt};
