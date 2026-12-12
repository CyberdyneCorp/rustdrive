# Encryption

Every blob is encrypted on a Rustdrive node before it reaches blob storage (decision D8 in [architecture.md](architecture.md)). This page describes the key hierarchy, the on-disk blob format and the API of the `rustdrive-crypto` crate, which implements both. The crate is pure: no I/O, no async runtime. It is also the crate-level documentation of `rustdrive-crypto`, so the examples below run as doctests.

| Where | What |
| --- | --- |
| `crates/crypto/src/keys.rs` | `Dek`, `Kek`, `ConvergenceSecret`, `ObjectKeySecret`, DEK derivation, locators, object names, DEK wrapping |
| `crates/crypto/src/header.rs` | Blob header encode/decode |
| `crates/crypto/src/stream.rs` | `Encryptor`, `Decryptor`, `SegmentCipher`, resumable `EncryptorState` |
| `crates/crypto/src/layout.rs` | Plaintext/ciphertext size and range arithmetic |
| `crates/crypto/src/hash.rs` | `ResumableSha256`, SHA-256 with a serializable state |

## Key hierarchy

```text
KMS master key (Vault transit or local file)
 └─ tenant KEK                     wrapped by the master key, rotatable (key version)
     └─ per-blob DEK (256-bit)     stored only as blobs.wrapped_dek, wrapped under the KEK
tenant convergence secret          wrapped by the KMS; derives convergent DEKs
tenant locator secret              wrapped by the KMS; derives dedup locators
tenant object-key secret           wrapped by the KMS; derives blob-storage object names
```

All keys and secrets are 32 bytes. The secret types (`Dek`, `Kek`, `ConvergenceSecret`, `ObjectKeySecret`) zeroize their bytes when dropped, print as `<redacted>` in `Debug`, and have no equality operator. Unwrapped keys exist only in memory.

### Derivations

`H` is the SHA-256 of the blob's plaintext (`ContentHash`).

| Value | Definition | Used for |
| --- | --- | --- |
| Convergent DEK | `HKDF-SHA256(salt = "rustdrive/v1/convergent-dek", ikm = convergence secret, info = H)`, 32 bytes | Simple uploads outside confidential folders |
| Random DEK | 32 bytes from the OS RNG | tus uploads and confidential folders (decision A7) |
| Locator | `HMAC-SHA256(locator secret, "rustdrive/v1/locator" ‖ H)` (the crate's `ConvergenceSecret::locator`, keyed with the tenant's locator secret) | Per-tenant dedup key (`blobs.locator`) |
| Object name | `hex(HMAC-SHA256(object-key secret, "rustdrive/v1/object-name" ‖ H))` | Blob-storage key suffix of older simple-upload blobs |
| Random object name | 32 random bytes, hex | Confidential blobs and staging objects |

The locator and the object name are distinct HMACs under distinct tenant secrets (decision A8): neither reveals `H`, the two cannot be linked to each other without the secrets, and the same content gets different values in different tenants. Each derivation has its own label, so even a misconfigured tenant that used one secret for both would still get unrelated values.

### Wrapped DEK

`Kek::wrap(dek, cipher, context)` seals the DEK with a fresh random nonce:

```text
version (1) ‖ cipher id (1) ‖ nonce (24 or 12) ‖ AEAD(KEK, dek) ‖ tag (16)
associated data: "rustdrive/v1/dek-wrap" ‖ version ‖ cipher id ‖ context
```

`context` binds the wrapped key to where it is used (for example the tenant id and the KEK version); `Kek::unwrap` must be given the same context. A wrong KEK, a wrong context or any modification fails with `CryptoError::Integrity`. Rotation re-wraps DEKs under the new KEK without touching blob content.

### Sealed upload state

A resumable upload stores its SHA-256 midstate and encryptor checkpoint between chunks. The hash state is derived from the plaintext, so it is sealed under the tenant KEK with `Kek::seal(cipher, state, context)`, never under the upload's DEK (whose nonce space belongs to the blob's segments):

```text
version (1) ‖ cipher id (1) ‖ nonce (24 or 12) ‖ AEAD(KEK, state) ‖ tag (16)
associated data: "rustdrive/v1/kek-seal" ‖ version ‖ cipher id ‖ context
```

