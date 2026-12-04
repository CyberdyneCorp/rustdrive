# Blob store

Rustdrive stores blob bytes only through the `BlobStore` port (decision D2 in [architecture.md](architecture.md)). PostgreSQL is the source of truth for the tree and metadata; the blob store just holds opaque bytes under keys. This page describes the contract every adapter must meet and how to run the conformance suite against a backend.

| Where | What |
| --- | --- |
| `crates/application/src/blob.rs` | The port: `BlobStore` trait, `BlobError`, `ByteRange`, `ByteStream` and friends |
| `crates/adapters/rustfs` | `S3BlobStore`, the S3-API adapter for RustFS, MinIO and other S3-compatible stores |
| `crates/blob-conformance` | The conformance suite, the `conformance_tests!` macro and an in-memory store (`MemoryBlobStore`) for unit tests |

No component other than a blob store adapter talks to the object store directly.

## Contract

### Operations

| Method | Behavior |
| --- | --- |
| `put(key, body, len)` | Stores `len` bytes from the stream under `key`, replacing any existing object |
| `get(key)` | Streams the whole object. Missing key: `NotFound` |
| `get_range(key, range)` | Streams exactly the bytes of an inclusive range (see [Ranges](#ranges)) |
| `head(key)` | Returns `ObjectInfo { key, size }`. Missing key: `NotFound` |
| `delete(key)` | Deletes the object. Deleting a missing key succeeds |
| `list_prefix(prefix, next, limit)` | One page of keys starting with `prefix`, in key order, at most `limit` entries. Pass the page's `next` back to get the following page; `next` is `None` on the last page. The token is opaque |
| `copy(from, to)` | Server-side copy; bytes do not pass through the caller. Returns once `to` is readable |
| `create_multipart(key)` | Starts a multipart upload and returns its `UploadId` |
| `upload_part(key, upload, number, body, len)` | Uploads part `number` (1-based) of `len` bytes and returns a `CompletedPart` (number + ETag) |
| `complete_multipart(key, upload, parts)` | Makes the object visible under `key`, atomically |
| `abort_multipart(key, upload)` | Abandons the upload and releases its parts |

Bytes are opaque: the port never interprets or transforms them. From phase 1, content is encrypted before it reaches the port.

### Streaming and bounded memory

- Bodies are `ByteStream`: a pinned, `Send` stream of `Result<Bytes, BlobError>` chunks. Adapters pass chunks through one at a time; they do not collect a whole object or part into memory.
- `put` and `upload_part` take the exact length up front (`len`); the stream must yield exactly that many bytes. S3 sends it as `Content-Length`.
- Memory for one transfer stays bounded by the chunk size, not the object size. The conformance suite checks this: a multipart upload of 2 GiB with 8 MiB parts, read back and verified, must grow the heap by less than 64 MiB (see [Large-object test](#large-object-test)).
- `MemoryBlobStore` is the exception: it buffers whole objects and is meant only for small unit tests.

### Ranges

`ByteRange { start, end_inclusive }` is inclusive, like HTTP `Range: bytes=start-end`. `ByteRange::new` returns `None` when `end_inclusive < start`, so a range always covers at least one byte.

| Request on an object of `size` bytes | Result |
| --- | --- |
| `end_inclusive < size` | Exactly `end_inclusive - start + 1` bytes from `start` |
| `start < size <= end_inclusive` | Truncated: the bytes from `start` to the end of the object |
| `start >= size` | `BlobError::RangeNotSatisfiable` |

### Multipart

- Part numbers start at 1. Part number 0 is rejected with `InvalidRequest` before any request is sent.
- Until `complete_multipart`, the target key is invisible: `get` and `head` return `NotFound` and `list_prefix` does not list it.
- `complete_multipart` takes the `CompletedPart`s returned by `upload_part` and makes the object visible atomically.
- After `abort_multipart`, completing the same upload fails and the key stays `NotFound`.
- S3 backends require every part except the last to be at least 5 MiB; a smaller part fails at completion with `InvalidRequest` (`EntityTooSmall`). Callers should use parts of at least 5 MiB (the suite uses 5 MiB and 8 MiB).

### Errors

Every adapter maps its backend failures onto `BlobError`. Callers match on the variant, never on message text.

| Variant | Meaning |
| --- | --- |
| `NotFound` | The key does not exist, or its multipart upload is not completed yet |
| `RangeNotSatisfiable` | The range starts at or past the end of the object |
| `Permission(code)` | The store rejected the credentials or the operation. Never reported as `NotFound` |
| `UploadNotFound` | The multipart upload ID is unknown, aborted or already completed |
| `InvalidRequest(msg)` | The caller passed arguments the contract does not allow (part number 0, too-small part, length too large) |
| `Transport(msg)` | Network, protocol or backend failure; anything not classified above |

How `S3BlobStore` classifies an S3 error (`crates/adapters/rustfs/src/errors.rs`), first match wins:

| S3 error code / HTTP status | `BlobError` |
| --- | --- |
| `NoSuchUpload` | `UploadNotFound` |
| `NoSuchKey`, `NotFound`, or status 404 with no code (HEAD responses have no body) | `NotFound` |
| `InvalidRange` or status 416 | `RangeNotSatisfiable` |
| `AccessDenied`, `InvalidAccessKeyId`, `SignatureDoesNotMatch`, `InvalidToken`, `ExpiredToken`, or status 401/403 | `Permission` |
| `InvalidPart`, `InvalidPartOrder`, `EntityTooSmall` | `InvalidRequest` |
| anything else, including connection errors and errors while streaming a body | `Transport` |

`S3BlobStore` also implements `HealthProbe` (name `blob_store`): `HEAD` on the configured bucket. Wrong credentials make `/readyz` report `blob_store` as failing.

### HTTPS rule

`S3BlobStore::new` refuses its settings unless the endpoint starts with `https://`. A plain `http://` endpoint is accepted only with `allow_http = true` (config key `blob.allow_http`), for development. Any other scheme is refused. The binary stops at startup with an error naming the setting. The secret key is redacted from `Debug` output. Configuration keys are listed in [operations.md](operations.md#settings).

## Conformance suite

One suite exercises every requirement above. A backend, or a backend version, that fails it must not be used. CI runs it against RustFS and MinIO.

### Cases

| Case | Checks |
| --- | --- |
| `round_trip` | 10 MiB put then get returns identical bytes; `head` reports the size |
| `missing_object` | `get` and `head` of a missing key return `NotFound` |
| `range_middle` | Bytes 1 MiB to 2 MiB - 1 of a 5 MiB object |
| `range_past_end` | A range starting at 6 MiB of a 5 MiB object is `RangeNotSatisfiable` |
| `range_truncated_at_end` | A range running past the end is truncated |
| `delete_is_idempotent` | Deleting twice succeeds; the key is gone |
| `list_prefix_pages_in_key_order` | Only keys under the prefix, in key order, across pages of 2 |
| `copy_staging_to_content` | Copy, delete the source, the destination still reads back |
| `multipart_round_trip` | Three parts (5 MiB, 5 MiB, 2 MiB + 5 bytes) read back as one object |
| `multipart_incomplete_is_invisible` | Uploaded parts are not visible to `head` or `list_prefix` before completion |
| `multipart_abort` | Completing after abort fails; the key stays `NotFound` |
| `put_replaces_existing` | A second put replaces the first |

Each case writes under its own unique prefix (`conformance/<case>/<nanos>-<n>/`), so cases run in parallel and can share a bucket. Test data is a deterministic pattern generated lazily and verified while streaming, so large objects never sit in memory.

The S3 adapter's test binary adds `wrong_credentials_are_a_permission_error`: a wrong secret must give `Permission` on `head` and a failing readiness probe.

### Environment variables

| Variable | Default | Meaning |
| --- | --- | --- |
| `RUSTDRIVE_CONFORMANCE_ENDPOINT` | (unset) | S3 endpoint under test. Unset: the suite is skipped. `http://` endpoints are allowed here |
| `RUSTDRIVE_CONFORMANCE_BUCKET` | `rustdrive-conformance` | Bucket to use; created if missing |
| `RUSTDRIVE_CONFORMANCE_ACCESS_KEY` | `rustdrive` | Access key ID |
| `RUSTDRIVE_CONFORMANCE_SECRET_KEY` | `rustdrive-dev-secret` | Secret key |
| `RUSTDRIVE_CONFORMANCE_REGION` | `us-east-1` | Region |
| `RUSTDRIVE_REQUIRE_CONFORMANCE` | (unset) | When set to any value, an unconfigured backend fails every case instead of skipping it. CI sets it |
| `RUSTDRIVE_CONFORMANCE_LARGE_BYTES` | `2147483648` (2 GiB) | Size of the large multipart upload |

Without `RUSTDRIVE_CONFORMANCE_ENDPOINT` and `RUSTDRIVE_REQUIRE_CONFORMANCE`, the cases pass without touching any store (each prints `skipping conformance case` to stderr). Set `RUSTDRIVE_REQUIRE_CONFORMANCE=1` whenever you mean to test a backend, so a typo in the endpoint variable cannot pass silently.

### Running against RustFS or MinIO

Against the dev stack's RustFS (`docker compose -f deploy/compose.yaml up -d --wait`, see [deploy/README.md](../deploy/README.md)); for another store, change the endpoint and credentials:

```sh
RUSTDRIVE_CONFORMANCE_ENDPOINT=http://127.0.0.1:29000 \
RUSTDRIVE_CONFORMANCE_ACCESS_KEY=rustdrive \
RUSTDRIVE_CONFORMANCE_SECRET_KEY=rustdrive-dev-secret \
RUSTDRIVE_REQUIRE_CONFORMANCE=1 \
cargo test -p rustdrive-rustfs --test conformance --test large_object -- --nocapture
```

- `--test conformance` runs the twelve cases plus the wrong-credentials test.
- `--test large_object` runs the bounded-memory test and prints the measured peak heap growth.
- The default large object is 2 GiB, written and then read back. For a quicker local run, add `RUSTDRIVE_CONFORMANCE_LARGE_BYTES=268435456` (256 MiB); CI keeps the default.

For the stack's MinIO, start it with `docker compose -f deploy/compose.yaml --profile cluster --profile conformance up -d --wait minio` and use endpoint `http://127.0.0.1:29100` (same credentials). The same command works for AWS S3 or any S3-compatible store; only the endpoint and credentials change. The adapter always uses path-style addressing in these tests.

### Large-object test

`crates/adapters/rustfs/tests/large_object.rs` runs in its own test binary because it installs a counting global allocator (the workspace's only `unsafe` code, a thin wrapper over `System`). It records the heap before the transfer, uploads `RUSTDRIVE_CONFORMANCE_LARGE_BYTES` in 8 MiB parts, reads the object back while verifying it, and fails if the peak heap growth reaches 64 MiB.

## Adding a new backend

A backend that speaks the S3 API needs no new code: point the command above at it. If it passes, it may be used.

A backend that needs its own adapter:

1. Implement `rustdrive_application::BlobStore` (and `HealthProbe`, so `/readyz` can report it) in a new crate under `crates/adapters/`. Map every failure onto `BlobError` as described in [Errors](#errors); never return `Transport` for a missing key or rejected credentials.
2. Add `rustdrive-blob-conformance` and `tokio` (features `macros`, `rt-multi-thread`) as dev-dependencies.
3. Write a factory: an async expression returning `Option<Box<dyn BlobStore>>`. Return `None` when the backend is not configured, so the suite is skipped (or fails under `RUSTDRIVE_REQUIRE_CONFORMANCE`).
4. Expand the macro in a test file, which generates one `#[tokio::test]` per case:

   ```rust
   // crates/adapters/<name>/tests/conformance.rs
   use rustdrive_application::BlobStore;

   async fn store_from_env() -> Option<Box<dyn BlobStore>> {
       let endpoint = std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT").ok()?;
       // Build and connect the store; create its bucket or container if needed.
       Some(Box::new(MyStore::connect(&endpoint).await.expect("connect")))
   }

   rustdrive_blob_conformance::conformance_tests!(store_from_env());
   ```

5. Copy `large_object.rs` from the S3 adapter's tests and point it at your factory, so the bounded-memory requirement is checked too.
6. Run `cargo test -p <your-crate> --test conformance --test large_object` with the backend's settings and `RUSTDRIVE_REQUIRE_CONFORMANCE=1`, then add the backend to the CI conformance matrix.

`crates/adapters/rustfs/tests/common/mod.rs` is the reference factory; `crates/blob-conformance/src/memory.rs` shows the macro used with the in-memory store.
