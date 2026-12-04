# Proposal

Roadmap phase: **0 · Foundations** (1–2 weeks). See [ROADMAP.md](../../../ROADMAP.md).

## Why

Every later phase needs the same base: a workspace that builds, one binary that can run any role, a blob store that is only reached through a stable S3 contract, and a local stack that brings up Postgres, RustFS, Pyloros, a KMS and ClamAV the same way every time. RustFS and Pyloros are both young. Pinning them behind ports and conformance tests now keeps that risk out of every later change.

## What Changes

- Create the Cargo workspace with the hexagonal layout from `docs/architecture.md` (domain, application, crypto, adapters, interfaces, bin, cli, client).
- Ship the `rustdrive` binary with `serve --role <list>`, `migrate` and `version`, layered configuration, structured logs, and `/healthz` + `/readyz` on every role.
- Define the `BlobStore` port and an S3 adapter. Run one conformance suite against RustFS and MinIO in CI.
- Add `deploy/compose.yaml` with pinned images: PostgreSQL, RustFS (4 nodes, erasure-coded), Pyloros, Vault (dev mode), Kubo and ClamAV.
- Add a reproducible Pyloros setup script (`cyberauth` CLI): protected resources, scopes, OIDC web client, device-flow client, service client and role catalog. Installing the ReBAC model waits for phase 2.
- Add CI: fmt, clippy, tests, migration check, conformance suite, `openspec validate --all --strict`.

## Non-goals

- No file, folder or drive behavior: that is phase 1.
- No ReBAC model install and no Pyloros contract tests: phase 2.
- No encryption: the `BlobStore` port moves opaque bytes. Encryption arrives with phase 1.
- No Helm chart or multi-node setup: phase 7.
- No web app scaffold. The SvelteKit app starts in phase 1 with its first screens.

## Capabilities

### New Capabilities

- `service-runtime`: the single binary, role selection, configuration, health and readiness, graceful shutdown, migrations.
- `blob-store`: the blob storage contract every adapter must meet (put, get, range get, head, delete, multipart, list by prefix) and its conformance suite.
- `dev-environment`: the reproducible local stack and the scripted Pyloros setup.

### Modified Capabilities

None. This is the first change.

## Impact

- New repository content: `Cargo.toml` workspace, `crates/*`, `migrations/`, `deploy/compose.yaml`, `deploy/pyloros/setup.sh`, `.github/workflows/ci.yml`.
- External dependencies pinned: RustFS, MinIO, PostgreSQL 17, Pyloros, Vault, Kubo, ClamAV images.
- Developers need Docker, Rust stable and the `cyberauth` CLI.
