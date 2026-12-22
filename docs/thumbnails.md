# Thumbnails: formats, limits and the sandbox

Rustdrive makes a small picture of image files so the web grid, the preview and the terminal app can show it instead of an icon. The files are written by anyone who can upload, so decoding them is treated as hostile work: it runs in a WebAssembly sandbox inside the worker, with fixed limits, and its answer is checked before it is stored. This page describes the formats, the limits, the sandbox and what it does not protect against. The design is `openspec/changes/thumbnails-previews/design.md` (TH1 to TH5).

## Formats and output

| Format | Thumbnail |
| --- | --- |
| JPEG (baseline and progressive, RGB, grayscale and CMYK) | Yes |
| PNG (8 and 16 bits, palette, transparency) | Yes |
| WebP (lossy and lossless; the first frame of an animation) | Yes |
| GIF (the first frame) | Yes |
| PDF | Not yet: release 2, after a check on real files |
| HEIC, video, Office, SVG, TIFF, AVIF, RAW, BMP | No; they keep their icon |

The format is decided from the file's first bytes, never from its name or declared type: a PNG named `photo.jpg` is decoded as a PNG, and an SVG named `photo.png` is refused as `unsupported`.

Every thumbnail is one JPEG at quality 80 whose longer side is at most 512 pixels. A smaller picture keeps its size; nothing is enlarged. The picture is turned upright by its EXIF orientation, converted to sRGB from an embedded RGB ICC profile (Display P3 photos, for example; without a profile the pixels are taken as sRGB, as browsers do), and transparency is laid on white. Only pixels are written: no EXIF, GPS position, ICC profile, XMP or comment from the original reaches the thumbnail.

## Outcomes

A render ends in a thumbnail or in one of these reasons, the `outcome` of `rustdrive_thumbnails_made_total`:

| Reason | Meaning | Whose fault |
| --- | --- | --- |
| `unsupported` | Not JPEG, PNG, WebP or GIF by its first bytes | The file's |
| `damaged` | One of them, but it does not decode | The file's |
| `too_large` | Over the size limit (judged before the file is read) or the pixel limit (judged from the header, before any pixel is decoded) | The file's |
| `memory` | The decode needed more than the sandbox's memory | The file's |
| `timeout` | The decode ran past its time limit (or its fuel) | Tried again later (design TH5) |
| `crashed` | The decoder trapped, or answered with something that is not a valid thumbnail | The file's |

A stream that fails, or that is longer or shorter than the content's size, is an error rather than a reason: storage, not the file, is wrong, and the job retries.

## Limits

