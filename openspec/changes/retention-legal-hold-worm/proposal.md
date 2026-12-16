# Proposal

Backlog item "Trash and version retention policies, legal hold, WORM (RustFS object lock)" ([ROADMAP.md](../../../ROADMAP.md#backlog-not-scheduled)). A product change after phase 9, like `quotas-usage-metering`: no new phase row. It builds on phase 7's blob GC, phase 8's table manifest and tenant gate, phase 9's online move and the single version-release funnel that quotas introduced.

## Why

Rustdrive has one retention setting, `drive.trash_retention_days` (30), for the whole installation. Versions are never pruned, so a tenant pays quota for every save until someone deletes versions by hand. Nothing can stop a deletion: an organization that must preserve files for a dispute cannot, because any drive owner can empty the trash and any key administrator can shred a key. An organization that must prove records were not altered has no storage-level protection either.

## What Changes

Two releases, each useful alone. Release 2 starts only after its spike passes.

**Release 1: policies and legal hold**

- **Retention policies.** A tenant admin sets how long trash is kept and when old versions are pruned, for the tenant, a drive or a folder; the nearest one wins, field by field. Without a policy nothing changes: the trash keeps `drive.trash_retention_days` and versions are never pruned. A change that deletes sooner is previewed, confirmed and takes effect after a delay.
- **Version pruning.** A new per-shard singleton deletes versions a policy makes due. It never touches the current version, a keep-forever version or a held one.
- **Legal hold.** An authorized person places a named hold on files, folders with everything below them now or later, drives, or users. Held content cannot be deleted for good or crypto-shredded by anyone through Rustdrive, until the hold is lifted with a reason. Moving content out of a held folder does not free it. Trashing still works, because it destroys nothing.
- **One gate, enforced twice.** Every deletion path asks the same gate, and database triggers refuse the deletion if one does not. A CI check fails when code adds a deletion path that is not in the design's table.
- **S3 honesty fix.** Object-lock headers and version IDs on S3 writes and deletes are silently ignored today; they are refused with `501`.

**Release 2: WORM**

- **Minimum retention.** A policy can require that new versions are kept for N days, in `governance` mode (a privileged admin can shorten it, with a reason) or `compliance` mode (nobody can).
- **Locked storage.** Blobs under retention are copied to a separate object-lock bucket and locked until the latest date any version using them needs. The existing bucket is not changed or migrated.
- **Verification.** A job compares the stored lock dates with the database and alerts on a difference.

## Non-goals

- Legal advice, or a claim of conformity with a regulation. The documentation states what is guaranteed and by which layer.
- The S3 Object Lock API on Rustdrive's own S3 endpoint (stays `501`).
- Locking IPFS or Arweave copies, or treating them as the preserved copy.
- Preserving comments, annotations, labels and metadata documents under a hold (design R7).
- Deleting users or tenants: no such feature exists today; a future one must pass the gate (design R5).
- Export of held content (e-discovery), two-person approval, holds by search query, storage-level legal-hold flags, hold notices to custodians, automatic handling of erasure requests.
- Retention of events, audit entries and site snapshots.

## Capabilities

### New Capabilities

- `retention`: policies, their scope and precedence, defaults, who sets them, preview and delayed shortening, trash expiry and version pruning by policy, the deletion gate and its error.
- `legal-hold`: hold targets, new and moved content, placing and lifting, effect on every deletion path, confidentiality, behavior across tenant moves and restores.
- `worm-storage`: governance and compliance retention, lock dates of shared blobs, the locked bucket, sealing, garbage collection of locked objects, verification, stated guarantees.
- `web-retention`: the Admin → Retention page, and what the web app says when content is kept.

### Modified Capabilities

- `file-versions`: automatic pruning exists and respects keep-forever.
- `blob-encryption`: crypto-shredding is refused for preserved content.
- `s3-api`: object-lock headers and version IDs are refused instead of ignored; deletes of preserved files.
- `webdav-api`: deletes of preserved files.
- `tui-console`: the Admin → Retention screen.

## Impact

- `crates/domain`: `retention` module, event kinds, `drive.admin.retention` and `drive.admin.legal_hold`, `ErrorCode::Retained`.
- `crates/application`: `retention` module (gate, resolution), `usecases/retention/**`, `trash.purge` by policy, `versions.prune` and, in release 2, `worm.seal` and `worm.verify`; ports `RetentionRepo`, `LegalHoldRepo`, `LockedBlobStore`.
- `crates/adapters/postgres` (repos, manifest rules, triggers), `crates/adapters/rustfs` (locked bucket adapter), `crates/blob-conformance` (lock cases).
- Migrations: shard `1400–1409` (release 1), `1410–1419` (release 2).
- REST, OpenAPI, S3, WebDAV, operator CLI, TUI, web; `deploy/pyloros/setup.py`; `deploy/observability`; compose, Coolify and kind files for the optional locked bucket.
- Docs: `docs/retention.md` (new), operations, privacy, keys, s3, webdav, `docs/ops/gc.md`, `docs/ops/sharding/backups.md`, upgrades, architecture, ROADMAP.
