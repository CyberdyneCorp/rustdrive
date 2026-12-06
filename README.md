# Rustdrive

Rustdrive is a self-hosted, Google-Drive-class file backend in Rust. RustFS stores encrypted bytes, PostgreSQL holds the file tree and metadata, and Pyloros handles identity, RBAC and ReBAC. IPFS, Arweave, S3, WebDAV, MCP, a SvelteKit web app and a Termite-based TUI sit on top as extra interfaces.

One binary runs every role (`rustdrive serve --role api,worker,...`); each node is stateless, and every external system sits behind a port so it can be swapped or mocked.

Status: phase 0 (foundations). The workspace, the role-based binary with health checks and migrations, and the blob store port with its S3 adapter are in place. Drive features start in phase 1.

## Documentation

| Document | Contents |
| --- | --- |
| [ROADMAP.md](ROADMAP.md) | Phases, exit gates and risk commitments |
| [docs/architecture.md](docs/architecture.md) | Architecture reference and decision log |
| [docs/operations.md](docs/operations.md) | Commands, roles, configuration, health checks, shutdown |
| [docs/blob-store.md](docs/blob-store.md) | The `BlobStore` contract and how to run its conformance suite |
| [docs/api/conventions.md](docs/api/conventions.md) | Pagination, `fields=`, ETags and `Idempotency-Key` rules of the REST API |
| [docs/api/changes.md](docs/api/changes.md) | Change feed: cursors, resume, ordering, read-time authorization, retention |
| [docs/authentication.md](docs/authentication.md) | Token verification, role claims, tenant selection, scopes and permissions |
| [docs/authz.md](docs/authz.md) | Tenants, permissions, the phase-1 access rule, 404 vs 403, denial audit, phase-2 ReBAC |
| [docs/encryption.md](docs/encryption.md) | Blob encryption format and key hierarchy |
| [docs/audit.md](docs/audit.md) | Hash-chained audit log, checkpoints and verification |
| [docs/api/files.md](docs/api/files.md) | Uploading (simple and tus) and downloading, with curl examples the CI smoke job runs |
| [docs/api/file-requests.md](docs/api/file-requests.md) | File requests: upload-only links, uploader subfolders, limits, quarantine, with curl examples the CI smoke job runs |
| [docs/api/metadata-schemas.md](docs/api/metadata-schemas.md) | JSON Schemas for metadata namespaces: admin registration, versions, validation of writes, with curl examples the CI smoke job runs |
| [docs/api/labels.md](docs/api/labels.md) | The tenant's label catalog and labels on files and folders, with curl examples the CI smoke job runs |
| [docs/api/comments.md](docs/api/comments.md) | Threaded comments on files: replies, resolve, deletion keeping replies, mentions, events, with curl examples the CI smoke job runs |
| [docs/api/downloads.md](docs/api/downloads.md) | Streamed downloads: ranges, `If-Range`, 410 for shredded content, integrity aborts |
| [docs/api/metadata.md](docs/api/metadata.md) | Namespaced metadata on files and folders: namespaces, merge patch, ETags, events, with curl examples the CI smoke job runs |
| [docs/api/search.md](docs/api/search.md) | Search: the filter language, scope and authorization, pages, the `labels` and `metadata` expansions, with curl examples the CI smoke job runs |
| [docs/api/annotations.md](docs/api/annotations.md) | Annotations: anchors, bodies, versions, resolve and reopen, events, with curl examples the CI smoke job runs |
| [docs/keys.md](docs/keys.md) | KEK rotation and crypto-shredding |
| [docs/hooks.md](docs/hooks.md) | Upload hooks: the WIT world, sandbox limits, and a guide to writing, testing and registering a hook, with three examples |
| [docs/ci.md](docs/ci.md) | CI and nightly workflows, named exit-gate tests, smoke tests, the cognitive-complexity gate |
| [deploy/README.md](deploy/README.md) | Local development stack: start, stop, reset, login |
| [openspec/](openspec/) | Specs and change proposals (OpenSpec) |

## Quick start

Requirements: Rust (the toolchain is pinned in `rust-toolchain.toml`; rustup installs it), Docker for the development stack, Python 3 for the scripts in `scripts/`.

Build and check:

```sh
cargo build --workspace
cargo fmt --all --check
cargo clippy --workspace -- -D warnings
python3 scripts/check_dependency_direction.py
```

Test:

```sh
cargo test --workspace
```

Tests that need PostgreSQL or an object store skip themselves unless configured: set `RUSTDRIVE_TEST_DATABASE_URL` for the database tests, and see [docs/blob-store.md](docs/blob-store.md#running-against-rustfs-or-minio) for the blob store conformance suite.

Functions stay within cognitive complexity 15 (Rust, enforced by clippy) and 12 (web, enforced by eslint); `python3 scripts/check_complexity_gate.py` checks that both limits are configured. [docs/ci.md](docs/ci.md) lists every CI check and how to run the smoke tests and the nightly 5 GiB upload test locally.

Run: start the development stack as described in [deploy/README.md](deploy/README.md), then:

```sh
cargo run -p rustdrive -- migrate
cargo run -p rustdrive -- serve --role api,worker
curl -s localhost:8080/readyz
```

Database URL, blob store and identity settings come from a config file or `RUSTDRIVE_<SECTION>__<KEY>` environment variables; see [docs/operations.md](docs/operations.md#configuration).

## Repository layout

```text
crates/
  domain/              rustdrive-domain          entities, value objects, policies; no I/O
  application/         rustdrive-application     use cases and ports (BlobStore, HealthProbe, ...)
  crypto/              rustdrive-crypto          segmented AEAD format, key wrapping (phase 1)
  adapters/
    postgres/          rustdrive-postgres        migrations, repositories, queue, outbox
    rustfs/            rustdrive-rustfs          S3-API BlobStore adapter (RustFS, MinIO, S3)
    auth-pyloros/      rustdrive-auth-pyloros    Pyloros discovery probe; token and ReBAC client later
  interfaces/
    http/              rustdrive-http            REST API (axum), /healthz, /readyz
  bin/rustdrive/       rustdrive                 the binary: serve, migrate, version
  blob-conformance/    rustdrive-blob-conformance  BlobStore conformance suite and in-memory store
  client/              rustdrive-client          API client shared by the CLI, TUI and tests
  cli/                 rustdrive-cli             command-line client (clap)
migrations/            SQL migrations embedded in the binary
scripts/               tooling (dependency-direction check)
docs/                  architecture, operations, blob store
openspec/              specs and changes
```

Dependencies point inward: `domain` and `application` never import an adapter or interface crate (`scripts/check_dependency_direction.py` enforces it).
