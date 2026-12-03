# Design

## Context

The repository is empty. The architecture is fixed in `docs/architecture.md`: hexagonal crates (D1), RustFS behind an S3 contract (D2), one binary with roles (D4), Pyloros for identity (D5), Postgres for queue and outbox (D6). Phase 0 builds only the skeleton those decisions need, so phase 1 can start on drive behavior on day one.

## Goals / Non-Goals

**Goals:**

- A workspace whose crate boundaries enforce the hexagonal dependency direction.
- A `rustdrive` binary that starts any subset of roles, with health, readiness, config, logs and migrations.
- A `BlobStore` port with one S3 adapter, proven against RustFS and MinIO by one conformance suite.
- A compose stack and a Pyloros setup script that give every developer and CI the same environment.

**Non-Goals:**

- Any drive, file or sharing behavior (phases 1–2).
- Encryption, KMS adapters beyond a reachability check (phase 1).
- Kubernetes manifests and multi-node concerns (phase 7).

## Decisions

### Crate layout and dependency direction (D1)

Crates follow `docs/architecture.md` → Workspace layout. Phase 0 creates `domain`, `application`, `adapters/postgres`, `adapters/rustfs`, `interfaces/http`, `bin/rustdrive` and empty `crypto`, `client`, `cli` crates so later phases add code, not structure. `domain` depends on nothing internal; `application` depends on `domain` only; adapters and interfaces depend on `application`. A `cargo deny`-style check (or a small `cargo metadata` script in CI) fails the build if an adapter is imported by `domain` or `application`.

Alternative considered: one crate with modules. Rejected: module privacy does not stop a use case from importing `sqlx` directly; crate boundaries do.

### Ports introduced now

| Port (in `application`) | Adapter (phase 0) | Notes |
| --- | --- | --- |
| `BlobStore` | `adapters/rustfs` (aws-sdk-s3) | Streams `Bytes`; typed errors `NotFound`, `RangeNotSatisfiable`, `Permission`, `Transport` |
| `HealthProbe` | one per adapter | Feeds `/readyz` |

`BlobStore` is async, object-safe and stream-based (`put_stream`, `get_stream`, `get_range`, `head`, `delete`, `list_prefix`, `multipart_*`, `copy`). Choosing aws-sdk-s3 over object_store: multipart part control and server-side copy are first-class, and the same SDK can target AWS S3 later. `object_store` stays a fallback if the SDK's footprint becomes a problem.

### Role runtime (D4)

`serve --role` parses into a `RoleSet`. Each role is a struct implementing `Role { fn name(); async fn run(ctx, shutdown) }`. Phase 0 implements only `api` (health, readiness, request ID, problem+json fallback) and `worker` (an idle loop with a shutdown hook). The other roles are registered as "unavailable in this build" so the CLI contract is stable from day one. All roles share one Tokio runtime and one shutdown token; a drain timer enforces the 30 s default.

### Configuration

`figment` (or `config`) layering: defaults → `rustdrive.toml` → `RUSTDRIVE_*` env with `__` as nesting separator. Secrets types wrap `secrecy::SecretString` so `Debug` never prints them. Validation runs per selected role before any listener binds.

### Migrations

`sqlx` migrations embedded in the binary. Phase 0 ships only `0001_init` (extensions `ltree`, `pgcrypto`, and the `schema_meta` table). `serve` compares applied vs embedded and refuses to start when behind, unless `--migrate-on-start`.

### Compose stack and Pyloros setup (D5)

`deploy/compose.yaml` pins every image by tag and digest. RustFS runs 4 nodes with erasure coding to match production topology; MinIO runs only in the conformance job. `deploy/pyloros/setup.sh` wraps the `cyberauth` CLI, checks for existing objects before creating them, and writes `deploy/.env.local` (git-ignored). Installing the ReBAC model is deliberately left to phase 2, where the model is specified.

### CI

GitHub Actions: `fmt`, `clippy -D warnings`, `test`, `migrate-check` (fresh Postgres service), `blob-conformance` (matrix: rustfs, minio), `openspec validate --all --strict`, and an image-pin lint over `deploy/compose.yaml`.

## Risks / Trade-offs

| Risk (register) | Mitigation in this change |
| --- | --- |
| RustFS maturity (phase 0–1) | Only the S3 API is used, behind `BlobStore`; conformance suite runs against RustFS and MinIO on every PR; images pinned by digest |
| Pyloros still under development (phase 2) | Phase 0 uses only documented client-registration and role endpoints through the `cyberauth` CLI; the script is idempotent, so a Pyloros upgrade can be re-applied safely |

Trade-offs:

- Registering future roles as "unavailable" adds a little code now but avoids a breaking CLI change in each later phase.
- A 4-node RustFS in compose costs developer RAM (about 1 GB) in exchange for catching erasure-coding behavior early. A single-node profile is offered for laptops, but CI always runs 4 nodes.

## Open Questions

None that change what gets built. The Pyloros image tag to pin is chosen when the compose file is written and recorded in `deploy/README.md`.
