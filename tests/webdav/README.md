# WebDAV conformance: litmus

`run.sh` serves a node (`tests/s3/serve.sh`), creates a WebDAV app password for the member and
runs [litmus](https://notroj.github.io/litmus/) against the member's personal drive
(`/dav/personal/`). The `webdav` job of `.github/workflows/compat.yml` runs it on every push
and pull request, with litmus built from the tarball pinned there.

| Suite      | What it covers                                           |
|------------|----------------------------------------------------------|
| `basic`    | OPTIONS, PUT, GET, DELETE, MKCOL                         |
| `copymove` | COPY and MOVE, overwrite and depth semantics             |
| `props`    | PROPFIND and PROPPATCH of dead properties               |
| `locks`    | LOCK, UNLOCK, lock discovery, If headers, shared locks   |

Every test of the four suites must pass. litmus skips a suite whose prerequisite failed, so
the runner fails on a `SKIPPED` line too. litmus prints warnings (for example about a
`Content-Type` it does not expect) without failing; they are not gated.

The `http` suite (`Expect: 100-continue`) and `largefile` are not run: phase 4a scopes
WebDAV conformance to the four suites above (openspec/changes/archive/2026-12-09-phase-4a-s3-webdav, task 3.5).

## Running locally

```sh
cargo build -p rustdrive --bin rustdrive --example test_issuer
COMPAT_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:15433/rustdrive \
COMPAT_BLOB_ENDPOINT=http://127.0.0.1:29000 \
LITMUS=/path/to/litmus \
  tests/webdav/run.sh
```

The server needs PostgreSQL and an S3 blob store (RustFS or MinIO); the test issuer stands in
for Pyloros, so no secret is needed. Plain HTTP is allowed through
`dav.allow_insecure_http` (C13). See `tests/s3/serve.sh` for the ports and the remaining
variables.
