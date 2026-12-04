# Tasks

## 1. Workspace skeleton

- [x] 1.1 Create the Cargo workspace with `domain`, `application`, `crypto`, `adapters/postgres`, `adapters/rustfs`, `interfaces/http`, `bin/rustdrive`, `client`, `cli` crates; verify `cargo build --workspace` succeeds
- [x] 1.2 Add the dependency-direction check (domain and application import no adapter or interface crate) to a CI script; verify it fails on a deliberate bad import and passes after reverting it
- [x] 1.3 Add `rust-toolchain.toml`, `rustfmt.toml`, workspace clippy lints and `.editorconfig`; verify `cargo fmt --check` and `cargo clippy --workspace -- -D warnings` pass
- [x] 1.4 Write `README.md` (what Rustdrive is, links to ROADMAP.md and docs/architecture.md, quick start placeholder); verify links resolve

## 2. Service runtime

- [x] 2.1 Implement layered configuration with secret wrapper types and per-role validation; verify unit tests cover env-over-file precedence and the missing-setting error that prints no secret
- [x] 2.2 Implement `serve --role` parsing, the `Role` trait, and "unavailable in this build" registration for s3, dav, mcp, sites, hooks; verify CLI tests for valid, unknown, empty and unavailable roles
- [x] 2.3 Implement the api role with `/healthz`, `/readyz` (per-dependency probes), `x-request-id` and a problem+json 404 fallback; verify integration tests for ready, database-down and no-secret-in-body
- [x] 2.4 Implement the idle worker role and shared shutdown with drain timeout; verify a test sends SIGTERM during a slow request, sees `/readyz` 503, and the request completes with exit status 0
- [x] 2.5 Implement JSON structured logging with request IDs and header redaction; verify a test asserts no `Authorization` value appears in captured logs at debug level
- [x] 2.6 Implement `migrate` with embedded migrations (`0001_init`) and the schema-behind check in `serve`; verify tests for idempotent migrate and refusal to start when behind
- [x] 2.7 Document configuration keys, roles and commands in `docs/operations.md`; verify every key in the config struct appears in the doc (a test compares the two lists)

## 3. Blob store

- [x] 3.1 Define the `BlobStore` port, typed errors and `HealthProbe` in `application`; verify it compiles with a mock implementation used in a unit test
- [x] 3.2 Implement the S3 adapter (put/get streaming, range, head, delete, list prefix, multipart, server-side copy, HTTPS enforcement); verify unit tests with a mocked S3 client for error mapping
- [x] 3.3 Write the conformance suite covering every `blob-store` requirement, including the 2 GiB bounded-memory multipart test; verify it passes locally against RustFS and MinIO
- [x] 3.4 Document the BlobStore contract and how to run conformance against a new backend in `docs/blob-store.md`; verify the documented command runs as written

## 4. Development environment

- [x] 4.1 Write `deploy/compose.yaml` with pinned PostgreSQL, 4-node RustFS, Pyloros, Vault dev, Kubo and ClamAV, plus a single-node RustFS profile; verify all services report healthy within 5 minutes from a clean Docker state
- [x] 4.2 Add the image-pin lint; verify it fails on a `latest` tag and passes on the committed file
- [x] 4.3 Write the idempotent `deploy/pyloros/setup.sh` (resources, scopes, three clients, role catalog, env file output); verify a script test runs it twice against the compose Pyloros and the second run reports no changes and keeps the secret
- [x] 4.4 Seed the dev tenant with admin, member and guest users and a login helper; verify the helper returns a token with the right audience and role claim for each user
- [ ] 4.5 Document start, stop, reset and login steps in `deploy/README.md`, including the pinned image versions; verify a fresh clone following the doc reaches `/readyz` 200

## 5. Continuous integration

- [ ] 5.1 Add `.github/workflows/ci.yml` with fmt, clippy, test, migrate-check, blob-conformance (rustfs, minio matrix), image-pin lint, dependency-direction check and `openspec validate --all --strict`; verify a pull request runs every job green
- [ ] 5.2 Verify the gate blocks bad input: a branch with a clippy warning and a branch with a scenario-less requirement each fail CI on the right step

## 6. Exit gate

- [ ] 6.1 On a clean runner, bring up the compose stack, run setup and `rustdrive serve --role api,worker`; verify every service is healthy and `/readyz` returns 200
- [ ] 6.2 Verify the blob-store conformance suite passes on both RustFS and MinIO in CI on the main branch

## Workflow follow-up

- Archive `phase-0-foundations` once the exit gate passes on main.
