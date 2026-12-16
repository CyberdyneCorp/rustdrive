# Design

## Context

What exists today, read at `main` (145d8611). Paths are under `crates/` unless they start with another directory; `app` stands for `application/src`, `pg` for `adapters/postgres/src`.

- **One retention setting.** `drive.trash_retention_days` (30, `bin/rustdrive/src/config.rs:355`) is installation-wide; `trash.purge` computes one cutoff per tick (`app/usecases/tree/purge.rs:149`). No per-tenant value exists.
- **No version limit.** Nothing prunes versions. `keep_forever` only promises to shield a version from a pruning that was never built (`app/usecases/versions/delete.rs:15`).
- **One funnel for released versions.** Every version removal in the application ends in `release_versions` (`app/content/accounting.rs:55`), and `scripts/check_version_accounting.py` fails CI on a bypass. Deleting a node removes its versions by `ON DELETE CASCADE` (`migrations/0006_versions.sql:16`), so a gate on `versions` alone is not enough.
- **Trash is reversible.** S3 `DeleteObject` (`app/usecases/s3_multipart/delete.rs:45`) and WebDAV `DELETE` (`interfaces/webdav/src/fs/tree.rs:117`) only trash.
- **Blobs are shared.** Identical content in a tenant is one blob, one stored object: header plus 1 MiB encrypted segments in a single object, not one object per segment. Copies, restores and dedup hits add references. Objects live in one bucket for all tenants and shards, at `t/{short_id}/…`; staging, S3 parts and uncommitted copies live there too.
- **GC** deletes the object, then the row, only at reference count zero after the grace period (`app/content/gc/sweep.rs:175`). A failed store delete fails the pass (`sweep.rs:190`). `BlobHolds` (`app/content/gc/holds.rs:52`) already expresses "needed although unreferenced".
- **Shredding** has no check beyond the permission: one blob (`app/usecases/keys/shred.rs:51`) or every tenant key (`shred.rs:70`). Shredding one version's blob destroys it for every version that shares it.
- **No user or tenant deletion exists.** The only bulk removal of a tenant's rows is the departed purge after a move, which the database allows only on a shard that no longer owns the tenant (`pg/moves/purge.rs:100`). It deletes rows, never objects (`purge.rs:11`).
- **The object store adapter** never sends or reads version IDs (`adapters/rustfs/src/lib.rs:210`), and `create_bucket` requests no lock (`lib.rs:113`). Every sample deployment gives Rustdrive the RustFS root credential (`deploy/compose.coolify.yaml:64` and `:131`, `deploy/kind/rustfs.yaml:62`).
- **S3 gap.** The lock operations answer `501`, but `PutObject`, `CopyObject` and `CreateMultipartUpload` ignore `x-amz-object-lock-*` headers (only ACLs are checked, `interfaces/s3/src/unsupported.rs:53`), and `DeleteObject`/`DeleteObjects` ignore a version ID and trash the file (`interfaces/s3/src/write.rs:299`, `:323`). A client can believe an object is locked when it is not.

### What RustFS 1.0.7 supports