The label differs from DEK wrapping, so sealed state never opens as a wrapped DEK or the reverse. The upload pipeline binds `context` to the tenant, the upload id and the KEK version.

## Blob format

A blob is a header followed by segments.

### Header

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 4 | Magic `RDBL` |
| 4 | 1 | Format version, `1` |
| 5 | 1 | Cipher: `1` = XChaCha20-Poly1305 (default), `2` = AES-256-GCM |
| 6 | 4 | KEK version at write time (u32, big endian), informational only; see below |
| 10 | 4 | Plaintext segment size (u32, big endian), 1 MiB |
| 14 | 19 or 7 | Random nonce prefix: the cipher's nonce length minus 5 |

The key version records which tenant KEK wrapped the DEK when the blob was written. The header is associated data of every segment, so it can never change, while rotation re-wraps the DEK under a newer KEK. After a rotation the field is stale: it is informational only. The authoritative KEK version is the one stored next to the wrapped DEK (`blobs.key_version`), and it is that version, plus the matching `Kek::unwrap` context, that selects the KEK for unwrapping. Never pick the unwrap KEK from `Header::key_version()`.

The header is 33 bytes for XChaCha20-Poly1305 and 21 bytes for AES-256-GCM. Each blob names its own cipher, so a tenant that switches to AES-256-GCM keeps reading its older blobs. Decoding an example header:

```rust
use rustdrive_crypto::{CipherKind, Header, Layout};

let bytes = hex::decode(concat!(
    "5244424c",                               // magic "RDBL"
    "01",                                     // format version 1
    "01",                                     // XChaCha20-Poly1305
    "00000003",                               // key version 3
    "00100000",                               // 1 MiB segments
    "000102030405060708090a0b0c0d0e0f101112", // 19-byte nonce prefix
))
.unwrap();

let header = Header::decode(&bytes).unwrap();
assert_eq!(header.cipher(), CipherKind::XChaCha20Poly1305);
assert_eq!(header.key_version(), 3);
assert_eq!(header.segment_size(), 1 << 20);
assert_eq!(header.encoded_len(), 33);
assert_eq!(header.encode(), bytes);

// A 3 MiB file: three full segments plus an empty final segment.
let layout = Layout::of(&header);
assert_eq!(layout.segment_count(3 << 20), 4);
assert_eq!(layout.ciphertext_len(3 << 20), 33 + (3 << 20) + 4 * 16);
```

### Segments

The plaintext is cut into 1 MiB segments. Segment `i` is encrypted with the blob's DEK as:

```text
nonce = nonce prefix ‖ i (u32, big endian) ‖ last flag (0x00, or 0x01 for the final segment)
ciphertext = AEAD(DEK, nonce, associated data = encoded header, plaintext segment) ‖ tag (16)
```

This is the STREAM construction (Hoang, Reyhanitabar, Rogaway and Vizár), plus the header as associated data. Its consequences:

- A blob of `n` bytes has `n / 1 MiB + 1` segments. Every full segment is non-final; the final segment holds the remaining `n mod 1 MiB` bytes and may be empty. A full-length segment is therefore never final, and the final one is recognizable by its length.
- Reordered or swapped segments fail, because the index is in the nonce.
- A truncated blob fails: either the stream ends without a final segment, or a non-final segment is opened as final.
- An extended blob fails: data after the final segment turns it into a full, non-final segment whose tag no longer verifies.
- A changed header (cipher, key version, segment size, prefix) fails every segment, because the header is associated data.
- All of these, and any flipped bit, surface as the single error `CryptoError::Integrity`.

The counter is 32 bits, so a blob holds at most 2³² segments (4 PiB at 1 MiB).

Nonce uniqueness: a random DEK encrypts exactly one blob (but see the nonce-safety rule for resumed uploads below). A convergent DEK is tied to one plaintext, but every upload of that content draws a fresh random nonce prefix. If two such uploads drew the same prefix, the same key would encrypt the same plaintext under the same nonces. That is harmless only when the associated data, the whole header, is identical too, because then the ciphertexts are identical. If the headers differ (for example the same content written again under a newer KEK version after the first blob was purged), the same nonce would be used with different associated data, which reuses the Poly1305 or GHASH one-time key and allows forgeries. The chance of a prefix collision among `k` uploads of the same content is about `k² / 2^153` for XChaCha20-Poly1305 (19-byte prefix), which is negligible, and about `k² / 2^57` for AES-256-GCM (7-byte prefix), which is small but not negligible for very large `k`. In practice dedup by locator means identical content is normally stored once and not re-encrypted at all.

