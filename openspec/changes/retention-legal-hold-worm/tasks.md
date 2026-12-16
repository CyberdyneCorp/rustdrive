# Tasks

Release 1 is groups 1 to 6, release 2 groups 7 to 9. **Wave A:** group 1, alone. **Wave B:** groups 2 and 3 in parallel (2 owns the tree, versions, keys and triggers; 3 owns the two singletons). **Wave C:** groups 4 and 5 in parallel (5 starts once 4.1's OpenAPI is committed). **Wave D:** group 6. Release 2 starts with 7, alone, as a decision point; then 8, then 9. Every function stays within cognitive complexity 15 (backend) or 12 (frontend).

## 1. Schema, domain and configuration

- [x] 1.1 Shard migrations 1400 (`tenant_retention` with a row per tenant, `retention_policies` as revisions, `legal_holds`, `legal_hold_targets`) and 1401 (coverage functions over path, creator and the 7-day release grace; the triggers of R5; release-only changes to holds); verify a migration test on a populated database, a second run that applies nothing, and raw SQL deletes as `rustdrive_api` refused for a held node, version, blob key and tenant key, but allowed under `departed` and `importing` residency
- [x] 1.2 Manifest rules and online-move tracking for the four tables; verify `move_manifest.rs` and `online_schema.rs` pass, and fail with one rule removed
- [x] 1.3 Domain: `retention` module (policy fields, nearest-wins resolution, is-shortening), hold targets, event kinds (`retention.policy_changed`, `retention.refused`, `legal_hold.placed|changed|released`, all hidden and audited), two permissions, `ErrorCode::Retained`; verify table tests for resolution and shortening, and wire names
- [x] 1.4 Configuration `retention.shorten_delay_hours`, `retention.max_clock_skew_seconds`, `retention.paused`, `retention.prune_interval_seconds`, and the `lock_connections` minimum plus one; verify config tests for defaults and refusals
- [ ] 1.5 `deploy/pyloros/setup.py`: the two permissions on the admin role; verify `test_setup.py`
- [x] 1.6 `RetentionRepo` and `LegalHoldRepo` ports, fakes and Postgres adapters with `.sqlx` entries; verify one shared test suite gives the same answers on the fakes and Postgres
- [x] 1.7 Docs: settings in `docs/operations.md`, permissions in `docs/authz.md`, migrations in `docs/ops/upgrades.md`

## 2. Deletion gate and holds (application)

- [x] 2.1 `retention::ensure_deletable` with the `tenant_retention` lock order; call it on P5, P6, P8, P9, P13, P15 and P16, and keep P4 from merging; verify a use-case test per row: refusal changes no row, count, usage figure or outbox entry, and writes `retention.refused`
- [x] 2.2 Empty trash skips preserved items and returns `kept`; verify ten items with two held
- [x] 2.3 Hold use cases (place, add target, lift with reason and typed name, list), permission checked; verify denied cases, the 1000-target limit, two overlapping holds and that placing gives no read access
- [x] 2.4 Holds follow moves at each place a subtree changes parent (R7), through one wrapper; verify move, restore to root, nested rescue, undo of a move, and moves within the held folder (no extra target)
- [x] 2.5 Concurrency (Postgres): a hold placed while a 10,000-node delete runs in parts, and while a shred runs; verify nothing covered disappears after the hold's success answer, and the remainder stays intact
- [x] 2.6 Trigger cost: delete 100,000 nodes with no hold in the tenant, and with a hold elsewhere in it; verify at most 10 % and 30 % slower than `main`, recorded in `docs/ops/reference-runs/`
- [x] 2.7 `scripts/check_deletion_paths.py`, `scripts/deletion_paths.toml` with P1 to P30, its unit tests and a CI step; verify CI fails on an added unregistered `DELETE FROM versions`, `.delete_nodes(`, `.destroy(`, blob-store `.delete(` and cascading migration, and on a stale entry
- [x] 2.8 Path sweep test (Postgres): run every reachable row of the table against held content; verify the outcome matches the Gate column and the test fails when a registered row has no case
- [x] 2.9 Docs: `docs/retention.md` (holds, what they cover and do not, guarantees), `docs/keys.md`, `docs/privacy.md` (erasure against preservation, without legal advice)

## 3. Policies and background jobs

- [ ] 3.1 Policy use cases: read with the effective values and their source, preview, confirmed change, delayed shortening, cancel; verify with a fake clock that a 30 to 7 day change purges nothing before the delay, and that a preview token for another change is refused
- [ ] 3.2 `trash.purge` by policy, with preserved items excluded in the query and a cursor; verify a regression test with 150 held expired items and another tenant's expired item, `forever`, a folder override, and unchanged results with no policy
- [ ] 3.3 `versions.prune` singleton with `release_versions`, bounded transactions, the tenant gate and audit; verify the file-versions scenarios, usage counters equal to recomputed sums, and that a non-active tenant is skipped
- [ ] 3.4 Pause and clock guard for the purge, pruning and GC; verify with a skewed and a backwards clock that nothing is deleted and the metric moves
- [ ] 3.5 Metrics contract, dashboard and alerts (paused, clock skew); verify the contract test and rule lint
- [ ] 3.6 Docs: `docs/operations.md` (singletons), `docs/retention.md` (policies), `docs/ops/gc.md`

## 4. REST, protocols and operator commands

- [ ] 4.1 REST routes of R20, `409 retained`, OpenAPI and the Rust client; verify route tests for 200, 403, 404 across tenants and 409, the authz matrix, the isolation sweep and the client coverage test
- [ ] 4.2 Confidentiality: verify that the feed, SSE, webhooks, file views and refusals show no hold to a caller without the permission
- [ ] 4.3 S3: `501` for lock headers, the bypass header and version IDs, `AccessDenied` for `retained`; verify interface tests that nothing is written or trashed, `versionId=null` still works, and the aws-cli, rclone, mc and boto3 compatibility runs pass
- [ ] 4.4 WebDAV: `retained` to `403`, no safe-save merge of preserved files; verify router tests and litmus
- [ ] 4.5 `rustdrive admin retention status|recheck` and `admin hold list`; verify command tests, including a recheck that reports a hold missing from the database
- [ ] 4.6 Docs: `docs/api/retention.md` (new), `docs/s3.md`, `docs/webdav.md`, `docs/cli.md`, restore runbook in `docs/ops/sharding/backups.md`

## 5. Web and TUI

- [ ] 5.1 Web `/admin/retention`: `RetentionPoliciesVM` (tree of policies, preview, confirm, pending change) and `LegalHoldsVM`, gated by permission; verify view-model tests and that a caller without permission sends no request
- [ ] 5.2 Web: the refusal message on permanent delete and version delete, and the number kept after emptying the trash; verify view-model tests
- [ ] 5.3 TUI Admin → Retention; verify replay snapshots, the typed confirmation and the hidden screen
- [ ] 5.4 Playwright stack flow: place a hold, fail to delete for good, lift it, delete; verify in the web stack job
- [ ] 5.5 Docs: `docs/tui.md`, README screenshots

## 6. Release 1 gate

- [ ] 6.1 Fenced and online moves of a tenant with policies, active and lifted holds, and held trash; verify checksums, the gate on both sides, a hold placed mid-move, and the departed purge finishing
- [ ] 6.2 Restore drill: hold, restore to before it, start paused, recheck, place again, resume; verify nothing held is lost
- [ ] 6.3 Exit gate in CI: an upgraded installation without policies behaves as before; the path sweep and script pass; a held file survives every P-row through REST, S3 and WebDAV; phase 8 and 9 gates still pass
- [ ] 6.4 `docs/architecture.md` (decision log, data model) and ROADMAP (backlog item, capability map); formatting, lints, complexity, all tests and `openspec validate --all --strict` pass

## 7. WORM spike (decision point for release 2)

- [ ] 7.1 Throwaway test against the pinned RustFS and MinIO: create a bucket with lock; copy between buckets with mode and date, up to and above 5 GiB (multipart); whether a checksum header is required; extend, shorten and delete by version in both modes; delete without a version ID; list more than 1000 versions; read by version after an overwrite; locks after a node restart and a healed drive; a service account without bypass and bucket rights, and the root credential; whether the lock state can be read for verification. Verify a results table added to the design, and stop release 2 if compliance can be bypassed through the S3 API or an extension is lost
- [ ] 7.2 Record the owner's go or no-go; on no-go move groups 8 and 9 and `worm-storage` to a separate change

## 8. Locked storage

- [ ] 8.1 Migrations 1410 and 1411 (version and blob columns, triggers against earlier dates, retained versions in the coverage functions); verify migration and raw SQL tests, and an in-place move test
- [ ] 8.2 `LockedBlobStore` port, RustFS adapter, fake, `BlobError::Locked`, and lock cases in the conformance suite; verify against RustFS and MinIO in CI
- [ ] 8.3 `blob.worm.*` configuration, startup probe of lock, default retention and credential, the bucket setup step and service account in compose, Coolify and kind; verify a refused start for each bad case
- [ ] 8.4 `worm.seal` job and reads by recorded version ID; verify a crash between copy and record adopts the copy, a later retention extends the date, concurrent seals are safe, and downloads work before, during and after
- [ ] 8.5 GC and reconcile for the locked bucket; verify a locked unreferenced object is kept without failing the pass, and deleted with all its versions after its date
- [ ] 8.6 `worm.verify` job, `rustdrive admin worm verify`, metrics and alerts; verify an unlocked and a missing object are reported and the first is locked again
- [ ] 8.7 Docs: `docs/blob-store.md`, `docs/ops/gc.md`, deployment guides, guarantee table in `docs/retention.md`

## 9. Minimum retention and the release 2 gate

- [ ] 9.1 Policy fields, stamping on create and on entry, optional run over existing versions, governance shortening, the compliance switch and maximum; verify table tests, longest-wins, and that no path lowers a compliance date
- [ ] 9.2 REST fields, web and TUI (date, lock state, typed compliance confirmation, guarantee text); verify route, view-model and snapshot tests
- [ ] 9.3 Restore drill and tenant move with locked blobs; verify recheck raises dates from the store, and reads and extension work from the destination shard
- [ ] 9.4 Exit gate in CI on a 4-node RustFS: a compliance version cannot be deleted through any P-row or with Rustdrive's own storage credential, uploads still commit while the locked bucket is down, and all release 1 gates pass; docs, ROADMAP, lints and `openspec validate --all --strict` pass
