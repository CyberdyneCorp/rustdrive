# Upload hooks: the WIT world, limits and an authoring guide

An upload hook is a tenant's WebAssembly component that RustDrive runs on uploads. A
**pre-commit** hook judges an upload before its new version becomes visible and can reject
it; a **post-commit** hook runs in a background job after the commit and can write metadata,
labels and annotations. Components run in the `hooks` role, a separate process with a
wasmtime sandbox ([operations.md](operations.md#roles)), never on an API node.

This page is for hook authors: the interface a component implements, the limits it runs
under, and how to write, build, test and register one. The three examples in
[`examples/hooks/`](../examples/hooks) are complete hooks you can start from.

## The `rustdrive:hooks` world

Components implement the world `upload-hook` of the package `rustdrive:hooks@0.1.0`, in
[`wit/rustdrive-hooks.wit`](../wit/rustdrive-hooks.wit). A change to that file is a new
version of the package; RustDrive refuses a component built against a world it does not
support (422 `invalid_component`, with the difference in `mismatch`).

### Exports

| Function | When it runs | Result |
|----------|--------------|--------|
| `pre-commit(file: file-info) -> verdict` | After the upload is received and before the version is committed, with no transaction open. The uploader waits for it | `accept`, or `reject(reason)`: the upload fails with 422 `hook_rejected` and `reason` (cut to 1 KiB, control characters removed) |
| `post-commit(file: file-info) -> result<_, string>` | In a `hook.post_commit` job after the commit | `ok` records the run as `completed` and emits `hook.completed`; `err(message)` records `failed`, emits `hook.failed`, and the job is retried with the queue's backoff |

A component exports both functions; the binding's trigger chooses which one runs. A hook that
only judges uploads returns `Ok(())` from `post-commit`, and one that only processes files
returns `accept` from `pre-commit`.

`file-info` describes the upload:

| Field | Meaning |
|-------|---------|
| `node-id`, `version-id` | The IDs the commit uses (pre-allocated for a pre-commit run) |
| `name` | The file name |
| `mime` | The MIME type the uploader declared: do not trust it for security decisions; read the bytes |
| `size` | Size in bytes |
| `path` | The file's path in its drive, from the drive root (`/Folder/name.pdf`) |

### Host functions (`rustdrive:hooks/host`)

| Function | Behavior |
|----------|----------|
| `read-chunk(offset, len) -> result<list<u8>, string>` | Decrypted bytes of the file from `offset`, at most `len` and at most 768 KiB per call (a shorter chunk is not the end of the file); an empty list past the end. All reads of one run together stop at `hooks.max_read_bytes`, after which the call returns an error |
| `get-metadata(namespace) -> option<string>` | The file's metadata document in `namespace` as JSON, if it has one |
| `set-metadata(doc-json) -> result<_, string>` | Replaces the document in the hook's own namespace, `hook.<name>`, with `doc-json`: a JSON object of at most 64 KiB. A hook cannot write any other namespace |
| `add-label(name) -> result<_, string>` | Attaches an existing label of the tenant; a hook cannot create labels |
| `add-annotation(anchor-json, body-json) -> result<_, string>` | Adds an annotation on the run's version ([api/annotations.md](api/annotations.md) describes anchors and bodies) |
| `http-fetch(request) -> result<response, string>` | Sends an HTTPS request through the egress guard with the tenant's allowlist: private, loopback and metadata addresses are refused before any connection, redirects are never followed and at most 1 MiB of the response body is read. A refusal returns only its class, never the resolved address |
| `log(level, msg)` | `0` trace, `1` debug, `2` info, `3` warn, `4` error; the run keeps at most 64 KiB of logs, shown in test runs |

The writes (`set-metadata`, `add-label`, `add-annotation`) take effect only when the run
succeeds: a pre-commit run's writes are committed in the same transaction as the version it
accepts, a post-commit run's in one transaction after it completes. A run that rejects,
fails, traps or ends on a limit writes nothing, so a retried post-commit run never writes
twice; a binding that already completed for a version is not run again.

### WASI

Besides `host`, a component may import only `wasi:cli`, `wasi:io`, `wasi:clocks` and
`wasi:random` (preview 2). It runs with no preopened directory, no environment variables, no
arguments and an empty stdin; stdout and stderr go to the run's log. A component importing
`wasi:filesystem`, `wasi:sockets` or `wasi:http` is `invalid_component`: the only way out of
the sandbox is `http-fetch`. Rust's standard library for `wasm32-wasip2` imports the
filesystem only when the code uses it (`std::fs`, `std::env::current_dir`).

## Limits

Each run gets a fresh instance with these limits. The defaults are the operator's settings
([operations.md](operations.md#configuration)); a hook should stay well inside them.

| Limit | Default | Setting | When exceeded |
|-------|---------|---------|---------------|
| Fuel (roughly, WebAssembly instructions) | 5 × 10⁹ | `hooks.fuel_per_run` | `limit_exceeded` |
| Linear memory | 64 MiB | `hooks.memory_bytes` | the allocation fails; `limit_exceeded` |
| Table elements, instances | 10,000, 10 | | `limit_exceeded` |
| Pre-commit wall-clock budget | 2 s | `hooks.pre_commit_budget_ms` | `timeout` |
| Post-commit wall-clock budget | 30 s | `hooks.post_commit_budget_ms` | `timeout` |
| Bytes read with `read-chunk` | 16 MiB | `hooks.max_read_bytes` | `read-chunk` returns an error |
| Component size | 16 MiB | `hooks.max_component_bytes` | registration answers 413 |
| Metadata document | 64 KiB | `metadata.max_doc_bytes` | `set-metadata` returns an error |
| Logs | 64 KiB per run | | later lines are dropped |
| Rejection reason | 1 KiB | | cut |
| `http-fetch` response body | 1 MiB | | cut |

A run ends with one outcome: `accepted` or `rejected` (pre-commit), `completed` (post-commit),
`failed` (the component returned an error), `trapped` (a panic or other trap), `timeout`,
`limit_exceeded` (fuel or memory), or `crashed` (the hooks role lost the run). A pre-commit
run that does not end in `accepted` or `rejected` fails closed: the upload is rejected with
the generic reason "the upload was rejected by an upload hook", unless the binding sets
`failOpen`. The same holds when no hooks role is reachable.

## Writing a hook in Rust

The [`reject-executables`](../examples/hooks/reject-executables) example is a complete
pre-commit hook; this section builds it from an empty directory.

### 1. Set up the crate

Install the target and create a library crate:

```sh
rustup target add wasm32-wasip2
cargo new --lib reject-executables
mkdir reject-executables/wit
cp wit/rustdrive-hooks.wit reject-executables/wit/   # from a RustDrive checkout
```

A hook is a `cdylib`; on `wasm32-wasip2`, cargo links it straight into a component.
`wit-bindgen` generates the Rust side of the world; use the version the RustDrive release
names (the examples pin it).

<!-- guide: Cargo.toml -->
```toml
[package]
name = "reject-executables"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
wit-bindgen = { version = "=0.64.0", default-features = false, features = ["macros", "realloc"] }

[profile.release]
opt-level = "s"
lto = true
codegen-units = 1
strip = true
panic = "abort"
```

The release profile keeps the component small (this one is about 50 KiB): tenants upload it
and every run instantiates it.

### 2. Implement the world

`wit_bindgen::generate!` turns the world into Rust: the host functions in
`rustdrive::hooks::host`, the types `FileInfo` and `Verdict`, and a `Guest` trait with one
method per export. Implement `Guest` on a type and name it in `export!`:

<!-- guide: src/lib.rs -->
```rust
//! A pre-commit hook that rejects executables: ELF, Windows PE (and DOS) and Mach-O files,
//! universal (fat) Mach-O included. It looks at the file's first bytes, not at its name or
//! MIME type, which the uploader chooses.

wit_bindgen::generate!({
    path: "wit/rustdrive-hooks.wit",
    world: "upload-hook",
});

use rustdrive::hooks::host;

/// The bytes the hook judges.
const HEAD_LEN: u64 = 8;

/// The leading bytes of each refused format.
const MAGICS: &[(&[u8], &str)] = &[
    (b"\x7fELF", "ELF"),
    (b"MZ", "Windows PE"),
    (b"\xfe\xed\xfa\xce", "Mach-O"),
    (b"\xfe\xed\xfa\xcf", "Mach-O"),
    (b"\xce\xfa\xed\xfe", "Mach-O"),
    (b"\xcf\xfa\xed\xfe", "Mach-O"),
];

/// The most architectures a universal Mach-O names. Java class files share its magic,
/// `CA FE BA BE`, but follow it with a version of 45 or more.
const MAX_FAT_ARCHS: u32 = 30;

struct RejectExecutables;

impl Guest for RejectExecutables {
    fn pre_commit(file: FileInfo) -> Verdict {
        let head = match read_prefix(HEAD_LEN) {
            Ok(head) => head,
            // A file the hook cannot judge is refused, like a hook that fails.
            Err(error) => return Verdict::Reject(format!("the upload could not be read: {error}")),
        };
        match executable_format(&head) {
            Some(format) => {
                host::log(2, &format!("{}: {format} executable", file.path));
                Verdict::Reject(format!("{format} executables are not allowed"))
            }
            None => Verdict::Accept,
        }
    }

    fn post_commit(_file: FileInfo) -> Result<(), String> {
        Ok(())
    }
}

/// The first `len` bytes of the file, fewer only when it is shorter: the host may answer
/// fewer bytes than asked, so the hook reads on until a call returns nothing.
fn read_prefix(len: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    while (bytes.len() as u64) < len {
        let chunk = host::read_chunk(bytes.len() as u64, (len - bytes.len() as u64) as u32)?;
        if chunk.is_empty() {
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn executable_format(head: &[u8]) -> Option<&'static str> {
    if is_fat_mach_o(head) {
        return Some("Mach-O");
    }
    MAGICS
        .iter()
        .find(|(magic, _)| head.starts_with(magic))
        .map(|(_, format)| *format)
}

/// A universal Mach-O: its magic, then a small architecture count in the same byte order.
fn is_fat_mach_o(head: &[u8]) -> bool {
    let count = match head {
        [0xca, 0xfe, 0xba, 0xbe | 0xbf, a, b, c, d, ..] => u32::from_be_bytes([*a, *b, *c, *d]),
        [0xbe | 0xbf, 0xba, 0xfe, 0xca, a, b, c, d, ..] => u32::from_le_bytes([*a, *b, *c, *d]),
        _ => return false,
    };
    (1..=MAX_FAT_ARCHS).contains(&count)
}

export!(RejectExecutables);
```

Guidelines that keep a hook inside its limits and its verdicts useful:

- Read only what you need: a pre-commit hook has a 2-second budget, which the uploader
  waits for. Read in a loop (the examples ask for 8 bytes, 64 or 512 KiB per call) until you
  have enough or a call returns an empty chunk: a chunk may be shorter than asked, even a
  chunk of 8 bytes.
- Bound what you decompress: a small file can inflate to gigabytes. The `pdf-text` example
  caps every stream it decodes, while the document loads too.
- Judge the bytes, not `mime` or `name`: the uploader chooses both.
- Write reasons for the uploader: the reason of a `reject` is shown to them as is.
- Return `err` from `post-commit` only for failures worth retrying; a file the hook does not
  apply to is `Ok(())` with no writes.
- Do not panic: a panic is a trap, which fails the run (and, for a fail-closed pre-commit
  binding, rejects the upload with the generic reason instead of yours).

### 3. Build

```sh
cargo build --release --target wasm32-wasip2
ls target/wasm32-wasip2/release/reject_executables.wasm
```

`wasm-tools component wit target/wasm32-wasip2/release/reject_executables.wasm` prints the
world the component implements and the interfaces it imports, if you have
[wasm-tools](https://github.com/bytecodealliance/wasm-tools) installed.

### 4. Test locally

The examples harness ([`examples/hooks/src/lib.rs`](../examples/hooks/src/lib.rs)) runs a
component against an in-memory host with the default limits (fuel, memory, reads, and the
2 s and 30 s budgets on a 10 ms epoch ticker) and the WASI subset, stdout and stderr going
to the log, and reports the verdict, the writes, the logs, the bytes read, the fuel used and
the peak linear memory; a run that ends on a limit or a trap is an error of the harness.
`Upload::with_chunk_cap` makes `read-chunk` answer short chunks, to test that a hook reads
on. Its tests
([`examples/hooks/tests/examples.rs`](../examples/hooks/tests/examples.rs)) show how to call
it; copy one for your own hook. From a RustDrive checkout:

```sh
scripts/build_hooks.sh                      # builds every example into build/hooks
RUSTDRIVE_HOOK_FIXTURES=build/hooks cargo test --locked --manifest-path examples/hooks/Cargo.toml
```

### 5. Register, test and bind

These calls need a token with the `rustdrive:admin` scope and the `drive.admin.hooks`
permission, which tenant admins hold. The component's name is a hook name: a lowercase
letter, then lowercase letters, digits or `_` (it names the namespace `hook.<name>`, so
`reject_executables`, not `reject-executables`).

```sh
# Upload: 201 {id, name, version, sha256, state: "staged"}; each upload of a name is its next version.
curl -sf -X POST "$RD/v1/hooks?name=reject_executables" \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/wasm' \
  --data-binary @target/wasm32-wasip2/release/reject_executables.wasm

# Dry run on a sample: the verdict, writes, logs, fuel and duration; nothing is committed.
curl -sf -X POST "$RD/v1/hooks/$HOOK_ID/test?name=tool&mimeType=application/octet-stream" \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/octet-stream' \
  --data-binary @/bin/ls

# Bind it: pre-commit, on every upload under a folder, enabled, failing closed.
curl -sf -X POST "$RD/v1/hook-bindings" \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d "{\"componentId\": \"$HOOK_ID\", \"trigger\": \"pre_commit\",
       \"filter\": {\"folderId\": \"$FOLDER_ID\"}, \"priority\": 0, \"enabled\": true}"
```

A binding's `filter` narrows the uploads it runs on (`folderId`: that folder's subtree,
`mimeTypes`, `minSize`, `maxSize`); bindings run in `priority` order, lowest first, and the
first rejection ends the upload. To roll back, `PATCH /v1/hook-bindings/{id}` with the
`componentId` of an earlier version of the same name. `GET /v1/hooks/{id}/runs` lists each
run with its outcome, fuel and duration.

## The examples

| Example | Name to register | Trigger | What it does |
|---------|------------------|---------|--------------|
| [`reject-executables`](../examples/hooks/reject-executables) | `reject_executables` | `pre_commit` | Rejects ELF, Windows PE (and DOS) and Mach-O files (universal binaries included) by their first 8 bytes, reading on after a short chunk |
| [`exif-extractor`](../examples/hooks/exif-extractor) | `exif_extractor` | `post_commit` (filter `mimeTypes: ["image/jpeg"]`) | Stores the EXIF fields of the primary image in `hook.exif_extractor`, one string per field (`{"Make": "Canon", "DateTimeOriginal": "2026:12:06 10:30:00", "ExposureTime": "1/125 s", ...}`), reading at most 256 KiB; a photo without EXIF gets no document |
| [`pdf-text`](../examples/hooks/pdf-text) | `pdf_text` | `post_commit` (filter `mimeTypes: ["application/pdf"]`) | Stores `{"pages", "text", "truncated"}` in `hook.pdf_text`, the text cut to fit a 64 KiB document. Every stream it decompresses, while loading as well, is capped at 16 MiB. A file over 16 MiB, one that does not parse and one whose text cannot be extracted get no document and a log line, and the run completes (a retry would not change them); only a failed read fails the run |

`examples/hooks/` is a Cargo workspace of its own, outside the main one: the examples build
for `wasm32-wasip2` and pin `wit-bindgen`, and its root package is the harness, which links
wasmtime. `scripts/build_hooks.sh` builds every crate under `examples/hooks/*/` (and the
runtime's test fixtures) by glob into `<directory name>.wasm`; `.github/workflows/hooks.yml`
runs it, then the harness with `RUSTDRIVE_HOOK_FIXTURES` set, so a component that fails to
build or is missing fails CI. Without that variable and without a build, the harness tests
skip. A test also checks that the code blocks of step 1 and 2 of this guide match the
`reject-executables` example (apart from the WIT path), so the guide's example is the one CI
builds.