## API

### Streaming encrypt and decrypt

```rust
use rustdrive_crypto::{CipherKind, Decryptor, Dek, Encryptor, Header};

let dek = Dek::generate().unwrap();
let header = Header::generate(CipherKind::XChaCha20Poly1305, 1).unwrap();

let mut blob = header.encode();
let mut encryptor = Encryptor::new(&dek, header.clone());
for chunk in [&b"hello "[..], b"world"] {
    encryptor.update(chunk, &mut blob).unwrap(); // emits full segments as they fill
}
encryptor.finish(&mut blob).unwrap(); // emits the final segment

let header = Header::decode(&blob).unwrap();
let mut plain = Vec::new();
let mut decryptor = Decryptor::new(&dek, header.clone());
decryptor.update(&blob[header.encoded_len()..], &mut plain).unwrap();
decryptor.finish(&mut plain).unwrap(); // detects truncation
assert_eq!(plain, b"hello world");
```

`Decryptor` releases each segment once its tag verifies; truncation is only known at `finish`, so a download that streams segments to the client must abort the response if `finish` fails. `encrypt` and `decrypt` are one-shot helpers for small inputs. Each holds at most one segment of plaintext, in zeroizing memory.

### Resuming across tus chunks and nodes

tus chunks are multiples of 5 MiB except the last (decision A7), so every chunk boundary is also a segment boundary. At the end of a non-final chunk, `Encryptor::checkpoint()` returns an `EncryptorState`: the header (cipher, key version, segment size, nonce prefix), the next segment index and a 16-byte key check value (`HMAC-SHA256(DEK, "rustdrive/v1/dek-check" ‖ nonce prefix)`, truncated). It contains no key and no plaintext, so it can be stored with the upload as `to_bytes()`. The DEK is stored wrapped, as for any blob.

The next chunk, on any node, calls `Encryptor::resume(&dek, state, upload_offset)`:

- `checkpoint` fails with `UnalignedCheckpoint` if plaintext is buffered mid-segment, so a misaligned chunk can never leave plaintext that would have to be persisted.
- `resume` fails with `OffsetMismatch` unless `upload_offset` equals the checkpoint's plaintext offset, and with `KeyMismatch` (constant-time comparison of the key check value) if the DEK is not the one the checkpoint was taken with.
- `EncryptorState::from_bytes` fails with `MalformedState` on a corrupt state, including a segment counter above `u32::MAX`.
- `EncryptorState::ciphertext_offset()` is the number of ciphertext bytes written so far, header included, for multipart bookkeeping.

```rust
use rustdrive_crypto::{
    CipherKind, Dek, Encryptor, EncryptorState, Header, decrypt,
};

let dek = Dek::generate().unwrap();
let header = Header::generate(CipherKind::Aes256Gcm, 1)
    .unwrap()
    .with_segment_size(16) // tiny segments keep the example small
    .unwrap();
let data: Vec<u8> = (0..40).collect();

// Chunk 1: 32 bytes (segment aligned), then checkpoint.
let mut blob = header.encode();
let mut encryptor = Encryptor::new(&dek, header);
encryptor.update(&data[..32], &mut blob).unwrap();
let saved = encryptor.checkpoint().unwrap().to_bytes();

// Chunk 2, possibly on another node.
let state = EncryptorState::from_bytes(&saved).unwrap();
assert_eq!(state.ciphertext_offset(), blob.len() as u64);
let mut encryptor = Encryptor::resume(&dek, state, 32).unwrap();
encryptor.update(&data[32..], &mut blob).unwrap();
encryptor.finish(&mut blob).unwrap();

assert_eq!(decrypt(&dek, &blob).unwrap(), data);
```

