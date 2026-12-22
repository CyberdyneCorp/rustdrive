# Continuous integration

These GitHub Actions workflows gate the code. Every action is pinned by commit SHA, every image by tag and digest, and every job has a `timeout-minutes`.

## `ci.yml` (every pull request and push to `main`)

| Job | What it proves |
| --- | --- |
| `fmt` | `cargo fmt --all --check` |
| `clippy` | `cargo clippy --locked --workspace --all-targets -- -D warnings`, which includes the backend cognitive-complexity limit (below) |
| `complexity-gate` | `scripts/check_complexity_gate.py`: the complexity limits are configured and not loosened (below) |
| `test` | The whole workspace test suite against PostgreSQL, RustFS and a dev-mode Vault, after named steps for the KMS vault-transit leg, audit tamper detection (component level) and crypto-shredding |
| `test-rebac-authz` | The application, API and client suites again with `RUSTDRIVE_TEST_AUTHZ=rebac`: `RebacAuthz` decides over the in-memory ReBAC graph that mirrors the fake database ([authz.md](authz.md#phase-2-pyloros-rebac)). It has no database, so it skips the PostgreSQL tenant-isolation sweep (`test` runs it) |
| `smoke` | A real server runs the documented API examples (below) |
| `migrate-check` | A second `rustdrive migrate` applies nothing |
| `blob-conformance` | The `BlobStore` suite on RustFS and MinIO, including a 2 GiB object |
| `clamav` | The clamd adapter against a real clamd (`scripts/start_test_clamd.sh`, an EICAR-only signature database, no `freshclam`): EICAR is flagged whole and split over frames, a clean multi-MiB stream passes, a stream over clamd's `StreamMaxLength` is refused, a file over its `MaxFileSize` is unscannable (`AlertExceedsMax`) rather than clean |
| `image-pins`, `dependency-direction`, `openspec` | Image digests in `deploy/compose.yaml`, the hexagonal dependency rules with the plaintext, version-accounting and deletion-path checks, `openspec validate --all --strict` |

`advisories.yml` fails when a locked crate has a known security advisory (`scripts/check_advisories.py`, from osv.dev): every day on `main`, and on a pull request that changes a `Cargo.lock`. Update the crate, or record in the script why the advisory does not concern Rustdrive. `openapi.yml` checks the committed OpenAPI document, `fuzz.yml` fuzzes the search filter parser, the hook host calls and the check of a model's answer (below), and `web.yml` runs the web app's type check, lint (with its complexity limit), unit tests, build and Playwright tests. `tui.yml` release-builds `rustdrive` once (the `tui` subcommand is in every build, tui-console K20), checks that `rustdrive --help` lists `tui`, lints the binary with clippy, runs its `tui_command` test and the TUI's release-mode frame-budget test, and runs the end-to-end smoke test against a served node ([tui.md](tui.md#testing)). `pyloros.yml` checks the ReBAC model offline and, when the `PYLOROS_READ_TOKEN` secret exists, runs the model contract test and the setup script test against the pinned Pyloros image ([pyloros.md](pyloros.md#ci)). `cli.yml` gates the phase-4b CLI and MCP server (below). `hooks.yml` builds every WebAssembly hook component (`examples/hooks/*/` and the runtime's test fixtures) for `wasm32-wasip2` with pinned `wasm-tools` and `wit-bindgen`, runs the hook runtime and client suites with `RUSTDRIVE_HOOK_FIXTURES` set so a missing component fails, and lints (fmt, clippy) and runs the examples harness ([hooks.md](hooks.md#the-examples)). `thumbnails.yml` gates the thumbnail decoder (below). The advisory check covers its lock file too: it reads every `Cargo.lock` in the repository.

### Named test steps

Tests that need a service return early when its environment variable is unset, and an early return counts as a pass; a service that is configured but unreachable makes them panic instead. So the `test` job first checks that PostgreSQL and Vault answer, then runs the tests the phase-1 exit gate names through `scripts/run_named_tests.sh [--require VAR]... <package> <test target> <name>...`. It fails if a `--require`d variable is empty, if a test prints a line starting with `skipping`, or unless every named test ran and passed:

| Step | Tests |
| --- | --- |
| KMS suite on vault-transit (task 3.1) | `rustdrive-kms` `suite`: every `vault_transit_*` case, against the Vault service (`RUSTDRIVE_TEST_VAULT_ADDR`, `RUSTDRIVE_TEST_VAULT_TOKEN`) |
| Audit tamper detection, component level (task 14.2) | `rustdrive-postgres` `audit`: a row edited in the database, and a rehashed rewrite without its checkpoints, fail verification; `rustdrive-http` `admin_audit`: the verify endpoint reports the tampered sequence |
| Crypto-shredding (task 14.2) | `rustdrive-postgres` `key_rotation`: a shredded tenant's old content is unreadable and writes keep working; `rustdrive-http` `admin_keys` and `content`: a shredded blob answers 410 `content_destroyed`, and a tenant shred needs its confirmation |
| Event bus and cross-node decision cache invalidation (task 2.5) | `rustdrive-postgres` `event_bus`: wake-ups reach every node, a commit publishes its highest `seq`, a dropped listener resyncs, the invalidation query names each changed tenant, the watermark wait is bounded; `rustdrive` `decision_cache`: two nodes in one process over the in-memory graph deny a revocation at once on the writing node and within 2 s on the other, also across a reconnect and with a writer left open, and keep other tenants cached |
| Listing latency budget (task 3.7) | `rustdrive` `listing_perf`: a folder of 1,000 children, listed 100 per page over PostgreSQL and `RebacAuthz` with an instant graph, answers each page in under 150 ms at p99, for its owner and for a caller whose pages are filtered ([authz.md](authz.md#listings)) |
| Search latency budget (phase-3 task 6.6) | `rustdrive` `search_perf` at its default size, 100,000 nodes (the workspace `cargo test` run below runs it again at that size): a tenant seeded with set-based SQL (folders, files, `legal.contract` documents, the `finance` label) is searched over PostgreSQL (`PgSearchIndex`) and `RebacAuthz` with an instant graph, six queries six times each (the first cold), by the drive owner and by a caller whose scope is 20 shared folders; the first page (50 results) answers under 500 ms at p95 for both. The 1,000,000-node size of the spec runs nightly (seeding it takes one to two minutes), and a 10,000-node run on live Pyloros in `pyloros.yml` |
| Metadata survives new versions (phase-3 task 8.1) | `rustdrive` `metadata_versions`, after RustFS starts: a real `serve` node on PostgreSQL and RustFS; a file with a schema-backed and a free-form metadata document, a label and an annotation on version 1 gets versions 2 and 3 and then a restore of version 1, and after each step the `labels` and `metadata` expansions, each metadata document (ETag and schema version included) and the annotations read back unchanged, the annotation still on version 1 |
| Retention exit gate (retention tasks 6.2, 6.3) | `rustdrive-postgres` `deletion_paths`: every registered deletion path against held content, and `retention_upgrade`: data of the previous release is purged and deleted as before once migrated; `rustdrive`, after RustFS starts: `retention_gate` serves an `api,worker,s3,dav` node where a held file survives every deletion over REST, S3 and WebDAV and by the worker, and `retention_restore` follows the [runbook](ops/sharding/backups.md#legal-holds-after-a-restore) from a backup older than the holds. The deletion-path script runs in `dependency-direction`, the online move in `online-move.yml` |

Rename one of these tests and the step fails until the workflow names the new test.

The audit step is component level: its tests drive `AuditWriter` and the verifier (or the fake audit log) directly, and prove that tampering is detected. A worker node runs the chain writer as the `audit.writer` singleton (`wiring::audit::WriterTask` under the PostgreSQL `SingletonLock`, held between ticks like every singleton). `rustdrive` `credits_grant` covers it end to end: a `serve --role api,worker` node chains a `credits.granted` event into `audit_log`, and `metrics_contract` checks that exactly one of two worker processes reports `rustdrive_singleton_held{task="audit.writer"}` as 1.

`rustdrive` `metrics_contract` (phase-7 task 3.4) runs in the workspace `cargo test`: it scrapes `api,worker` nodes for every contract name of their roles, and checks that a 4 MiB API download raises `rustdrive_download_bytes_total{interface="api"}` by at least 4 MiB. The spec's 1 GB download is the ignored test `a_one_gib_download_raises_the_api_series_by_one_gib` (`cargo test -p rustdrive --test metrics_contract -- --ignored a_one_gib`). No workflow runs it yet; the phase-7 exit gate (W3-GATE) adds it to a scheduled run.

Singleton failover and audit fork safety (phase-7 tasks 1.1 and 1.2) run in the workspace `cargo test`, which sets `RUSTDRIVE_REQUIRE_DATABASE`, so they fail rather than skip without the database. `rustdrive-postgres` `singleton_failover` takes real time, about 65 s. A standby takes a 15-minute task within one 10 s poll of the holder's release or of `pg_terminate_backend`. The lock session shows its TCP keepalives and its 20 s `tcp_user_timeout` in `pg_settings` (on a server without `TCP_USER_TIMEOUT`, such as a macOS Postgres, the user timeout reads 0). A holder whose connection is blackholed is cut off after about 20 s and taken over within 30 s, both when the connection is idle (the keepalives end it) and when a notification to the holder is in flight. In the second case Linux sends no keepalive probes and would retransmit for about 15 minutes, so only the user timeout ends the session.

The blackhole tests need Docker as well as `RUSTDRIVE_TEST_DATABASE_URL`. Each one starts a throwaway Postgres container (the image pinned in `deploy/compose.yaml`, read at test time) and a relay container, both named `rustdrive-p7-blackhole-*`, then disconnects the relay from their network. A relay inside the test process would not work, because its kernel would keep answering the keepalive probes. Without Docker the tests print a `skipping` line, unless `RUSTDRIVE_TEST_REQUIRE_DOCKER` is set, or `RUSTDRIVE_REQUIRE_DATABASE` is set on GitHub Actions: in those cases they fail. `audit_two_writers` runs two `AuditWriter`s with independent locks over 1,000 audited events. Its only errors are `conflict`, no event is lost, and both chains verify. It fails after 120 s instead of hanging, and drops its database even when it fails.

The named tests also run again in the full `cargo test --workspace`, and the package-scoped builds can compile shared dependencies with different features than the workspace build. That costs a few minutes of CI time and is accepted, so each exit-gate check stays a separate, visible step.

### Smoke tests

`scripts/smoke/run.sh` builds nothing itself; the job builds `rustdrive` and the `test_issuer` example first. It then creates the bucket, starts the test issuer, migrates, serves `--role api,worker`, and runs:

- `scripts/smoke/files.sh`: the examples of [api/files.md](api/files.md) (simple upload, new version, tus upload, download, ranges, a resumed download), then 401 and 416 answers, `If-Range` with a stale validator sending the whole file (200), and 409 for a duplicate name.
- `scripts/smoke/changes.sh`: the resume example of [api/changes.md](api/changes.md), then 400 for a tampered cursor.
- `scripts/smoke/requests.sh`: the example of [api/file-requests.md](api/file-requests.md) (create, open, anonymous upload, a disguised executable refused with 415, the scanned file appearing, the token refused as a bearer token, 410 after closing), then an EICAR upload that never appears while a clean one sent after it does, 404 for an unknown token, and 400 without an uploader name. The server runs the fake scanner (`virus_scan.backend = "fake"`), which flags only the EICAR test string.
- `scripts/smoke/metadata.sh`: the example of [api/metadata.md](api/metadata.md) (write, merge patch with `If-Match`, 412 for the stale `ETag`, 403 for a hook namespace, 413 for a 70 KiB document, the `metadata.updated` keys in the change feed, delete), then 401 without a token, 400 for a three-segment namespace and for an array document, 404 for `system.labels` and an unknown node, 403 for writing `system.labels`, and 412 for `If-Match: *` on a missing document.
- `scripts/smoke/metadata-schemas.sh`: the examples of [api/metadata-schemas.md](api/metadata-schemas.md) (register, a member refused with 403, a remote `$ref` refused with 422, version 2, reads by version; then, in the same shell, a valid document recording version 2 and an invalid one refused at `/status`), then 404 for an unknown namespace and 400 for a malformed one.
- `scripts/smoke/labels.sh`: the example of [api/labels.md](api/labels.md) (create, a duplicate name, attach, the `system.labels` change, an admin recolor and delete detaching the label), then 404 for an unknown label, 400 for a malformed ID, and 403 for a member deleting a label.
- `scripts/smoke/annotations.sh`: the example of [api/annotations.md](api/annotations.md) (annotate, 422 for a reversed range, the annotation kept across a new version, resolve, reopen with a new body, delete, the `annotation.*` events without bodies), then 400 for an annotation on a folder and 404 for an unknown file.
- `scripts/smoke/search.sh`: the example of [api/search.md](api/search.md) (a name search newest first, a page with a `nextPageToken`, metadata and label terms with the `labels` expansion, the `metadata` expansion, a syntax error's offset), then 401 without a token, 400 without `parentId` or `q`, for `trashed` with `q`, for an operator a field does not take, and for a forged page token.
- `scripts/smoke/comments.sh`: the example of [api/comments.md](api/comments.md) (a thread, a reply to a reply joining the root, a mention, 422 `invalid_mention` for a user who cannot read the file, resolve, a deleted root kept for its replies, the `comment.*` changes), then 400 for a comment on a folder and 404 for an unknown comment.

The scripts do not copy the documented commands: `scripts/smoke/lib.sh` extracts the fenced blocks between `<!-- smoke:NAME:begin -->` and `<!-- smoke:NAME:end -->`, runs them with `bash -euo pipefail` in a scratch directory, and compares what they print with the `NAME-output` block of the same document. Editing an example without updating its output fails the job.

There is no Pyloros in CI. The `test_issuer` example (`crates/bin/rustdrive/tests/support/issuer.rs`) serves a discovery document and a JWKS with an RS256 key generated at start, and writes a member token and an admin token of one organization (the admin one exported as `RUSTDRIVE_ADMIN_TOKEN`) signed with it. The server verifies it like any Pyloros token; nothing in the product is bypassed.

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
- `scripts/check_complexity_gate.py` keeps both in force: it fails if a threshold rises above its limit, a crate stops inheriting the workspace lints, any setting of the eslint rule (including a later block or per-file override) is not `['error', n]` with `n <= 12`, or an exemption has no reason (a Rust `allow` or `expect`, also inside `cfg_attr`) or description (eslint). Its unit tests (`python3 -m unittest discover -s scripts`) run in the same job.

## `compat.yml` (every pull request and push to `main`)

Third-party clients against a real `serve --role api,worker,s3,dav` node on PostgreSQL and RustFS (phase-4a tasks 2.9 and 3.5). `tests/s3/serve.sh` starts it like the smoke job, with the `test_issuer` example in place of Pyloros, so no secret is needed: the issuer also answers the client-credentials token request and the role read (`GET /api/v1/users/{id}/roles`) that access-key authentication makes, with the organization role of each token it wrote.

| Job | What it proves |
| --- | --- |
| `s3` | `tests/s3/run.sh`: the curated ceph/s3-tests subset (`tests/s3/s3-tests.txt`; every other test is in `tests/s3/EXCLUDED.md` with its reason), then aws-cli, rclone and mc (`tests/s3/clients/`): recursive upload with multipart, listing, ranged and whole downloads compared with the source, sync or mirror, move and delete, in the member's personal drive |
| `webdav` | `tests/webdav/run.sh`: litmus `basic`, `copymove`, `props` and `locks`, none failed or skipped ([tests/webdav/README.md](../tests/webdav/README.md)) |

ceph/s3-tests is pinned by commit; its Python dependencies (and aws-cli) are listed in `tests/s3/requirements.in` and locked, every transitive dependency included, with hashes in `tests/s3/requirements.txt`, which the job installs with `pip install --require-hashes` (the file's header has the `uv pip compile` command that regenerates it); rclone and mc are release binaries checked against a SHA-256, and litmus is built from a release tarball checked the same way. ceph/s3-tests creates and deletes buckets, which are drives and aliases here: the pytest plugin `tests/s3/s3tests_rustdrive.py` backs CreateBucket and DeleteBucket with a folder and a bucket alias made through the REST API; it refuses a CreateBucket asking for an ACL other than `private` with 501, as the endpoint refuses such an object write, so a test needing a public bucket fails instead of passing on a private one. `tests/s3/s3-tests.sh` reads the JUnit report and fails unless every listed test ran and passed: pytest alone would pass a skipped test. Run both locally as the scripts' headers describe.

## `nightly.yml` (daily, and on demand)

`resumable-upload` runs `crates/bin/rustdrive/tests/resumable_5gb.rs` (task 14.1) in release mode: two API nodes on one PostgreSQL and one RustFS; a 5 GiB upload starts through node 1 with the Rust client's tus support; node 1 is killed with SIGKILL while a chunk is streaming into it; node 2 reports the offset, waits out node 1's chunk lease (60 s; `409 conflict` until then) and finishes the upload; the download from node 2 must have the source's size and SHA-256. The content is generated from its position, so nothing is kept on disk but what RustFS stores.

The test is `#[ignore]`d in normal runs. Run it locally with a small size:

```sh
RUSTDRIVE_TEST_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive \
RUSTDRIVE_CONFORMANCE_ENDPOINT=http://127.0.0.1:29000 RUSTDRIVE_RESUMABLE_TEST_BYTES=31457280 \
cargo test -p rustdrive --test resumable_5gb -- --ignored --nocapture
```

It takes about a minute and a half at that size, mostly waiting for the killed node's 60 s chunk lease to lapse. A manual run (`workflow_dispatch`) takes the size in bytes as input.

RustFS stores its data on the runner's temp disk (`/mnt`), since the staged parts and the committed copy take two to three times the upload size.

`search-perf` runs `crates/bin/rustdrive/tests/search_perf.rs` (phase-3 task 6.6) at the spec's size, 1,000,000 nodes: the first search page must answer under 500 ms at p95 for a broad and a narrow caller (`RUSTDRIVE_SEARCH_PERF_NODES=1000000`). Without that variable the test seeds 100,000 nodes, the size the per-pull-request `test` job runs, so a plain `cargo test` never seeds a million. With the Pyloros test variables (`tests/pyloros/authz_matrix.py` sets them, and `pyloros.yml` runs it) the checks go to a live Pyloros instead of the instant graph, on 10,000 nodes by default since the run writes one `parent` relationship per node; on a local Pyloros v0.1.0 the cold first pages take 25-60 ms for the broad caller and 10-35 ms for the narrow one, warm pages about 10 ms. Pyloros evaluates the items of a bulk check one after another, and an owner's item can cost 2-9 ms on a CI runner, so the broad caller's cold pages are the ones to watch ([docs/pyloros.md](pyloros.md#how-long-a-bulk-check-takes)). Cold runs count toward the p95, and nothing is retried while measuring. Before measuring, the Pyloros run waits (at most 30 s, else it fails as Pyloros unavailable) until a check on an object with no relationship, sent to the graph without the decision cache, is decided within 200 ms, so the burst of relationship writes has settled; `pyloros.yml` passes `--nocapture`, so every run logs the per-query cold and warm timings. Locally (it drops its database at the end; `RUSTDRIVE_SEARCH_PERF_KEEP=1` keeps it for `EXPLAIN`):

```sh
RUSTDRIVE_TEST_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive \
cargo test -p rustdrive --test search_perf -- --nocapture
```

`quotas` runs the storage-quota gate at its full size and the quota load check. `crates/bin/rustdrive/tests/quotas_gate.rs` uploads 5 GiB into 6 GiB free ([`quotas.yml`](#quotasyml-pull-requests-touching-quotas-and-pushes-to-main) runs the same test with a smaller upload). `loadtest/local/quota-overhead.sh` then has k6 keep 200 uploads in flight into one organization, five times with a plan table and five times without, and fails when the median p95 with quotas is more than 10 % higher ([reference runs](ops/reference-runs/README.md#quota-overhead)). Its reports are the `quota-overhead` artifact.

When a scheduled run fails, the `report-failure` job opens an issue titled "Nightly: a check failed", or comments on it while it is open (or on one still open under the earlier title "Nightly: resumable upload test failed"), so a regression does not depend on who last edited the cron. GitHub disables scheduled workflows after 60 days without repository activity; re-enable `nightly.yml` from the Actions tab if the repository goes quiet.

## `fuzz.yml` (pull requests touching the parser, daily, and on demand)

`parse-filter` runs the `cargo fuzz` target `fuzz/fuzz_targets/parse_filter.rs` for ten minutes (task 6.2, decision C11): on pull requests that change `crates/domain/src/search/**`, `fuzz/**` or the workflow, and every night. On arbitrary UTF-8 input the filter-language parser must not panic, every error offset must lie within the query (or just past its end), and every accepted query must print to a form that parses back to the same AST. libFuzzer starts from the seeds in `fuzz/seeds/parse_filter`; a crashing input is uploaded as the `fuzz-artifacts` artifact, and a failed scheduled run opens or updates the issue "Fuzz: filter parser crashed".

`model-answer` runs `fuzz/fuzz_targets/model_answer.rs` for ten minutes on pull requests that change `crates/domain/src/model_answer.rs`, `fuzz/**` or the workflow, and every night: whatever a language model answers, the check must not panic, and what it accepts has bounded lengths, no control, bidirectional or invisible characters, only labels of the catalog, and passes the check again unchanged. Its seeds are `fuzz/seeds/model_answer`.

`fuzz/` is its own Cargo workspace, outside the main one, because `cargo fuzz` needs a nightly toolchain (pinned in the workflow) and libFuzzer. Run it locally with:

```sh
cargo install cargo-fuzz --version 0.13.2 --locked
mkdir -p fuzz/corpus/parse_filter  # libFuzzer needs its output corpus to exist
cargo +nightly fuzz run parse_filter fuzz/corpus/parse_filter fuzz/seeds/parse_filter -- -max_total_time=600
```

The domain crate's tests run a property test of the same round trip on random ASTs (`cargo test -p rustdrive-domain search::parser`).

## `cli.yml` (every pull request and push to `main`)

Phase 4b's workflow (decisions C14, C15 of `openspec/changes/archive/2026-12-09-phase-4b-mcp-cli`). Its four jobs, `termite-free`, `styling-budget`, `cli-e2e` and `mcp`, are meant to be required status checks of `main`: the phase-4b exit gate asks a repository admin to add them to the branch protection, which is a repository setting, not a file.

| Job | What it proves |
| --- | --- |
| `termite-free` | `cargo tree -p <crate> -e normal,build --target all` lists no `termite*` package for each of `rustdrive-domain`, `-application`, `-api-types`, `-crypto`, `-client` and every crate under `crates/adapters` and `crates/interfaces`, read from `cargo metadata` (visual-refresh V5; decision D10, which kept the CLI itself Termite-free, was reversed). A core crate missing from the workspace fails the step instead of dropping out of it. The step first checks its matcher on a sample line of the pinned Termite release. Adding `rustdrive-cli` to the list makes it fail, naming `termite-tui` and `termite-render` |
| `styling-budget` | In a release build, styling a 200-entry listing (`ls` and `ls -l`) takes under 50 ms (visual-refresh V4): `cargo test --release -p rustdrive-cli --lib -- --ignored --exact commands::ls::tests::styling_a_200_entry_listing_takes_under_50_ms`. The step fails unless exactly that test ran and passed. The debug runs only check that it finishes within a second |
| `cli-e2e` | The CLI's end-to-end suite against a served `api,worker` node started like the smoke job (test issuer, RustFS, PostgreSQL). The tests read `RUSTDRIVE_TEST_SERVER`, `RUSTDRIVE_TEST_ISSUER`, `RUSTDRIVE_TEST_TOKEN` and `RUSTDRIVE_TEST_ADMIN_TOKEN` (a member and an admin of one fresh organization); without `RUSTDRIVE_TEST_SERVER` they serve the API router over the in-memory fakes instead. Named steps (below) run the exit gate's tests first, then `cargo test -p rustdrive-cli --tests` runs the whole suite, and once more on the fakes with `RUSTDRIVE_TEST_AUTHZ=rebac`; these two full runs skip the 2 GiB resume test its named step already ran |
| `mcp` | `cargo test -p rustdrive-mcp --tests`: rmcp's client against the in-process MCP router on fakes, also with `RUSTDRIVE_TEST_AUTHZ=rebac`; then the named steps below against a served node: its authentication, and one call of each tool kind through the real adapters (the tool suites themselves seed state through the fakes, so they run in process only) |

Like the `test` job's, the named steps go through `scripts/run_named_tests.sh`; each fails if a variable it `--require`s is empty (here the served node's `RUSTDRIVE_TEST_SERVER`, `RUSTDRIVE_TEST_TOKEN` and `RUSTDRIVE_TEST_ADMIN_TOKEN`), or unless every named test ran and passed. A `::served` test is the served-node variant of a scenario the sharing harness also runs on fakes.

| Step (job) | Tests |
| --- | --- |
| Sign-in, whoami, sign-out and exit 3 (task 3.1, `cli-e2e`) | `e2e_auth`: login by a scripted device approval then `whoami` and `logout`, a denied or expired code storing nothing, commands without a session exiting 3 |
| A 2 GiB upload resumed, mv and rm denied with exit 4 (task 3.2) | `e2e_files`: a sparse 2 GiB upload interrupted and resumed from the server's offset, `mv` of a read-only file and a permanent delete without manage access exiting 4, `rm --permanent` needing a confirmation |
| Share, link with expiry, file request, exit 4 without share rights (task 3.3) | `e2e_sharing`: `share_user`, `link_create`, `request_create` and `no_share_rights`, each `::served` |
| Metadata round trip (task 3.4) | `e2e_meta`: a document from stdin, an argument and a file, patched and removed |
| Change feed (task 3.5) | `e2e_changes`: `follow_restart::served` (no gap, no duplicate across a restart), an expired cursor exiting 5 until `--resync`, `--follow --resync` continuing after one |
| Sync (task 3.6) | `e2e_sync`: a dry run changes nothing and a second run uploads nothing |
| Audit verify (task 3.7) | `e2e_audit`: `intact::served`, `non_admin::served` (exit 4) and the tampered chain exiting 6 naming the first bad sequence |
| Documented examples (task 3.8) | `e2e_docs`: every example of [cli.md](cli.md) runs with its documented exit code and `--json` shape, every command has one, and the exit-code table is the CLI's |
| The mcp role served by a node (tasks 2.1, 4.1, `mcp`) | `rustdrive` `mcp_role`, after RustFS starts: a real `serve --role api,mcp` process on PostgreSQL with the test issuer answers 401 with the metadata URL, refuses an API-audience token and lists the tools for a `rustdrive-mcp` token |
| The MCP tools on a served node (task 4.1, `mcp`) | `rustdrive` `mcp_tools_served`: on such a node, `upload_file` and `set_metadata` write; `list_folder`, `read_file`, `get_metadata`, `search_files` and the `rustdrive://file/{id}` resource read it back; a read-only token is refused `upload_file` with `insufficient_scope` and nothing is written; another member gets `not_found` and an empty search |

The manual check of [mcp.md](mcp.md) (an MCP Inspector against the dev stack's Pyloros) is not automated; `pyloros.yml` covers Pyloros' side of the MCP flow when its secret exists.

## `ssrf.yml` (every pull request and push to `main`)

The SSRF suite (phase 5, tasks 2.1 and 3.7): `cargo test --workspace ssrf_`, with `egress.allow_private_targets` and `egress.allow_http` explicitly `false`. It fails if fewer of the egress guard's own `ssrf_*` tests ran than the workflow expects. A crate adds tests to the suite by naming them `ssrf_*`. The rules and the tests are described in [security/egress.md](security/egress.md#tests).

## `events.yml` (every pull request and push to `main`)

Phase 5's exit gate on served nodes (tasks 1.5 and 7.1), without Pyloros or any secret: Rustdrive runs on the runner against a PostgreSQL service and RustFS, and the `test_issuer` example signs the tokens and answers the role read, as in `compat.yml`. The scripts live in `tests/events/` and run the same way locally (each documents its variables):

| Step | What it proves |
| --- | --- |
| `tests/events/two-nodes.sh` | Two `serve --role api` processes on one database: `sse_probe.py` streams `GET /v1/changes/watch` from node A while uploads and renames are committed on node B, five rounds of each, and every change arrives within 2 s (the stream's fallback poll is 5 s, so this is node B's `NOTIFY` waking node A). With three more streams open, each node holds exactly one `LISTEN` backend, counted in `pg_stat_activity` by the node's `application_name` |
| `tests/events/gate.sh` | `serve --role hooks` as its own process with nothing but its `hooks.*` settings, and an `api,worker,s3,dav` node calling it. The `reject-executables` example is uploaded, tested and bound: an ELF file is rejected with the hook's reason through REST (422 `hook_rejected`), S3 `PutObject` with aws-cli (`AccessDenied`) and WebDAV `PUT` (403, the reason as the body), a text file passes through each, the drive holds only the three text files, and the run history shows three rejections and three acceptances. With a change stream open, the node holds exactly one `LISTEN` backend. A webhook then delivers a `file.created` to `tests/events/receiver.py`, which verifies it with the receiver example of [api/webhooks.md](api/webhooks.md#verifying-a-delivery) and answers 204; the delivery log shows it `succeeded`. This node alone turns the egress development overrides on, for the local receiver |

aws-cli comes from `tests/s3/requirements.txt` (pinned with every dependency by hash) and, like the hook component, is built in `.compat/`, outside the `target/` the Rust cache restores.

## `quotas.yml` (pull requests touching quotas, and pushes to `main`)

The exit gate of storage quotas (change `quotas-usage-metering`, task 7.3) on the compose stack's PostgreSQL and RustFS, without Pyloros or any secret. `crates/bin/rustdrive/tests/quotas_gate.rs` (ignored in normal runs) serves an `api,worker` node whose plan table gives `pro` six fifths of the upload's size; the test issuer answers the entitlement listing. It proves that:

- the plan granted to the organization applies;
- the large upload is accepted and reserved, a second one is refused at creation with 507, and the first one finishes;
- the 80 % crossing delivers one signed `quota.warning` to an admin's webhook;
- of two 5 GiB uploads declared into 6 GiB free (no content is sent), the second is refused;
- while the issuer is down, the plan and its limit stay and uploads that fit go on;
- the worker's reconcile corrects drift injected into the counter.

A 5 GiB upload is too slow for every pull request, so here the upload is 320 MiB into 384 MiB free, in the gate's proportions; `nightly.yml` uploads the 5 GiB. The gate's other parts have their own jobs: the race near the limit and the counter sweep in `ci.yml`, the WebDAV and S3 refusals in `compat.yml`, the moves of a tenant with usage in `online-move.yml` and the entitlement contract in `pyloros.yml`.

```sh
RUSTDRIVE_TEST_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive \
RUSTDRIVE_CONFORMANCE_ENDPOINT=http://127.0.0.1:29000 RUSTDRIVE_QUOTAS_GATE_BYTES=104857600 \
cargo test -p rustdrive --test quotas_gate -- --ignored --nocapture
```

## `gc.yml` (every pull request and push to `main`)

Blob GC (phase 7, tasks 2.1, 2.3, 2.6 and the mechanics of 2.2). The `blob.gc` and `blob.reconcile` singletons are not wired into `serve` yet, so the job runs their component tests by name (`scripts/run_named_tests.sh`) in the `blob_gc` suites of `rustdrive-postgres` and `rustdrive-rustfs`, against a PostgreSQL service and RustFS:

| Step | What it proves |
| --- | --- |
| Marking, back-fill, constraints, migration order | The trigger of migration 1000 marks a blob when its count drops to zero (keeping an earlier mark), unmarks it and stamps `gc_revived_at` on a dedup hit, and refuses a new reference to a `collecting` blob with `conflict`; existing zero rows are marked by the back-fill; the DEK rule per state holds and only active rows hold object keys; a lower-numbered migration merged after 1000 still applies, and a second run applies nothing |
| Sweep | Blobs are kept within the grace period and collected after it, shredded ones too; an object that an active blob of the same content names stays while the collected row goes; a dry run lists blobs and bytes and changes nothing |
| Races, two connections | A sweep running between an upload's copy and its object-key lock is repaired by the recopy under the lock; a sweep after the upload's lock waits and keeps the object; an upload waiting on the sweep's lock copies again after the delete; a dedup hit and a claim never both win |
| Reconciliation | Over PostgreSQL rows: orphans are recorded and deleted only after the grace period, a staging object an `uploads` row names is never deleted, a missing object is reported and its row kept, and a dry run deletes nothing |
| RustFS | `rustdrive-rustfs`'s `blob_gc` (rows in the in-memory fakes): the sweep deletes a collected blob's object in the bucket, and reconciliation walks the tenant's prefixes in pages of two in the backend's listing order, reports the missing object across page boundaries, deletes both orphans after the grace period and keeps every named object |

The fake-backed tests in `rustdrive-application` (`content::gc`: every order of a sweep and an upload of the same content, and the recopy in each new-blob path) run last, and in `ci.yml`'s workspace test too.

## `decentral.yml` (every pull request and push to `main`)

Phase 6's real-node tests (decision C21), without any secret. Every test named `ipfs_kubo_*` runs in the `ipfs` job against Kubo (the compose image, by digest), an IPFS Cluster peer in front of it and the Kubo CLI of the same release (by SHA-256); every test named `arlocal_*` runs in the `arweave` job against arlocal, installed with `npm ci` from `tests/arweave/package-lock.json` (each package checked by its lockfile integrity). With `RUSTDRIVE_KUBO_URL` or `RUSTDRIVE_ARLOCAL_URL` set, a missing service fails a test instead of skipping it, so a crate adds tests by naming them. Among them, `rustdrive`'s `publishing` target runs the publishing use cases and their jobs with the real adapters (tasks 2.6, 3.4, 4.3, 5.4, 5.5, 5.9, 7.1 and 7.2):

| Test | What it proves |
| --- | --- |
| `ipfs_kubo_sidecar_pins_*`, `ipfs_kubo_cluster_pins_*` | The `ipfs.pin` job records, for 1 KiB, 1 MiB and 100 MiB files, the CID the Kubo CLI's `ipfs add --cid-version=1 --raw-leaves` computes for the stored ciphertext, in `sidecar` and `cluster` modes; the node holds the pin and serves that ciphertext for the CID, with no window of the plaintext |
| `arlocal_archive_*` | A full and an anchor-only archive are confirmed after arlocal mines and their reservations settled; the full item is the ciphertext, the anchor item holds only the plaintext's SHA-256, size, MIME type and time |
| `arlocal_anchor_*` | A checkpoint anchor is confirmed and verification through the real adapter passes, still finds it with the local rows deleted, fails naming the sequence of a rewritten checkpoint and is `unchecked` with the gateway down |
| `ipfs_kubo_site_*`, `arlocal_site_*` | An IPFS site's IPNS name resolves to its root CID, the republish singleton re-imports a key Kubo lost, unpublish points the name at the empty directory and removes the key; an Arweave site is one submission, its estimate reserved and settled, and arlocal serves `<manifest>/index.html` |

## `publishing.yml` (every pull request and push to `main`)

Phase 6's exit gate on served nodes (tasks 7.1, 7.2 and 7.5), without Pyloros or any secret: `rustdrive`'s `publishing` target on a runner with a PostgreSQL service, RustFS, Kubo, the Kubo CLI and arlocal (pinned as in `decentral.yml`). `served_publishing_gate` starts `serve --role api,worker` and `serve --role sites` configured as an operator would (`ipfs.mode = "sidecar"`, `arweave.mode = "direct"` with a throwaway wallet arlocal mints to, `sites.domain = "sites.localhost"`; the in-repo test issuer signs the tokens) and, over the public API and the admin CLI: pins a file and finds its ciphertext on Kubo under a CID the CLI agrees with; confirms a full and an anchor-only archive after mining; turns anchoring on and checks `rustdrive admin audit verify --anchors` exits 0, still 0 with the `audit_anchors` rows deleted, 3 with the gateway unreachable and 1 naming the sequence of a checkpoint rewritten by the table owner; serves a Rustdrive site at `<slug>.sites.localhost` without `Set-Cookie` and answers 404 after its unpublish within 60 s; resolves an IPFS site's IPNS name to its root; and has arlocal serve an Arweave site's `<manifest>/index.html`. `publishing_boundary_*` (also in `ci.yml`'s workspace run) checks over the fakes that plaintext reaches IPFS or Arweave only through a `site.publish` confirmation redeemed by a principal holding `drive.site.publish`: without a token, with a made-up one, with another request's, without the permission (403), or by a member who cannot read the folder (404), nothing is built and nothing is released. The same target's `ipfs_kubo_*` and `arlocal_*` tests run here too, except the IPFS Cluster one, which needs a cluster and runs in `decentral.yml`. The step goes through `scripts/run_named_tests.sh` with every service variable required, so a test that skips or goes missing fails it.

## `replica.yml` (every pull request and push to `main`)

Read replicas (phase 7, task 1.5, decision S7; [ops/scaling.md](ops/scaling.md#read-replicas)). `deploy/compose.replica.yaml` starts a PostgreSQL primary and a streaming replica that applies WAL two seconds late, and RustFS runs beside it. Both suites run by name through `scripts/run_named_tests.sh` with `--require` for every variable they read, so a test that would skip fails the step:

| Step | What it proves |
| --- | --- |
| Replica pool and the two-second replica | `rustdrive-postgres`'s `replica_reads`: every listing and metadata read without a token runs on a replica pool that can neither write nor read `permissions`; a token the replica has not replayed reads the primary after the wait, and only once per request; a far token holds no connection while it waits, a busy pool reads the primary without giving the replica up, an unreachable one is skipped; with the delayed replica, a token reads the primary within the wait or the replica once it caught up, and a read without one sees the lag |
| A served node over the two-second replica | `rustdrive`'s `replica_reads`: a `serve --role api` node with `database.replica_url`, driven by the client crate. The client that created a folder lists it at once, a tokenless client reads the lagging replica, a client that saw the folder in the change feed lists it at once, an idempotent create answers with a token, and without a replica no token is sent and nothing is counted |

## `sharding.yml` (pull requests touching sharding, push to `main`, and on demand)

Tenant sharding (phase 8; [ops/sharding](ops/sharding/README.md)). The `catalog` job runs the catalog, directory and placement-cache tests on two PostgreSQL servers. The `move-cli` job (task 6.8) starts `deploy/compose.shards.yaml` (a catalog server, two shard servers and RustFS) and runs `tests/sharding/move-cli.sh`: `migrate`, `admin catalog init` and `admin shard add s1`, then `admin tenant move`, `move-status` and `move-abort` against an api node and a worker node serving both shards, with the `test_issuer` example in place of Pyloros ([moves.md](ops/sharding/moves.md#end-to-end-test)).

## `thumbnails.yml` (every pull request and push to `main`)

The thumbnail decoder ([thumbnails.md](thumbnails.md)): the guest crate `crates/adapters/thumbnails-wasmtime/guest`, its own workspace and lock file, compiled to a WebAssembly module, and the sandbox that runs it. One job, its guest builds under `target/thumbnailer` so the Rust cache keeps them:

| Step | What it proves |
| --- | --- |
| Guest lints and golden tests | `cargo fmt` and `cargo clippy -D warnings` on the guest, natively and for `wasm32-unknown-unknown`; its golden tests natively: each format, a large picture shrunk to 512 px, a small one not enlarged, all eight EXIF orientations (JPEG and PNG), a 4032 x 3024 photo turned by its orientation and carrying a GPS position (384 x 512, no EXIF, GPS, ICC or XMP in the output), Display P3 converted to sRGB, a CMYK JPEG, transparency on white, an animation's first frame, the format by content, damaged files and a decompression bomb refused from its header |
| Build the decoder module | `cargo build --release --target wasm32-unknown-unknown`; the module's path goes to `RUSTDRIVE_THUMBNAIL_MODULE` for the next step |
| Sandbox suite with the module embedded | `rustdrive-thumbnails-wasmtime`'s tests with `RUSTDRIVE_REQUIRE_THUMBNAIL_MODULE=1`, so a build without the module fails them instead of skipping: the module imports nothing; hand-written modules that loop forever (stopped within a second of the deadline), run out of fuel, grow memory past the limit, trap, answer with refusal codes, junk, a frame larger than asked for, an answer over its limit (256 KiB for a thumbnail) or outside memory, or import a function; the stream (in order, too long, too short, failing) and the size limit (a larger file is never read); the real decoder under each limit (size, pixels, memory, time, fuel) and on 500 mutated and truncated samples, each ending in a checked picture or a reason. Then the binary's `thumbnails` tests: what the startup line says with and without a module |
| AI evaluation set against a fake model | The files of [`evaluation/ai`](../evaluation/ai/README.md) are the ones their manifest lists and the runner reads no other; then every file goes through the product's reading (text check, 2,048 px picture from the decoder) and answer checks with a fake model. No gateway is called, so it says nothing about a model's quality |

Every image workflow (`helm.yml`, `images.yml`, `scale.yml`) builds the module too, in the Dockerfile's `thumbnailer` stage: the `builder` stage sets `RUSTDRIVE_THUMBNAIL_MODULE`, and `build.rs` fails when it names no module, so no image is built without it. `web.yml`'s `stack` job builds the module as well and sets `RUSTDRIVE_THUMBNAIL_MODULE` for its `rustdrive` build, so the Playwright thumbnail flow (`web/tests/stack/thumbnails.spec.ts`) runs against a node that makes thumbnails. `ci.yml`'s workspace runs build without the module; there the decoder tests print `skipped` and the sandbox tests with hand-written modules still run.