| Limit | Default | Setting |
| --- | --- | --- |
| File size | 64 MiB | `thumbnails.max_source_bytes` |
| Pixels, from the header | 50 million | `thumbnails.max_pixels` |
| Sandbox memory, the file included | 256 MiB | `thumbnails.memory_bytes` |
| Time per decode | 10 s | `thumbnails.timeout_ms` |
| Instructions per decode | none | fuel is off by default: metering slows every decode, and the time limit already stops any loop |
| Decodes at once, per shard | 2 | `jobs.kinds.thumbnail.max_running` |
| Thumbnail size accepted from the sandbox | 256 KiB (4 MiB for the [larger picture](#the-larger-picture)) | fixed |

The memory limit is exact: the sandbox's linear memory cannot grow past it, and a growth that would is stopped and recorded as `memory`. The time limit is checked every 10 ms while the decoder runs, so a decoder that loops forever is stopped within a few milliseconds of its deadline (the tests allow one second). A 12-megapixel JPEG needs 42 MiB and 0.16 s on two laptop cores; [the measurements](ops/reference-runs/README.md#thumbnail-decoding) give the rest.

## The larger picture

The same renderer makes a picture of at most 2,048 px a side for the AI metadata pipeline (`openspec/changes/ai-metadata-pipeline`, AI6): what a model is sent instead of the file, so no EXIF, GPS position or other metadata leaves with it. The decoder, its limits and the checks are those of a thumbnail; only the size limit of the answer differs, 4 MiB instead of 256 KiB. An answer above that ends as `crashed`: only pictures close to random noise get there, a page scanned at 300 dpi takes about 0.6 MB. The picture is never stored. The `ai.process` job asks for it ([ai.md](ai.md#what-is-sent)), also while `thumbnails.enabled` is `false`. A 12-megapixel JPEG took 0.28 s and 51 MiB in the server image on a busy laptop; [the measurements](ops/reference-runs/README.md#pictures-for-a-model) give the rest.

## The sandbox

The decoders are pure-Rust crates (`image` 0.25 with `zune-jpeg`, `png`, `image-webp` and `gif`, and `moxcms` for colour) compiled to a core WebAssembly module, `crates/adapters/thumbnails-wasmtime/guest`. The module **imports nothing**: it has no files, network, clock, random numbers, database or keys to reach, because none is given to it, and the renderer refuses to load a module that imports anything. wasmtime runs it in the worker process, on the 48 long-term-support line that the hooks role uses.

For each file the renderer:

1. creates a fresh instance with its own memory limit and deadline, so nothing carries over from one tenant's file to the next;
2. asks the module for room for the file (`thumb_alloc`) and streams the decrypted bytes into the instance's memory as storage delivers them, without a second copy in the host;
3. asks for the thumbnail (`thumb_render`, with the size and the pixel limit), on a blocking thread;
4. checks the answer before anyone trusts it: within its size limit, inside the instance's memory, a JPEG from its start marker to its end marker, and a frame of 1 pixel to the size asked for a side; anything else is `crashed`;
5. drops the instance.

| Export | Use |
| --- | --- |
| `memory` | The instance's memory |
| `thumb_version() -> u32` | The decoder's version; a file refused by an older version may be tried again |
| `thumb_alloc(len: u32) -> u32` | Where to write the file's `len` bytes |
| `thumb_render(max_side: u32, max_pixels: u64) -> u32` | 0 for a thumbnail; 1 `unsupported`, 2 `damaged`, 3 `too_large`; any other value is `crashed` |
| `thumb_output_ptr() -> u32`, `thumb_output_len() -> u32` | Where the JPEG is |

The `ThumbnailRenderer` port (`crates/application/src/ports/thumbnail_renderer.rs`) is what the thumbnail job sees; the adapter is `rustdrive-thumbnails-wasmtime`. The port leaves room to move decoding to a process of its own later.

### What the sandbox does not protect against

- **A wasmtime escape.** The decoder runs in the worker process, which holds the KMS master key and every tenant's keys. A decoder bug alone gives an attacker the sandbox's memory only, but a decoder bug together with a bug in wasmtime's compiler or runtime could reach the process. Keep wasmtime on its supported line: `scripts/check_advisories.py` fails CI when a locked crate, the decoder's included, has an open advisory. Turn thumbnails off (`thumbnails.enabled = false`) if an unpatched wasmtime advisory concerns you.
- **Wrong pictures.** A crafted file can make the decoder draw whatever its author wants. The picture is only ever a picture of that one file, shown to people who may read the file anyway.
- **Load.** Somebody who uploads and opens many slow files spends up to the time limit per file and delays other people's thumbnails, but no other kind of job; two decodes at most run per shard.
- **Side channels.** Timing and speculative-execution attacks between instances in one process are not in scope; the module can read no clock to measure them.
- **The original.** The sandbox protects the server from the file, not the file from the people who may read it. Thumbnails have the same access, encryption and lifetime as their content (design TH7 to TH10).

## When a thumbnail is made

Nothing happens at upload. The first time somebody who may read a file asks for its thumbnail, the answer is the picture if there is one; otherwise a `thumbnail` job is queued, one per content and size however many ask, and the answer is "pending" (202 with `Retry-After` over REST: [files](api/files.md#thumbnails), [share links](api/share-links.md#thumbnails)). Files stored before the upgrade are handled the same way, so there is no backfill. A file waiting for its virus scan cannot be looked up, so it is first decoded once its scan passes.

A thumbnail belongs to the content, not to the file: copies, restored versions and identical uploads share it, and a copy is served at once. The request checks access exactly as a download does: 404 with an audited denial without read access, 410 `content_destroyed` after a shred. A readable file without a thumbnail answers 404 `no_thumbnail`: it does not qualify (its declared type, or for a generic type its extension, is not one of the four formats, or it is over the size limit), thumbnails are off, its decode was refused, or a failure is within its hour.

The job reads the content, decodes it with no transaction open, encrypts the picture in memory and stores it with one write, then commits:

- **A refusal that is the file's fault** is recorded and never decoded again by the same decoder; a release with a newer `DECODER_VERSION` tries it once more on the next request.
- **A timeout or an error** (storage, the sandbox) fails the attempt, which is retried with backoff. A job has three attempts; the third decodes nothing and records `timeout` or `error`, so a file that kills workers is not decoded forever. A request after an hour queues a new job.
- **The commit** locks the content's row and the keys that wrap its key and the picture's, and stores the picture only while the content is live, referenced and readable. A picture whose commit does not happen is deleted from the store at once. The same commit deletes up to 100 of the tenant's `thumbnail` jobs that succeeded more than a day ago.

## Encryption and lifetime

A picture is an ordinary blob of the tenant: a random key wrapped by the tenant's KEK, a random object name and no dedup locator, so nothing outside the database shows that two files are identical, and confidential folders' thumbnails are never shared. Key rotation re-wraps it like any blob. It is not counted in anyone's quota; the operators' physical bytes include it ([quotas.md](quotas.md#what-counts)).

One function ends thumbnails, `drop_thumbnails` in `crates/application/src/content/accounting.rs` (paths that end the content call it through `drop_derived`, which ends [AI insights](ai.md) too): it deletes the record, destroys the picture's key and releases its one reference, in the transaction of the change that ends the content:

| When | What happens |
| --- | --- |
| The content's key is shredded ([keys.md](keys.md#crypto-shredding)) | The thumbnail is dropped with it; a tenant shred needs nothing more, the picture's key being wrapped by the same KEKs |
| Blob GC deletes the content's row ([ops/gc.md](ops/gc.md)) | The thumbnail is dropped; the picture's object is collected after the grace period |
| An operator purges | Below |

A legal hold keeps the content referenced, so its thumbnail stays; a refused shred changes nothing, and a purge may drop the thumbnail of held content, which can be made again ([retention.md](retention.md)).

## Turning off and purging

`thumbnails.enabled = false` turns them off: no file offers one, none is queued or made, and requests answer `no_thumbnail`. Stored thumbnails stay until their content goes or until they are purged. A build without the decoder module behaves the same.

```text
rustdrive admin thumbnails purge --tenant <org>
rustdrive admin thumbnails purge          # every tenant active on every configured shard
```

The purge drops the thumbnails in batches of 500 contents, each in a transaction of its own with an audited, hidden `thumbnails.purged` event (`records`, `pictures`) by `operator:cli`; a purge that finds nothing records one with zero. An interrupted purge loses nothing: run it again to finish. Purging while thumbnails are on is also how to have them made again. It prints one line per tenant:

```text
tenant org-acme: 1520 thumbnails purged (1498 pictures), 4 batches
```

## Metrics

| Metric | Labels | Role |
| --- | --- | --- |
| `rustdrive_thumbnails_made_total` | `outcome`: `ready` or a reason above, `error` | worker |
| `rustdrive_thumbnail_duration_seconds` | | worker, after a decode |
| `rustdrive_thumbnail_requests_total` | `result`: `hit`, `pending`, `none` | api |

The Workers dashboard has a Thumbnails row ([observability](ops/observability.md#dashboards)).

## Building

The module is built outside the main workspace, with its own lock file, and embedded into the binary by the adapter's `build.rs`:

```sh
rustup target add wasm32-unknown-unknown
cargo build --locked --release --target wasm32-unknown-unknown \
  --manifest-path crates/adapters/thumbnails-wasmtime/guest/Cargo.toml
export RUSTDRIVE_THUMBNAIL_MODULE="$PWD/crates/adapters/thumbnails-wasmtime/guest/target/wasm32-unknown-unknown/release/rustdrive_thumbnailer.wasm"
cargo build --release -p rustdrive
```

`RUSTDRIVE_THUMBNAIL_MODULE` must be an absolute path. When it is set and names no file, or a file that is not a core WebAssembly module, the build fails. The image (`deploy/image/Dockerfile`, stage `thumbnailer`) always sets it, so no image is built without the module. A plain `cargo build` leaves it unset: the binary works, thumbnails are off, and a node with the `worker` role says so at startup:

```text
WARN thumbnails are off: this build embeds no thumbnail decoder (build with RUSTDRIVE_THUMBNAIL_MODULE)
```

### Changing a decoder

Update the version in `guest/Cargo.toml` (versions are pinned with `=`), run `cargo update` there, and raise `DECODER_VERSION` in `guest/src/lib.rs`, so files refused by the older version are tried again. The guest's lock file is in the advisory check like every other.

## Testing

```sh
# Golden tests of the pipeline, natively.
cargo test --locked --manifest-path crates/adapters/thumbnails-wasmtime/guest/Cargo.toml
# The sandbox; with the module embedded and required, nothing skips.
RUSTDRIVE_THUMBNAIL_MODULE=... RUSTDRIVE_REQUIRE_THUMBNAIL_MODULE=1 \
  cargo test -p rustdrive-thumbnails-wasmtime
# The measurement table.
RUSTDRIVE_THUMBNAIL_MODULE=... cargo run --release -p rustdrive-thumbnails-wasmtime --example thumbnail_bench
```

Every test input is generated by the tests themselves; [ci.md](ci.md#thumbnailsyml-every-pull-request-and-push-to-main) lists what each suite proves.

The request, the job and the drops:

```sh
# Fakes: access, quarantine, one job per content, each outcome, the hour's wait, sharing,
# shreds and GC, rotation, the purge.
cargo test -p rustdrive-application usecases::thumbnails
# PostgreSQL: a blob shred, a tenant shred and a delete with GC before, during and after the
# job, and at the same time; every deletion path against held content.
RUSTDRIVE_TEST_DATABASE_URL=... cargo test -p rustdrive-postgres \
  --test thumbnail_races --test deletion_paths --test thumbnails
# Tenant moves: ready, refused and pending thumbnails through a fenced move and, with the
# logical pair (scripts/pg_logical_pair.sh), an online one: checksums, pictures served on the
# destination without a second decode, a shred there dropping them, the departed purge.
RUSTDRIVE_TEST_DATABASE_URL=... cargo test -p rustdrive --test tenant_move_online thumbnails::
```