**Nonce safety.** Segment nonces are deterministic (`prefix ‖ index ‖ flag`), so resuming the same checkpoint twice encrypts under the same DEK, nonces and associated data again. That is harmless only when both runs encrypt byte-identical plaintext. Different plaintext from the same checkpoint leaks the XOR of the two plaintexts and the one-time authentication key (Poly1305 `r, s` or GHASH `H`), which allows forgeries for that blob. Example: a node uploads a staged part, crashes before persisting the new checkpoint, and the client retries the chunk with different bytes. The upload layer must therefore either persist the new checkpoint atomically with the staged ciphertext it covers, or, when a chunk fails after any of its ciphertext may have been stored, restart the blob with a fresh header (new nonce prefix) or a fresh DEK. A checkpoint must never be reused for different plaintext.

The resumable upload use case (`usecases::upload`) lets one request at a time append to an upload: a chunk takes the upload's lease (60 seconds, renewed every 20 seconds while the chunk streams, checked before each piece of the body is encrypted) and saves the new checkpoint only after the chunk's parts are stored, and only while it still holds the lease at the offset it started from. A request that loses its lease (its client stalled for longer than the lease, and a retry took it over) fails at its next renewal or at its save, so it never advances the checkpoint. The lease narrows, but cannot close, one window: a part upload already under way when the lease lapses can still land after the new holder stored the same part number; with different bytes that is the nonce reuse described above. A chunk that fails (a dropped connection, a storage error, a crashed node) leaves the previous checkpoint in place and the client resends the chunk from it. The first chunk always starts a new blob with a fresh header, and a failed first chunk releases its multipart upload, so the next try draws a new nonce prefix. A resent later chunk, however, is encrypted from the same checkpoint again: this is safe for a client that resends the same bytes, as tus clients do, and each retry overwrites the parts of the failed attempt, so only one ciphertext per part number remains stored. A client that deliberately resends different bytes for the same offset gets the nonce reuse described above for its own blob. This is an accepted residual risk: the client knows both plaintexts already, and turning the leaked authentication key into a forgery needs write access to the blob store.

### Random access (Range downloads)

`Layout` maps plaintext ranges to segments and ciphertext offsets; `SegmentCipher::decrypt_segment(i, last, bytes)` decrypts one segment on its own.

```rust
use rustdrive_crypto::{CipherKind, Dek, Header, Layout, SegmentCipher, encrypt};

let dek = Dek::generate().unwrap();
let header = Header::generate(CipherKind::XChaCha20Poly1305, 1)
    .unwrap()
    .with_segment_size(16)
    .unwrap();
let data: Vec<u8> = (0..40).collect();
let blob = encrypt(&dek, header.clone(), &data).unwrap();

let layout = Layout::of(&header);
let len = data.len() as u64;
let span = layout.ciphertext_range_for(Layout::suffix(10, len), len).unwrap(); // bytes=-10

let cipher = SegmentCipher::new(&dek, header);
let mut plain = Vec::new();
for i in span.segments.clone() {
    let range = layout.segment_range(i, len).unwrap();
    let bytes = &blob[range.start as usize..range.end as usize];
    plain.extend(cipher.decrypt_segment(i, layout.is_last(i, len), bytes).unwrap());
}
let skip = span.skip as usize;
assert_eq!(&plain[skip..skip + span.len as usize], &data[30..]);
```

- `ciphertext_range_for(start..end, len)` clamps `end` to `len`, returns `EmptyRange` for an empty range and `RangeNotSatisfiable` (HTTP 416) when `start >= len`.
- `segment_range(i, len)` returns `RangeNotSatisfiable` for an index past the final segment.
- `Layout::suffix(n, len)` turns `bytes=-n` into a plaintext range.
- `Layout::plaintext_len(ciphertext_len)` rejects lengths no plaintext encodes to (a truncated object).

### Resumable SHA-256

The convergent DEK and the locator need the plaintext's SHA-256. For tus uploads the hash spans chunks and nodes: `ResumableSha256::checkpoint()` serializes the state (`sha2`'s `SerializableState`), and `ResumableSha256::resume(state, offset)` restores it. Like the encryptor, it only checkpoints on a 64-byte block boundary, so the saved state never contains plaintext, and it rejects a resume at the wrong offset. The checkpoint is `version ‖ sha2 state`: the byte count is read from the block counter inside the `sha2` state rather than stored separately, so it cannot disagree with the state, and a state with buffered bytes is rejected as `MalformedState`.

## Content pipeline