The pin is `rustfs/rustfs:1.0.7@sha256:69bd3c4d…` (`deploy/compose.yaml:43`), tag commit `03c8a173`. Read in the source at that tag ([repository](https://github.com/rustfs/rustfs/tree/1.0.7)) and in the [RustFS documentation](https://docs.rustfs.com/administration/data/object/object-lock). **No behavior was run**; the spike (task 7.1) does that.

| Fact | Evidence in the tag |
| --- | --- |
| Lock applies to one object **version**: mode, retain-until date, legal hold | `crates/ecstore/src/bucket/object_lock/objectlock_sys.rs` |
| Compliance: no delete or shortening, even with bypass; extension allowed. Governance: both need bypass; extension does not | `check_retention_for_modification`, `check_retention_blocks_deletion`; tests in `crates/e2e_test/src/object_lock/object_lock_test.rs` |
| A delete without a version ID adds a delete marker and succeeds; the locked version stays | `test_delete_object_creates_delete_marker_for_retained_current_version` |
| An overwrite makes a new version; copy and multipart accept lock headers | same test file |
| Lock can be set at bucket creation, or later if versioning is already enabled; an unversioned bucket is refused | `put_object_lock_configuration_inner`, `rustfs/src/storage/ecfs.rs:646`. The [documentation](https://docs.rustfs.com/administration/data/object/object-lock) agrees |
| Versioning cannot be suspended on a lock bucket; forced bucket deletion is refused | `rustfs/src/app/bucket_usecase.rs:915`, `crates/ecstore/src/store/bucket.rs:4284` |
| Expiry compares with the node's own clock; the function is named `utc_now_ntp` but reads the system clock | `object_lock/objectlock.rs:30` |
| Bypass needs `s3:BypassGovernanceRetention` | `rustfs/src/storage/access.rs:2991` |
| The image's bucket bootstrap cannot request object lock | `bootstrap/README.md` |

Known problems: releases up to 1.0.0-beta.12 ignored retention while bucket metadata was unreadable ([GHSA-j548-9grx-fh4f](https://github.com/rustfs/rustfs/security/advisories/GHSA-j548-9grx-fh4f), fixed in 1.0.0-rc.1, so before the pin). Replication of locked versions has an open bug ([#10477](https://github.com/rustfs/rustfs/issues/10477)) and one seen on 1.0.7 and closed after it ([#10261](https://github.com/rustfs/rustfs/issues/10261)).

Architecture decisions relied on: D1 (ports), D2 (RustFS only through S3), D3 (shared, counted blobs), D5 (Pyloros permissions), D6 (singletons and jobs), D8 (encryption, shredding), D9 (one event per change), D10 and D11 (TUI, web).

## Goals / Non-Goals

**Goals:** existing installations behave the same until an admin acts; no path, present or future, removes preserved content; every guarantee names the layer that gives it.

**Non-Goals:** see the proposal.

## Decisions

Each decision states the recommended answer. **[Owner]** marks those only the product owner can make; they are listed again under [Questions for the owner](#questions-for-the-owner).

### R1. Ship in two releases [Owner]
**Recommended:** release 1 is policies, version pruning and legal hold; release 2 is WORM. Release 1 needs no storage change and covers the common needs: control cost, preserve evidence. Release 2 depends on RustFS behavior not yet proven (spike) and cannot be undone for data already locked. If release 2 is postponed, its task groups (7 to 9) and `worm-storage` move to their own change before archiving.
*Alternative:* all at once; rejected, since legal hold would wait for the riskiest part.

### R2. Policies attach to nodes; the nearest wins, field by field
`retention_policies` holds one policy per scope: the tenant (`node_id` null) or a folder. A drive's policy is the one on its root folder, so drive and folder need no separate code. Fields, each nullable (inherit): `trash_days` (1 to 3650, or `forever`), `version_keep_last` (at least 1), `version_keep_days`; release 2 adds `min_retention_days` and `min_retention_mode`.

- Resolution walks `nodes.path` upwards: the nearest policy that sets the field, then the tenant's, then today's behavior (`drive.trash_retention_days`; no pruning). That setting becomes the installation default and is not removed.
- `min_retention` is the exception: the **longest** along the path applies, so a subfolder cannot weaken it.
- A preserved item always wins over a policy that would delete it.

*Alternatives:* tenant-only (too coarse for one "Contracts" folder); most restrictive wins for every field (a folder could never keep less than its tenant, which defeats cost control).

### R3. Tenant admins set policies; shortening is previewed and delayed
A new permission, `drive.admin.retention`, is granted to the admin role. Drive organizers do not get it: a policy deletes other people's data without anyone pressing delete.

A change that can delete sooner must carry the token of a preview (`POST /v1/admin/retention/policies/preview` returns counts and bytes now due) and takes effect `retention.shorten_delay_hours` later (default 72). Until then the old values apply and the change can be cancelled. Policies are stored as revisions with `effective_at`, which also gives their history. The token is bound to the actor, the scope, the rules and the revisions of all the tenant's policies, so any policy change voids it. What shortens is judged at the scope and at every policy below it, against the rules in force and against those that apply once changes waiting elsewhere have come. The preview counts preserved content too, so its figures do not reveal a hold (R6). A lengthening applies at once. Each change is an audited `retention.policy_changed`.
*Alternative:* apply at once; rejected, since a typing mistake would purge on the next 15-minute tick.

### R4. How pruning and the purge work
- **`versions.prune`**, one singleton per shard, every hour. A version is due when every rule that is set says so: it is not among the newest `version_keep_last`, and it stopped being current more than `version_keep_days` ago (age counts from when the next version was created, as S3 does). It skips current, keep-forever, preserved, trashed and quarantined items, and runs in bounded transactions behind the tenant gate. Each version gets an audited `version.deleted` with `reason: version_retention`. A label does not protect a version; keep-forever does, as specified today.
- **`trash.purge`** reads the trash days that apply to each item from its original place. Preserved items must be excluded **in the query** (`trash_roots_before`, `pg/nodes.rs:994`), with a cursor. Today the tick reads the 100 oldest items and stops when none of them could be purged (`app/usecases/tree/purge.rs:159`), so 100 held items would stop the purge for every tenant on the shard. A trashed folder is deleted as a whole, so it waits for its own period and for that of every folder inside it with a trash rule of its own; otherwise trashing the parent of "Contracts" would undo the policy on it.

### R5. One gate, enforced by the application and by the database
The transaction of each path in the [table](#deletion-paths) takes the tenant's deletion lock first (`retention::lock_deletions`), then asks it `ensure_deletable(tx, scope, deletion)`. `scope` is a subtree, versions, a blob or the tenant; `deletion` says whether a person asked or a background job. It fails with `ErrorCode::Retained`. The lock is a value that only the first call returns, so no path can check before it locks.

Behind it, triggers fail closed:

| Trigger | Refuses |
| --- | --- |
| `BEFORE DELETE` on `nodes` | a node covered by a hold, or with a held or retained version. It must be on `nodes`: in a cascade the node's path is already gone when the `versions` row is deleted |
| `BEFORE DELETE` on `versions` | a held or retained version |
| `BEFORE UPDATE` on `blobs`, `wrapped_dek` to null | a blob that any preserved version uses |
| `BEFORE UPDATE` on `tenant_keks`, to `destroyed` | any key of a tenant with an active hold or unexpired retention |
| `BEFORE UPDATE OR DELETE` on the hold tables | anything but a single release |

They pass when the shard's residency for the tenant is `departed` or `importing`, so a move can clear its copies. They follow the audit triggers (`migrations/0100_audit_roles.sql:99`): the API role does not own the tables and cannot disable them. A row `tenant_retention(tenant_id, active_holds, has_retention)` lets them return at once for tenants that use neither feature.

**Races.** Deletions, shreds and moves lock `tenant_retention` `FOR SHARE`; placing a hold locks it `FOR UPDATE`. A hold therefore waits for running deletion transactions, and later ones see it.

**Partial deletes.** The gate checks the whole subtree before the first part (`app/usecases/tree/parts.rs:61`) and again before each later one. If a hold lands between two parts, the delete stops, what is left is preserved, and the hold reports the item as already partly deleted.

**What the triggers do not stop.** They judge a deletion by the row as it is then. SQL that first changes what coverage is computed from (a version's `node_id` or `created_by`, a node's `path` or `quarantined`) and deletes afterwards gets past them. They are there for a path that forgot the gate, not against someone writing SQL as the API role; the paths that do reassign versions (the safe-save merge, P4) are gated in the application and covered by the path sweep (2.8).

*Alternatives:* application check only (a new path silently bypasses it); triggers only (poor errors, and a batch fails on its first held row).

### R6. Refusal is `409 retained` and does not reveal the hold [Owner]
**Recommended:** `409` with code `retained` and the text "this content is kept by your organization's retention rules". It names no hold. Only holders of `drive.admin.legal_hold` see holds; a hold's existence is often confidential. That includes the audit log: a reader with `drive.admin.audit` alone gets the `legal_hold.*` entries as `restricted`, with their sequence, hashes and time only, so the recheck (R18) needs an export made with both permissions. For WORM retention the date is shown, since it is not secret.
Not `423 locked`: clients read that as a lock another user will soon release. Not `403`: the caller has the access.
*Alternative:* show a "held" mark to readers of the file.

### R7. What a hold attaches to, and what it covers [Owner]
Targets: a **file**; a **folder** with everything below it; a **drive** (its root folder); a **user**, meaning their personal drive plus every version they created anywhere (`versions_by_creator`, migration 1303). One hold has a name, a required reason and up to 1000 targets. Holds overlap freely; content is free only when no active hold covers it.

- **New content** in a held folder, or by a held user, is covered at once, because coverage is computed from the path and the creator, not copied.
- **Moving out** keeps the hold: in the move's transaction, each hold that covered the node through the old parent gains the node as a derived target. This applies wherever a subtree changes parent: a move (`app/usecases/tree/update.rs:262`), a restore to the drive root (`app/usecases/tree/trash.rs:79`), a nested trash item rescued to the root (`app/usecases/tree/mod.rs:206`) and their undo. Refusing the move instead would reveal the hold and break normal work.
- **Copies** outside are new files and are not held; the original is.
- **Covered:** file content, every version, the node and its place in the tree. **Not covered in release 1:** comments, annotations, labels and metadata documents, which are edited in place and keep no history. A dispute may need them, so the owner should confirm this limit; the hold screen states it.
- **Quarantined uploads** are not covered until they pass the virus scan: an infected upload is still deleted.

*Alternative for moves:* refuse them. *Alternative for users:* personal drive only, which misses what they put in shared drives.

### R8. Trashing held content is allowed
Trash is reversible and nothing is lost, so REST trash, S3 `DeleteObject` and WebDAV `DELETE` keep working, desktop clients do not break and the hold is not revealed. The item then stays in the trash until the hold ends; after that its normal trash period applies from when it was trashed, but never less than 7 days from the release: for automatic purging and pruning, a released hold still counts as active for 7 days. Emptying the trash deletes the rest, skips preserved items and returns how many were kept.

The WebDAV safe-save merge deletes a node for good, so it does not merge when either file is preserved; the delete trashes the backup as before that feature (`app/usecases/tree/safe_save.rs:75`).

### R9. Who places and lifts a hold [Owner]
**Recommended:** a separate permission, `drive.admin.legal_hold`, granted to the admin role by default so it works on day one; organizations that separate duties move it to another role in Pyloros. For that to be possible, Rustdrive's static role table leaves it out: only the token's `org_permissions` grant it, and `setup.py` gives it to `admin` unless another role already has it. Roles belong to the service client, so the move applies to the whole installation. One person places or lifts it, with a required reason and, to lift, the hold's name typed. It gives no read access to the content. Events `legal_hold.placed`, `legal_hold.changed` and `legal_hold.released` are audited and hidden from the feed and webhooks. Refused attempts are audited as `retention.refused`.
The operator command line lists holds and cannot lift them.
*Alternative:* two-person release; it can be added later without changing the data.

### R10. Crypto-shredding is refused for preserved content; erasure conflicts are not resolved in software [Owner]
Shredding one blob is refused while **any** version using it is preserved, even when the version named is not: the key is shared. Shredding the tenant's keys is refused while any hold is active or any retention is unexpired. Key rotation is unaffected, since retired keys stay readable.

A personal-data erasure request can then conflict with a hold or with retention. Which duty prevails depends on the case and the law, so the product must not decide it, and this document gives no legal advice.
**Recommended behavior:** preservation wins in the software. The request gets `409 retained`; a person decides; if erasure prevails they lift the hold, or shorten governance retention, with a recorded reason, and then shred. Compliance retention offers no such exit until its date, and the confirmation for enabling it says so.
*Alternatives:* let a shred override a hold (a key administrator could destroy evidence); an override only for compliance (then it is not compliance mode).

### R11. Held data counts toward the quota [Owner]
**Recommended:** yes, for the tenant and the creator. Counters stay exact (quotas Q9) and the bytes are stored. A held tenant at its limit may be unable to upload; the operator's limit override exists for that.
*Alternative:* exclude held bytes; it needs a third counter that changes with every hold.

### R12. WORM modes [Owner]
Release 2 stamps `versions.retain_until` and `retain_mode` when a version is created in, or moved into, a folder with `min_retention_days`: creation (or move) time plus the days, never earlier than what it already has. Leaving the folder does not shorten it. Existing versions are stamped only when the admin asks.

- **Governance:** a holder of `drive.admin.retention` can shorten it with a reason.
- **Compliance:** no one can shorten it through Rustdrive; a trigger refuses any earlier date or weaker mode.

**Recommended:** build both; compliance is off until the operator sets `retention.compliance_max_days` (default 0, off) and is capped by it. A mistaken compliance policy fills storage with data nobody can delete for years.
*Alternative:* governance only, if no customer needs compliance.

### R13. A separate locked bucket, created with object lock
Blobs under retention live in `blob.worm.bucket`. The main bucket stays unversioned and untouched.

Enabling lock on the main bucket would need versioning first. Then every delete Rustdrive sends (no version ID) would only add a delete marker, staging objects and S3 parts would pile up, and GC would free nothing. A separate bucket also keeps uncommitted and multipart objects out of locked storage.

**Existing installs:** nothing to migrate. An operator who wants WORM creates the bucket with lock enabled and sets the configuration. Startup refuses `min_retention` features if the bucket has no lock, has a default retention, or cannot be read. The pinned image's bootstrap cannot create it, so the samples use a setup step (as `deploy/compose.coolify.yaml:81` does today).
*Alternative:* lock the main bucket for new installs only; rejected, as it leaves two storage behaviors to maintain.

### R14. Object lock is per blob: the latest date wins
A blob's lock date is the **latest** `retain_until` of all versions using it, with compliance if any of them has it. The commit that adds such a version enqueues `worm.seal` in the same transaction, so deletion is refused by the gate from the first moment; the storage lock follows.

`worm.seal` is idempotent. Under the object-key lock it:
1. looks in the locked bucket for an object of this key and size left by an earlier try, and adopts it;
2. otherwise copies the object there with its mode and date, and keeps the returned version ID;
3. extends the date when the stored one is earlier (extension only);
4. records `store = 'worm'`, `object_version_id`, `locked_until` and `lock_mode` on the blob.

The main copy is deleted once the row points to the locked one and the GC grace period has passed. Reads use the recorded version ID, so an overwrite or a delete marker in the locked bucket changes nothing. A version shows `storageLock: pending | locked`.

When a deduplicated blob gains a longer retention, step 3 raises the date. When it gains a reference without retention, nothing changes. A date is never lowered, so after governance retention is shortened the object stays until its stored date; Rustdrive's credential cannot bypass it (R17).
*Alternative:* lock during the upload; rejected, as a store hiccup or a 5 GB copy would fail or stall the upload.

### R15. Garbage collection, orphans and other copies
- **Locked and unreferenced** (shortened governance, or a crash between copy and record): GC skips it while `locked_until` is in the future, through a new `HoldSource::ObjectLock`. If the store still refuses, the new `BlobError::Locked` keeps the row for a later pass instead of failing the pass. After the date, GC deletes by version ID.
- **Reconcile** lists versions in the locked bucket, adopts or reports objects nothing names, and deletes them after their date.
- **Uncommitted and multipart objects** are never locked; their expiry is unchanged.
- **RustFS replicas:** no guarantee is claimed, given the open bug above. **Erasure coding** keeps the lock with the object.
- **IPFS and Arweave** copies have no lock that Rustdrive controls. They are extra copies, not the preserved one, so unpinning stays allowed.

### R16. What is guaranteed, and by what

| Threat | Legal hold / retention in Rustdrive | Governance object lock | Compliance object lock |
| --- | --- | --- | --- |
| Any user or admin through any interface | Refused | Refused | Refused |
| A bug or new code path in Rustdrive | Refused by triggers | Refused | Refused |
| Stolen Rustdrive storage credential | Not protected | Refused (no bypass right) | Refused |
| RustFS administrator | Not protected | Can bypass | Refused by the S3 API |
| PostgreSQL owner | Not protected | Object bytes stay | Object bytes stay |
| Loss of the database or the KMS keys | Not protected | **Bytes stay but cannot be read** | **Bytes stay but cannot be read** |
| Access to disks, or a changed server clock | Not protected | Not protected | Not protected |

The stored object is ciphertext. Object lock proves the ciphertext was kept, not that it can be opened: names, versions and wrapped keys are in PostgreSQL and the master key is in the KMS. WORM therefore also needs database and KMS backups kept at least as long. Documentation and UI must not say "file locked in storage" without this.

### R17. Clock, operator bypass and tamper evidence
- The gate and triggers use the database clock, not a node's.
- Setting a clock forward ends retention early. `trash.purge`, `versions.prune` and GC refuse to release preserved content, and alert, when the database clock differs from the worker's, or (release 2) from the object store's `Date`, by more than `retention.max_clock_skew_seconds` (300), or is behind a time it already showed while the clocks agreed (the worker remembers it until it restarts). GC then runs as a dry run.
- Release 2 requires a RustFS service account without `s3:BypassGovernanceRetention` and without bucket configuration or bucket deletion rights. Startup probes this and refuses the root credential unless `blob.worm.allow_root` is set for development.
- The operator can still change the database. What remains is evidence: every policy and hold change is in the hash-chained audit log with its signed and optionally anchored checkpoints.

### R18. Backups and restores
Restoring a database to a point before a hold loses the hold; the next purge could then delete its content. So:
- `retention.paused = true` stops `trash.purge`, `versions.prune` and GC deletions. The restore runbook sets it before the first start. It is a manual step: a restored database carries its own older audit chain, so nothing inside it shows that it was restored.
- `rustdrive admin retention recheck` compares the database with an audit export kept elsewhere, lists holds to place again and, in release 2, raises `retain_until` from the lock dates in the locked bucket.
- The GC grace period must be at least the restore window, as [backups.md](../../../docs/ops/sharding/backups.md) says today.

Deleted content may survive in database and storage backups until they expire; the privacy page says so.

### R19. Tenant moves
- `tenant_retention`, `retention_policies`, `legal_holds` and `legal_hold_targets` are tenant tables with the `Copy` and `Rows` rules, after `nodes` (`pg/moves/manifest.rs:147`), keyed by `tenant_id` first so phase 9 can publish them with its row filter. `tests/move_manifest.rs` fails without the rules.
- A hold placed during an online move replicates like any row. During the fence it gets the usual retryable `503 tenant_moving`.
- Replication applies with `session_replication_role = replica` (`migrations/1201_events_mark_moved_in.sql:7`), so the new triggers do not judge a deletion the source already allowed.
- **Locked objects never move.** All shards share the buckets and only rows move, so there is no locked source object after cut-over. The departed purge deletes rows and stays allowed. Pending `worm.seal` jobs move with the `jobs` table.

### R20. Surfaces

| Surface | Release 1 | Release 2 |
| --- | --- | --- |
| REST | `/v1/admin/retention/policies` (+ `/preview`), `/v1/admin/legal-holds` (+ `/{id}/targets`, `/{id}/release`), `409 retained`; emptying the trash returns `kept` | version fields `retainUntil`, `retainMode`, `storageLock`; `…/versions/{id}/retention` |
| S3 | delete of a preserved file trashes it (`204`); lock headers, bypass header and a version ID other than `null` get `501`; a refusal that does reach S3 is `403 AccessDenied`, as S3 answers for locked objects | the lock API stays `501`: Rustdrive does not expose S3 versions, which that API needs |
| WebDAV | `DELETE` trashes (`204`); `retained` maps to `403` | same |
| Operator CLI | `rustdrive admin retention status\|recheck`, `admin hold list` | `admin worm verify` |
| User CLI | `retained` shown as a refusal (existing conflict exit code) | same |
| TUI, web | Admin → Retention (policies, preview, holds) | retention date on versions |
| MCP | no new tool; no existing tool deletes for good | same |
| Feed, webhooks | `version.deleted` with its reason; hold and policy events hidden | same |

Metrics, declared in the contract first: `rustdrive_retention_refusals_total{path}`, `rustdrive_versions_pruned_total`, `rustdrive_legal_holds_active`, `rustdrive_retention_paused`, `rustdrive_retention_clock_skew_seconds`; release 2: `rustdrive_worm_unsealed_seconds`, `rustdrive_worm_lock_mismatches`. No label names a tenant or a hold.

### Ports and adapters

| Port | Adapter | Used by |
| --- | --- | --- |
| `RetentionRepo` (policies, resolution, coverage checks, due versions) | `pg/retention.rs`, fake | gate, prune, purge |
| `LegalHoldRepo` (holds, targets, derived targets) | `pg/legal_holds.rs`, fake | hold use cases, tree moves |
| `LockedBlobStore` (copy in with lock, extend, read by version, delete version, list versions, lock state) | `adapters/rustfs` second client, in-memory fake | `worm.seal`, `worm.verify`, GC, reads |
| `TreeRepo`, `BlobRepo`, `EventRepo`, `JobQueue`, `SingletonLock`, `Clock` (existing) | existing | all |

## Deletion paths

Gate values: **refuse** (`409 retained`, nothing changes), **skip** (left for later), **allow** (destroys nothing preserved). "Retained" counts as "held" from release 2.

| # | Path | Where | Gate |
| --- | --- | --- | --- |
| P1 | Trash a node (REST, TUI, web, CLI sync) | `app/usecases/tree/trash.rs:38` | allow: reversible (R8) |
| P2 | S3 `DeleteObject`, `DeleteObjects` | `app/usecases/s3_multipart/delete.rs:45` | allow: P1 |
| P3 | WebDAV `DELETE` | `interfaces/webdav/src/fs/tree.rs:117` | allow: P1 |
| P4 | WebDAV safe-save merge | `app/usecases/tree/safe_save.rs:364` | no merge if either file is held; then P1 |
| P5 | Permanent delete | `app/usecases/tree/delete.rs:38` | refuse the whole subtree |
| P6 | Empty trash | `app/usecases/tree/delete.rs:64` | skip held items, report `kept` |
| P7 | Trash retention purge | `app/usecases/tree/purge.rs:93` | skip, in the query (R4) |
| P8 | Purge resuming a partial delete | `app/usecases/tree/purge.rs:124` | skip, stays `purging` (R5) |
| P9 | Delete a version | `app/usecases/versions/delete.rs:37` | refuse |
| P10 | Version pruning | new `versions.prune` | skip, in the query |
| P11 | Infected upload deleted | `app/usecases/virus_scan/mod.rs:223` | allow: quarantined (R7) |
| P12 | Stale quarantine sweep | `app/usecases/virus_scan/sweep.rs:73` | allow: quarantined |
| P13 | Undo of a creation whose relationship failed | `app/outbox/undo.rs:94` | held: keep the node, the relay retries |
| P14 | Undo of a file-request upload | `app/usecases/file_requests/upload.rs:498` | allow: quarantined |
| P15 | Crypto-shred one blob | `app/usecases/keys/shred.rs:51` | refuse if any version using it is held |
| P16 | Crypto-shred the tenant's keys | `app/usecases/keys/shred.rs:70` | refuse while anything is held |
| P17 | Rotation marks a blob whose key is gone | `app/usecases/keys/rotation.rs:189` | unreachable for held content (P16); trigger refuses |
| P18 | Blob GC | `app/content/gc/sweep.rs:190` | held versions keep the count above zero; release 2: skip locked |
| P19 | Orphan reconcile | `app/content/gc/reconcile.rs:259` | no row names the object; release 2: skip locked |
| P20 | Staging and failed-commit cleanup (simple, resumable) | `app/usecases/upload/commit.rs:204`, `app/usecases/upload/resumable.rs:491`, `app/content/staging.rs:502` and `:566` | allow: never a committed version; main bucket only |
| P21 | File-request staging cleanup | `app/usecases/file_requests/upload.rs:115`, `:209`, `:227` | allow: as P20 |
| P22 | Upload expiry | `app/usecases/upload/expiry.rs:59` | allow: as P20 |
| P23 | S3 multipart abort, completion, expiry, orphaned parts | `app/usecases/s3_multipart/mod.rs:239`, `app/usecases/s3_multipart/expiry.rs:137` | allow: as P20 |
| P24 | Departed purge after a move | `pg/moves/purge.rs:204`, `:212`, `:222` | allow: the database checks the tenant left |
| P25 | Retry of a move's copy clears the destination | `pg/moves/copy.rs:230` | allow: residency `importing` |
| P26 | Share link, grant and file-request expiry or deletion | `app/usecases/file_requests/manage.rs:178` | allow: access rows only; received files stay |
| P27 | IPFS unpin, on request and by the orphan sweep | `app/usecases/ipfs/unpin.rs:58`, `app/usecases/ipfs/sweep.rs:55` | allow: extra copy (R15) |
| P28 | Comment and annotation deletion | `app/usecases/comments/delete.rs:18`, `app/usecases/annotations/delete.rs:15` | allow: outside the hold (R7) |
| P29 | Change-feed event purge | `app/usecases/changes/purge.rs:56` | allow: audited events stay in the audit log |
| P30 | User or tenant deletion | none exists | must call the gate; triggers refuse |
| P31 | SQL by the database owner, RustFS administration, KMS key destruction | outside Rustdrive | not preventable here (R16, R17) |

**Keeping the table true.** `scripts/check_deletion_paths.py` (like `check_version_accounting.py`) finds every SQL `DELETE` on `nodes`, `versions`, `blobs`, `drives`, `tenants` and `tenant_keks`, every call of a repository or blob-store delete, `destroy` and the key-state change, and every new cascade onto those tables. Each must be registered in `scripts/deletion_paths.toml` with its row here; anything unregistered, stale or unknown fails CI. A Postgres test also drives each reachable row against held content, and deletes by raw SQL as the API role to prove the triggers.

## Risks / Trade-offs

Risk register items touched: "GDPR erasure vs. Arweave/IPFS permanence" (R10 keeps shredding as the answer and adds when it is refused) and RustFS's youth (D2: spike, conformance cases, verification).

| Risk | Mitigation |
| --- | --- |
| A mistaken policy deletes data | Preview, confirmation, 72 h delay, audit; off by default |
| Triggers slow bulk deletes | `tenant_retention` short-circuit; benchmark of a 100,000-node delete (task 2.6) |
| Held trash blocks the purge of other tenants | Excluded in the query, with a regression test (task 3.2) |
| A hold fills the tenant's quota | Operator override; the hold preview shows bytes |
| RustFS lock behaves differently than its source suggests | Spike before any release 2 code; daily `worm.verify` |
| Compliance locks the wrong data for years | Off by default, capped, typed confirmation |
| Users think ciphertext lock means readable archive | Guarantee table in `docs/retention.md` and wording in the UI |

## Migration Plan

Release 1, shard migrations `1400–1409`: tables with one `tenant_retention` row per tenant; functions and triggers; `version_prune` supporting index, built concurrently, and one behind `nodes.current_version_id`'s foreign key (1408): deleting a version read every node of the tenant without it. `1410–1419` for release 2: `versions.retain_until` and `retain_mode`, `blobs.store`, `object_version_id`, `locked_until`, `lock_mode`, all nullable or with a constant default, so no table rewrite.

An upgrade changes no behavior: there are no policies and no holds. A mixed-version fleet is safe because the triggers protect held content from older nodes, which report it as an internal error; holds should be placed after every node is upgraded. Rolling back release 1 code keeps the triggers. Release 2 cannot be rolled back once a blob lives only in the locked bucket, as older code cannot read it.

## Questions for the owner

The owner accepted every recommended answer on 2026-12-16. Whether release 2 starts is still decided after the spike (task 7.2).

1. **Erasure against preservation (R10).** Recommended: preservation wins in the software, a person lifts it with a reason.
2. **Release split (R1).** Recommended: policies and legal hold first, WORM second.
3. **Compliance mode (R12).** Recommended: build it, off until the operator enables it with a maximum.
4. **What a hold covers (R7).** Recommended: content, versions and place; comments, annotations, labels and metadata not in release 1. A user hold covers their personal drive and every version they created.
5. **Secrecy of holds (R6).** Recommended: users see only a generic refusal.
6. **Who lifts a hold (R9).** Recommended: one person with a separate permission, admins by default.
7. **Quota (R11).** Recommended: held data counts.
