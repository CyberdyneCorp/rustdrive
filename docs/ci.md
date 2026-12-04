# Continuous integration

Three GitHub Actions workflows gate the code. Every action is pinned by commit SHA, every image by tag and digest, and every job has a `timeout-minutes`.

## `ci.yml` (every pull request and push to `main`)

| Job | What it proves |
| --- | --- |
| `fmt` | `cargo fmt --all --check` |
| `clippy` | `cargo clippy --locked --workspace --all-targets -- -D warnings`, which includes the backend cognitive-complexity limit (below) |
| `complexity-gate` | `scripts/check_complexity_gate.py`: the complexity limits are configured and not loosened (below) |
| `test` | The whole workspace test suite against PostgreSQL, RustFS and a dev-mode Vault, after named steps for the KMS vault-transit leg, audit tamper detection and crypto-shredding |
| `smoke` | A real server runs the documented API examples (below) |
| `migrate-check` | A second `rustdrive migrate` applies nothing |
| `blob-conformance` | The `BlobStore` suite on RustFS and MinIO, including a 2 GiB object |
| `image-pins`, `dependency-direction`, `openspec` | Image digests in `deploy/compose.yaml`, the hexagonal dependency rules, `openspec validate --all --strict` |

`openapi.yml` checks the committed OpenAPI document, and `web.yml` runs the web app's type check, lint (with its complexity limit), unit tests, build and Playwright tests.

### Named test steps

Tests that need a service skip by returning early when it is not configured, which counts as a pass. So the `test` job first checks that PostgreSQL and Vault answer, then runs the tests the phase-1 exit gate names through `scripts/run_named_tests.sh <package> <test target> <name>...`, which fails unless every named test ran and passed:

| Step | Tests |
| --- | --- |
| KMS suite on vault-transit (task 3.1) | `rustdrive-kms` `suite`: every `vault_transit_*` case, against the Vault service (`RUSTDRIVE_TEST_VAULT_ADDR`, `RUSTDRIVE_TEST_VAULT_TOKEN`) |
| Audit tamper detection (task 14.2) | `rustdrive-postgres` `audit`: a row edited in the database, and a rehashed rewrite without its checkpoints, fail verification; `rustdrive-http` `admin_audit`: the verify endpoint reports the tampered sequence |
| Crypto-shredding (task 14.2) | `rustdrive-postgres` `key_rotation`: a shredded tenant's old content is unreadable and writes keep working; `rustdrive-http` `admin_keys` and `content`: a shredded blob answers 410 `content_destroyed`, and a tenant shred needs its confirmation |

Rename one of these tests and the step fails until the workflow names the new test.

### Smoke tests

`scripts/smoke/run.sh` builds nothing itself; the job builds `rustdrive` and the `test_issuer` example first. It then creates the bucket, starts the test issuer, migrates, serves `--role api,worker`, and runs:

- `scripts/smoke/files.sh`: the examples of [api/files.md](api/files.md) (simple upload, new version, tus upload, download, ranges, a resumed download), then 401, 416 and 409 answers.
- `scripts/smoke/changes.sh`: the resume example of [api/changes.md](api/changes.md), then 400 for a tampered cursor.

The scripts do not copy the documented commands: `scripts/smoke/lib.sh` extracts the fenced blocks between `<!-- smoke:NAME:begin -->` and `<!-- smoke:NAME:end -->`, runs them with `bash -euo pipefail` in a scratch directory, and compares what they print with the `NAME-output` block of the same document. Editing an example without updating its output fails the job.

There is no Pyloros in CI. The `test_issuer` example (`crates/bin/rustdrive/tests/support/issuer.rs`) serves a discovery document and a JWKS with an RS256 key generated at start, and writes a member token signed with it. The server verifies it like any Pyloros token; nothing in the product is bypassed.

Run them locally against any PostgreSQL and S3 store with the dev credentials:

```sh
cargo build -p rustdrive --bin rustdrive --example test_issuer
SMOKE_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive \
SMOKE_S3_ENDPOINT=http://127.0.0.1:29000 scripts/smoke/run.sh
```

`SMOKE_API_PORT`, `SMOKE_ISSUER_PORT` and `SMOKE_METRICS_PORT` move the listeners (defaults 18080, 18090, 18464). Against a server you started yourself, run `files.sh` or `changes.sh` directly with `RUSTDRIVE_URL` and `RUSTDRIVE_TOKEN`.

### Cognitive complexity

The project limits are 15 per function for the backend and 12 for the frontend (SonarSource cognitive complexity).

- Rust: the workspace lints turn on `clippy::cognitive_complexity`, every crate inherits them (`[lints] workspace = true`), and `clippy.toml` sets `cognitive-complexity-threshold = 15`. The `clippy` job's `-D warnings` fails any function above it. Clippy counts the expansion of `tracing` macros, so a few logging-heavy functions carry `#[allow(clippy::cognitive_complexity, reason = "...")]` with their real score in the reason.
- Web: `web/eslint.config.js` sets `sonarjs/cognitive-complexity` to an error at 12, enforced by `npm run lint`.
- `scripts/check_complexity_gate.py` keeps both in force: it fails if a threshold rises above its limit, a crate stops inheriting the workspace lints, or an exemption has no reason (Rust) or description (eslint).

## `nightly.yml` (daily, and on demand)

`resumable-upload` runs `crates/bin/rustdrive/tests/resumable_5gb.rs` (task 14.1) in release mode: two API nodes on one PostgreSQL and one RustFS; a 5 GiB upload starts through node 1 with the Rust client's tus support; node 1 is killed with SIGKILL while a chunk is streaming into it; node 2 reports the offset, waits out node 1's chunk lease (60 s; `409 conflict` until then) and finishes the upload; the download from node 2 must have the source's size and SHA-256. The content is generated from its position, so nothing is kept on disk but what RustFS stores.

The test is `#[ignore]`d in normal runs. Run it locally with a small size:

```sh
RUSTDRIVE_TEST_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive \
RUSTDRIVE_CONFORMANCE_ENDPOINT=http://127.0.0.1:29000 RUSTDRIVE_RESUMABLE_TEST_BYTES=31457280 \
cargo test -p rustdrive --test resumable_5gb -- --ignored --nocapture
```

A manual run (`workflow_dispatch`) takes the size in bytes as input.