The crypto crate does no I/O. `rustdrive_application::content` (in `crates/application/src/content/`) puts it to work for upload, download, copy, versions and keys:

| Piece | Behavior |
| --- | --- |
| `ContentKeys` | Unwraps the tenant secrets and KEKs through the `Kms` port and caches them in memory (bounded, 10-minute TTL, checked against the wrapped bytes they came from). The active KEK, and whether a KEK or blob is destroyed, is always read from the database, so a rotation or shred on another node takes effect at once; the node that rotates or shreds calls `invalidate(tenant)`. A shredded KEK or blob is `content_destroyed`. A cached key leaves memory (and is zeroized) when `invalidate` drops it, when a lookup finds it expired or unwrapped from other bytes, or when the next key cached on that node prunes expired entries. Other nodes are not told about a rotation or shred: they keep the old plaintext key until one of those happens, so an idle node can hold it past the TTL. |
| DEK wrapping | `Kek::wrap` with context `"rustdrive/v1/tenant/" ‖ tenant id (16 bytes) ‖ KEK version (u32 BE)`. `rewrap_dek` moves a DEK to a new KEK version and keeps its AEAD. |
| `WriteKeys` | One tenant's keys for writing: locator, keyed object key, random object key, staging key, convergent or random DEK, wrapped DEK, a fresh header, and the blob row to insert. |
| Object keys | Blobs: `t/{tenant short id}/{object name}`; an upload copies its content to its own name, `u` followed by its staging token (`t/{tenant short id}/u{token}`), before its commit transaction. Staging: `staging/{tenant short id}/{upload id or random hex}`; promoted to the blob key with a server-side copy, or deleted when the locator already exists. Above 5 GiB (the S3 single-copy limit) promotion streams the object range by range into a multipart upload at the blob key (parts of 256 MiB or more, at most 10 000). |
| Dedup and shredding | `BlobRepo::destroy` erases the wrapped DEK and the locator, so the same content uploaded again becomes a new blob rather than deduping onto shredded content. A live blob whose KEK was destroyed is marked destroyed the next time its locator is inserted, and `find_by_locator` never returns either. Object keys are unique among active blobs only (migration 0140): a re-upload reuses the convergent object key, so code that deletes objects must skip keys an active blob holds. |
| `StagingWriter`, `encrypt_to_staging` | Plaintext stream → segments → multipart upload. Memory is bounded by one preallocated buffer of just under two parts plus the part in flight (about 17 MiB with 5 MiB parts), whatever the content size. Every part but the last is at least 5 MiB. `checkpoint` / `resume` continue one blob across tus chunks and nodes. A writer from `start` owns its multipart upload until its first checkpoint: a failed `finish` aborts it, and so does dropping the writer (a cancelled request), by spawning the abort on the Tokio runtime. A resumed or checkpointed writer leaves the parts to the resumable upload that recorded the multipart ID (the upload-expiry job aborts it). |
| `read_range`, `RangeSpec` | `bytes=a-b`, `a-` and `-n` resolve against the plaintext size (416 when nothing is selected); only the covering segments are fetched, each is authenticated before any of its bytes are released, and an integrity failure ends the stream with an `integrity` error. |

## Errors

`CryptoError::Integrity` covers every authentication failure (tampering, truncation, extension, reordering, wrong key). Other variants describe malformed inputs (`MalformedHeader`, `UnsupportedVersion`, `UnknownCipher`, `InvalidSegmentSize`, `MalformedState`, `MalformedWrappedKey`), resume misuse (`UnalignedCheckpoint`, `OffsetMismatch`, `KeyMismatch`), range errors (`EmptyRange`, `RangeNotSatisfiable`), `TooLarge` (over 2³² segments) and `Random` (the OS RNG failed).

## Tests

`cargo test -p rustdrive-crypto` covers round trips with both ciphers, truncation, extension, segment swap, header and bit-flip tampering, a property test over sizes and chunkings, resume across checkpoints (including oversized counters and a wrong DEK), range arithmetic (suffix, cross-segment, empty, out of range), known-answer tests (RFC 5869 HKDF, RFC 4231 HMAC, the XChaCha20-Poly1305 draft vector, a NIST AES-256-GCM vector, and a pinned wrapped-key encoding), and zeroization of keys on drop.
