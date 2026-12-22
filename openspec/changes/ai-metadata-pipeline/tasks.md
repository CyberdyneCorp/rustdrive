# Tasks

**The owner accepted every recommended answer on 22 December 2026** ([Owner decisions](design.md#owner-decisions)). Release 1 is groups 1 to 5, release 2 groups 6 and 7, release 3 groups 8 to 10. Each release needs the owner's go.

**Wave A:** groups 1 and 2 in parallel (1 owns the gateway and reading files, 2 the schema, domain and ports). **Wave B:** group 3. **Wave C:** group 4, whose OpenAPI (4.1) is committed first; then web (4.4) and TUI with CLI (4.5) in parallel. **Wave D:** group 5. **Wave E:** group 6, then 7. **Wave F:** group 8, then 9, then 10. Every function stays within cognitive complexity 15 (backend) or 12 (frontend). CI never calls a real gateway.

## 1. Gateway and reading files (wave A)

- [ ] 1.1 Record in `docs/ai.md` the gateway operator's answers (AI5: storage, logs, caching, access, HTTPS, notice of model changes) and whether the installation reaches the gateway; verify the owner has seen them. Without them, build and test against the fake only
- [x] 1.2 Adapter `ai-gateway` implementing `ModelGateway` (describe, transcribe, embed, probe) with the rules of AI4; verify against a local test server: HTTP refused without the setting, no redirect followed, proxy variables ignored, an oversized answer, a stall, 401, 429 with `Retry-After`, 500, an empty and a cut-off answer, and that neither the key nor an error body reaches a log
- [x] 1.3 The answer check of AI7 (structure, lengths, control and bidirectional characters, catalog labels only); verify table tests and a fuzz target
- [x] 1.4 The larger picture from the thumbnail module with its own output limit; verify 2,048 px at most, no EXIF or GPS, thumbnails unchanged, and time and memory in the Coolify image recorded in `docs/ops/reference-runs/`
- [x] 1.5 Reading text: UTF-8 check and cut at a character boundary; verify tests with binary data named `.txt`, a cut inside a character and an empty file
- [x] 1.6 The evaluation set for texts, pictures and hostile files, with licences, and its runner (`--fake` in CI); verify the runner refuses any path outside the set

## 2. Schema, domain and ports (wave A)

- [x] 2.1 Migrations 1600 to 1609: `tenant_ai`, `ai_insights`, `ai_usage` (no cascades); verify a migration test on a populated database and a second run that applies nothing
- [x] 2.2 Manifest rules; verify `move_manifest.rs` and `online_schema.rs` pass, and fail with a rule removed
- [x] 2.3 Domain: states, reasons, eligible types, permission `drive.admin.ai`, error codes, audited and hidden events; verify table tests and that no event reaches the feed or webhooks
- [x] 2.4 Ports, fakes and Postgres adapters with `.sqlx` entries; verify one shared test suite on both
- [x] 2.5 Configuration `ai.*` with bounds; verify off by default, startup refused without notice or key, and the key redacted in the printed configuration
- [x] 2.6 Docs: `docs/operations.md`, `docs/authz.md`, `docs/ops/upgrades.md`

## 3. Consent, processing and deletion (wave B)

- [x] 3.1 Consent and withdrawal; verify the denied cases, a lapse after a changed provider or notice, and that withdrawal hides at once and then deletes
- [x] 3.2 Request, read and delete use cases; verify the authorization matrix (no access, viewer, editor, confidential, quarantined, trashed, shredded), one job per content, and that a prompt contains no name, path or identifier
- [x] 3.3 The `ai.process` job: read, record the transfer, send, check, encrypt, commit under the locks of AI10; verify with fakes every row of AI15's table, the audit entry before the send, and nothing sent by the last attempt
- [x] 3.4 `drop_derived` and `drop_insights`, called by the blob shred and GC; verify no row and no readable key remain, rotation re-wraps, usage is unchanged, and thumbnails still go
- [x] 3.5 Races (Postgres): blob shred, tenant shred, delete with GC, withdrawal and a folder made confidential, each while the gateway answers; verify nothing readable remains in any order
- [x] 3.6 `scripts/deletion_paths.toml` (P15, P16, P18 extended; P34 to P36) and `drop_derived` added to `check_deletion_paths.py`; verify its unit tests fail on an unregistered call and `deletion_paths.rs` has a case per new row, held content included
- [x] 3.7 `ai.sweep`, limits, `ai_usage`; verify an hour's outage recovers without dead letters, and that a second tenant is served while the first is at its limit
- [x] 3.8 The marker test of AI16 over logs, jobs, events, errors and every table; verify it fails when a log line with the answer is added
- [x] 3.9 Metrics contract, recording, dashboard row, alerts (gateway down, key refused); verify the contract and scrape tests
- [x] 3.10 Docs: `docs/ai.md`, `docs/privacy.md` (what leaves, what shredding does not reach), `docs/keys.md`, `docs/retention.md`, `docs/quotas.md`, `docs/ops/gc.md`

## 4. Interfaces (wave C)

- [x] 4.1 REST routes, `canDescribe`, OpenAPI and Rust client; verify route tests for every status, headers, the authz matrix and the isolation sweep. Deleting insights while a job for that content is queued or running answers 409 and deletes nothing, because the job could bring them back; verify both
- [x] 4.2 Verify that share links, S3, WebDAV, MCP, the feed, SSE and webhooks show nothing of insights
- [x] 4.3 `rustdrive admin ai status|check|purge`; verify `check` sends only the built-in sample, and that a purge can be interrupted and resumed
- [ ] 4.4 Web: insights panel and Admin → AI; verify view-model tests with fake timers, Testing Library tests that markup in an answer stays text, an axe check, and a Playwright flow against a fake gateway (consent, describe, accept a label, withdraw). Delete is not offered while the answer is pending (202); verify in the view-model tests
- [ ] 4.5 TUI summary and `rustdrive insights`; verify replay snapshots and escape sequences removed. The TUI does not offer Delete while the answer is pending, and `rustdrive insights` reports the 409 as "still being made"; verify both. Open: the specs give the user CLI no deletion, so it never gets that 409; it reports the 202 as "still being made". Decide between dropping this check and specifying a deletion; the rest is built and verified
- [x] 4.6 Docs: `docs/api/insights.md`, `docs/cli.md`, `docs/tui.md`

## 5. Release 1 gate (wave D)

- [ ] 5.1 Fenced and online moves with insights, consent and waiting work; verify they are served on the destination without a request to the gateway, and a shred there drops them
- [ ] 5.2 Load: 200 requests with a slow fake gateway during virus scans, webhook deliveries and thumbnails; verify no other kind waits longer than without them, on a quiet 2-CPU host, recorded in `docs/ops/reference-runs/`
- [ ] 5.3 Small installation: the Coolify compose file with the feature off and with a fake gateway; verify nothing changes when off, and document slots and network in `docs/ops/coolify.md`
- [ ] 5.4 Quality run on the real gateway, started by a person, with the evaluation set only; verify results against AI19 in `docs/ops/reference-runs/` and record the owner's go or no-go here
- [ ] 5.5 `docs/architecture.md` (decision log, D8's wording, data model, risk register) and ROADMAP; formatting, lints, complexity, all tests and gates, and `openspec validate --all --strict` pass

## 6. Release 2: check the parsers (wave E)

- [ ] 6.1 Run the candidate parsers in the sandbox over at least 500 public PDFs (the corpus of thumbnails 7.1, shared) and 300 Office files, damaged, encrypted and bombs included; verify a table in this design with the share read, refused and timed out, licences and maintenance, and record the owner's go or no-go

## 7. Release 2: documents (wave E, after the go)

- [ ] 7.1 The second guest and `TextExtractor`; verify zero imports, golden tests per format, one test per limit, 500 mutated samples that each end in text or a reason, and its lock file in `check_advisories.py`
- [ ] 7.2 Documents in the job and the interfaces, with a new `pipeline_version`; verify files refused before can be asked for again, and `no_text` for a scanned PDF
- [ ] 7.3 Gate: quality run with documents, 5.2 repeated, docs, lints and `openspec validate --all --strict` pass; record the owner's go or no-go

## 8. Release 3: measure first (wave F)

- [ ] 8.1 Spike on PostgreSQL 17 with pgvector and synthetic vectors: exact search over 20,000, 100,000 and 200,000 chunks as `real[]` and `halfvec`, 512 and 1,024 numbers, cold and warm, on 2 CPUs; and, on the real gateway with the evaluation set, whether cut vectors keep their quality. Verify a results table in this design and record the owner's go or no-go, vectors in plain form (AI9) included
- [ ] 8.2 The PostgreSQL image: the pinned Alpine base plus pgvector 0.8.7, both architectures, scanned and pinned; verify an existing data directory starts on it and `amcheck` passes on every text index
- [ ] 8.3 Migrations 1610 to 1619 and manifest rules; verify they apply with and without the extension, and CI runs both
- [ ] 8.4 Vectors in `drop_insights` and the tenant shred; verify the races of 3.5 again, no vector left after either shred, and the time to shred a tenant with 200,000 chunks
- [ ] 8.5 Consent for search, choice of drives, a personal drive's own switch, preview of what is sent; verify the denied cases
- [ ] 8.6 Moves with 200,000 vectors, fenced and online, and to a shard without the extension; verify checksums, the preflight warning and the fence time

## 9. Release 3: indexing and search (wave F)

- [ ] 9.1 Chunks, batches and sets; verify a chunk never exceeds the limit in any script, a refused chunk is halved, and vectors of two sets are never compared
- [ ] 9.2 The feeder: tenants in turn, daily budget, requested files first, pause; verify fairness with three tenants and a restart in the middle
- [ ] 9.3 `SemanticIndex` and the use case of AI12; verify against a model test that every result is readable, that adding unreadable, confidential or other tenants' files never changes a response, a revoked share, 503 when undecided, and no call with an empty scope
- [ ] 9.4 A timing test: the same query with and without 100,000 unreadable matching chunks; verify the difference stays within the noise, or report it to the owner
- [ ] 9.5 The daily check sentence and the change of a set; verify a silently replaced fake model stops search, and searches keep working during a change
- [ ] 9.6 REST, OpenAPI, web ("By meaning", progress, pause), CLI, metrics; verify as in group 4, and that queries appear in no log

## 10. Release 3 gate (wave F)

- [ ] 10.1 Quality and latency runs against AI19 and AI12 on the real gateway with the evaluation set; verify results in `docs/ops/reference-runs/` and record the owner's go or no-go
- [ ] 10.2 Docs: `docs/api/search.md`, `docs/privacy.md` (vectors and backups), `docs/ops/{upgrades,coolify}.md`, backups, sharding, architecture, ROADMAP; all gates and `openspec validate --all --strict` pass
