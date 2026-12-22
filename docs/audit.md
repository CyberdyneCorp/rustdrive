# Audit log

Every tenant has a tamper-evident audit log: a hash chain of entries plus checkpoints signed with an Ed25519 key held by the KMS. If anyone edits, removes or inserts an entry, verification fails and names the sequence number where it fails. The guarantee has limits; see [What verification can and cannot detect](#what-verification-can-and-cannot-detect).

## What is audited

An audit entry comes from an event that was written in the same transaction as the change and marked `audited` (decision A3). These events are always audited:

| Action | Event kind |
| --- | --- |
| Denied access (403 or 404 because of authorization) | `authz.denied` |
| An MCP tool call refused for a missing scope or permission (phase 4b) | `mcp.tool_denied` |
| Permanent deletion of a file or a version (a large folder: one `file.deleted` per part of at most 500 nodes, `partial` until the last) | `file.deleted`, `version.deleted` |
| Emptying the trash (each item also gets its `file.deleted`, `reason: trash_emptied`) | `trash.emptied` |
| Placing, extending and lifting a legal hold, also when content moves out of a held folder ([retention](retention.md#who-learns-about-a-hold)) | `legal_hold.placed`, `legal_hold.changed`, `legal_hold.released` |
| A deletion refused, or skipped, because a legal hold keeps the content | `retention.refused` |
| A quarantined upload the virus scan flagged and deleted (with the signature name) | `file.infected` |
| A quarantined upload never scanned in time, deleted by the quarantine sweep | `file.quarantine_expired` |
| Shared-drive membership changes | `drive.member_added`, `drive.member_removed` |
| Grants on files and folders, ownership transfers | `permission.added`, `permission.removed` |
| Groups and their members | `group.created`, `group.deleted`, `group.member_added`, `group.member_removed` |
| Tenant creation | `tenant.created` |
| Key rotation and crypto-shredding | `key.rotation_started`, `key.rotated`, `key.dek_shredded`, `key.kek_shredded` |
| Admin actions | `admin.job_requeued`, `admin.audit_verified`, `admin.audit_exported` |
| An operator's purge of thumbnails (hidden from the change feed) | `thumbnails.purged` |
| A file's content about to be sent to the model gateway, consent to AI processing given or withdrawn, insights deleted (all hidden from the change feed and webhooks) | `ai.content_sent`, `ai.consent_changed`, `ai.purged` |
| A broken chain found by the periodic verification (hidden from the change feed) | `audit.verify_failed` |

A use case can also mark any other event as audited (`NewEvent::audited`). For example, a change to a folder's confidential flag is a `file.updated` event marked this way. The list of kinds lives in `crates/domain/src/event.rs` (`always_audited`).

If the transaction rolls back, its event never existed, so no entry is ever written for it. If the transaction commits, exactly one entry is written for its event.

## How entries are written

1. The commit transaction inserts the event with `audited = true`. A trigger (`migrations/0101_audit_pending.sql`, `1104_audit_pending_tenant.sql`) adds the event's tenant and sequence to the `audit_pending` queue in the same transaction, so the queue row commits or rolls back with the event. Events a tenant move imported from another shard (`moved_in`), and anything inserted while `rustdrive.tenant_import` is `on` (a trigger marks those `moved_in` too), are not queued: the source shard chained them already.
2. A singleton **audit writer** (the `audit.writer` lock; one node in the cluster holds it) reads the committed queue rows in sequence order, in batches of 500. For each event it appends the next entry of that tenant's chain. It deletes the batch's queue rows in the transaction that appends the entries.
3. After each batch the writer signs the checkpoints that are due (see below).

The queue holds only events that are not chained yet, so a tick costs O(pending events), not O(history). No cursor can move past an event. Suppose one transaction gets a lower event sequence but commits later than another. Its queue row becomes visible when it commits, and the next tick chains it.

The writer copies the event kind into the entry's `action` as stored. An event kind this build does not know is chained like any other; for example, a newer node may write one during a rolling upgrade. A payload that is not a JSON object is kept under `"value"`. One unusual event therefore never blocks the chain of every tenant.

### Entry hash

```
entry_hash = SHA-256(prev_hash ‖ JCS(entry))
```

- `JCS` is RFC 8785 canonical JSON. It covers every entry field except the two hashes: `tenant`, `seq`, `eventSeq`, `actor`, `action`, `target`, `payload` and `at` (RFC 3339, UTC).
- `prev_hash` is the `entry_hash` of the previous entry. The first entry of a tenant uses 32 zero bytes.
- `seq` counts 1, 2, 3, ... per tenant, with no gaps.
- `target` is `node:<id>`, `drive:<id>`, or for a denial `<target_kind>:<target>` taken from the payload.

### Checkpoints

The writer signs a tenant's chain head after `audit.checkpoint_every_entries` new entries, or once the oldest unsigned entry is `audit.checkpoint_every_seconds` old, whichever comes first. It checks this after every batch, so a tenant never has more than `checkpoint_every_entries + 500` unsigned entries. It signs with the KMS key `kms.signing_key_id` (Ed25519; with Vault, a transit key of type `ed25519`). The signed message is:

```
"rustdrive-audit-checkpoint-v1" ‖ tenant UUID (16 bytes) ‖ seq (8 bytes, big-endian) ‖ entry_hash
```

A checkpoint stores the sequence, the entry hash, the signature and the key name. Someone who edits an entry and recomputes every later hash cannot forge the signature of a later checkpoint. They can delete those checkpoints, so verification also requires checkpoint coverage (see [Verifying](#verifying)).

When you rotate the signing key, add the old `kms.signing_key_id` to `audit.retired_signing_key_ids` and keep the old key's public half in the KMS. Otherwise checkpoints signed with it fail verification.

## Database roles

Migration `0100_audit_roles.sql` creates two group roles if they do not exist yet. It also adds triggers, because grants do not bind a table owner or a superuser.

| Role | May |
| --- | --- |
| `rustdrive_api` | Read and write the drive tables, including tables added by later migrations. Read `audit_log` and `audit_checkpoints`; no other access to them. |
| `rustdrive_audit_writer` | Read `events` and `tenants`. Read and insert into `audit_log` and `audit_checkpoints`. Read and delete `audit_pending`. |

`rustdrive_api` has no access to `audit_pending`; the queue trigger runs with its owner's rights.

The catalog database (phase 8) has the same model: catalog migration `1153_catalog_roles.sql` creates `rustdrive_api` if missing and grants it read and write on every table of schema `rustdrive_catalog`, later ones included, and read-only access to the catalog's `_sqlx_migrations`.

The triggers fire for every role, the owner and superusers included:

- Only members of `rustdrive_audit_writer` (and superusers) may insert into the audit tables.
- Each new entry must follow its tenant's previous entry, and its `prev_hash` must equal that entry's hash.
- `UPDATE`, `DELETE` and `TRUNCATE` on the audit tables fail. The one exception is the purge of a tenant that left the shard (phase 8, see [Tenant moves](#tenant-moves)): a `DELETE` passes only inside `rustdrive_purge_departed_audit`, for a tenant that left the shard longer than the retention ago or that the shard never served.

The triggers do not stop the table owner or a superuser for good. Either can run `ALTER TABLE ... DISABLE TRIGGER` and then rewrite or delete rows. The database therefore protects the log only from roles that do not own it. Against the owner, only the signed checkpoints help (see below).

Production setup:

- Run the migrations under a separate schema-owner credential: `rustdrive migrate` with `RUSTDRIVE_DATABASE__URL` set to the owner login. Do not use `serve --migrate-on-start` with the API credential. Migrations run over `database.url`, so the API login would become the owner. Grants would no longer bind it, and it could disable the triggers.
- Grant `rustdrive_api` to the login used in `database.url`, and `rustdrive_audit_writer` to a separate login used in `database.audit_url`. Only the audit writer gets the second credential.
- Keep the owner credential off every running node.

In development, `database.audit_url` defaults to `database.url`, and the compose superuser can do everything.

A migration user without `CREATEROLE` needs the two roles created beforehand:

```sql
CREATE ROLE rustdrive_api NOLOGIN;
CREATE ROLE rustdrive_audit_writer NOLOGIN;
```

## Verifying

Verification recomputes every hash and checks that each entry links to the one before it. It checks every checkpoint:

- the hash must match the entry
- the key must be `kms.signing_key_id` or one of `audit.retired_signing_key_ids`; any other key name stored in the database is never sent to the KMS
- the signature must be valid under the public key the KMS reports for that key

Verification also requires checkpoint coverage, within the bounds the writer keeps:

- at most `audit.checkpoint_every_entries + 500` entries after the newest checkpoint
- no entry after the newest checkpoint older than `audit.checkpoint_every_seconds` plus 5 minutes of grace (by the entry's `at`)

It reports the first sequence that fails:

- an entry whose content no longer matches its hash: that entry
- an entry whose `prev_hash` does not match its predecessor (the predecessor was rewritten and rehashed): that entry
- a missing entry (a gap): the missing sequence
- a checkpoint with a bad signature, an untrusted key or a hash that does not match: the checkpoint's sequence
- a checkpoint beyond the last entry (the tail was removed): the first missing sequence
- too many entries after the newest checkpoint: the first entry after it
- an entry after the newest checkpoint that is too old: that entry

The coverage check also fails while the writer is down long enough to leave entries unsigned. This is deliberate, because those entries are not protected yet. It passes again once the writer has caught up.

With `--from <seq>` (or `"from"` in the API), verification starts there. The entry before `from` anchors the first link, and the newest checkpoint before `from` counts as coverage. Earlier entries and checkpoints are not checked.

### What verification can and cannot detect

A holder of the API or audit-writer credentials cannot change or remove an entry: the database refuses. The owner or a superuser can disable the triggers. Verification then still detects:

- an edit to any entry at or before a surviving checkpoint (the checkpoint's hash or a link fails)
- a rehash after deleting the later checkpoints, unless the rewritten part stays within the coverage bounds: otherwise the unsigned tail is too long or too old
- a removed tail whose checkpoint survived

It cannot detect:

- a rewrite of the newest unsigned entries: at most `checkpoint_every_entries + 500` of them, and only within the age bound, which the rewriter can stretch by changing their `at`
- a truncation that removes the newest entries together with their checkpoints

To close these gaps, publish checkpoints outside the database: turn on [anchoring](#anchoring-checkpoints-on-arweave), which does this on Arweave, or export them regularly to write-once storage and compare the newest published checkpoint with the database. A checkpoint published outside the database pins every entry up to it, whatever later happens to the database.

### Command line

```
rustdrive admin audit verify --tenant <org> [--from <seq>] [--anchors | --no-anchors]
```

`--tenant` takes the organization ID (or the tenant UUID). The command reads through `database.url` (with several shards, through the `url` of the shard the catalog places the tenant on) and the KMS from the configuration. An intact chain prints the following and exits 0:

```
audit chain of tenant org-acme: OK
entries checked: 1204 (through seq 1204)
checkpoints checked: 2
```

A tampered chain prints the following, writes `rustdrive: audit chain verification failed at seq 734` to stderr and exits 1:

```
audit chain of tenant org-acme: FAILED at seq 734
reason: entry hash does not match its content
entries checked: 733 (through seq 733)
checkpoints checked: 0
```

When the anchor step runs (see [Verifying anchors](#verifying-anchors)), the report gains an `anchors` line. Anchors that all match:

```
audit chain of tenant org-acme: OK
entries checked: 1204 (through seq 1204)
checkpoints checked: 2
anchors: OK (2 checked)
```

An anchor that no longer matches its local checkpoint exits 1 and writes `rustdrive: audit anchor verification failed at seq 1000` to stderr:

```
audit chain of tenant org-acme: OK
entries checked: 1204 (through seq 1204)
checkpoints checked: 2
anchors: FAILED (2 checked); not matching their checkpoint: seq 1000
```

Anchors that could not be checked (the gateway cannot be reached, `arweave.mode` is `off`, or `arweave.wallet_address` is not set) are neither a pass nor a failure. The command exits 3:

```
audit chain of tenant org-acme: OK
entries checked: 1204 (through seq 1204)
checkpoints checked: 2
anchors: UNCHECKED (Arweave gateway unreachable, arweave.mode off, or no wallet address)
```

Exit status: 0 when everything checked passed; 1 on any chain, checkpoint or anchor failure (a failed chain skips the anchor step); 3 when the chain passed but the anchors are unchecked. A unit test in `crates/bin/rustdrive/src/admin/audit.rs` checks that these outputs match this document.

### API

Each audit endpoint needs the `rustdrive:admin` scope and the `drive.admin.audit` permission. A caller without the permission gets 403 `forbidden`, and the denial is audited.

| Endpoint | Returns |
| --- | --- |
| `GET /v1/admin/audit?from=&pageSize=&pageToken=` | One page of the caller's tenant's entries in sequence order (`AuditPage`) |
| `GET /v1/admin/audit/export?from=` | Every entry from `from` as JSON Lines (`application/jsonl`): one `AuditEntry` object per line, with `seq`, `prevHash` and `entryHash` in hex. The response is streamed page by page, and an error mid-way cuts the body off. |
| `POST /v1/admin/audit/verify` with `{"from": 1, "anchors": true}` | `VerifyAuditReport`: `ok`, `entriesChecked`, `checkpointsChecked`, `checkedThrough`, `firstFailedSeq`, `reason`, and `anchors` (`status` `ok`/`failed`/`unchecked`, `checked`, `mismatched`, `missing`) when the anchor step ran. `anchors` in the request works like `--anchors`/`--no-anchors`; omitted, the step runs when anchoring is enabled. A failed anchor step makes `ok` false; an unchecked one leaves `ok` to the chain. |
| `GET /v1/admin/audit/anchoring?pageSize=&pageToken=` | The anchoring setting and one page of the tenant's anchors, newest first (needs the admin role too) |
| `PUT /v1/admin/audit/anchoring` with `{"enabled": true, "intervalMinutes": 60}` | Changes the setting (needs the admin role too); audited as `audit.anchoring_updated` |

Legal holds are confidential ([retention](retention.md#who-learns-about-a-hold)). A caller without `drive.admin.legal_hold` gets the entries about them, in the list and in the export, with `action: "restricted"`, no actor, no target and an empty payload; `seq`, the hashes and `at` stay, so the chain's links can still be followed. Verifying checks every entry for every caller. For a copy that can restore lost holds, export with the permission ([recheck after a restore](ops/sharding/backups.md#legal-holds-after-a-restore)).

Verify and export write `admin.audit_verified` and `admin.audit_exported` entries themselves.

### Periodic verification

The `audit.verify` singleton runs every 15 minutes on the `worker` role (phase 7, decision S14). It verifies each tenant's chain the way `audit verify --from` does, starting after the position its previous run recorded in `audit_verify_progress`, so a run reads only what was appended since. Anchors are not checked: that needs a gateway round trip, so it stays in `audit verify`.

- **Position.** The position is the newest verified entry that a signed checkpoint covers, with that entry's hash. Entries not yet signed are verified again on every run until a checkpoint covers them, so the coverage bounds keep applying to them. Each run starts at the position: the entry there must still exist with the recorded hash, a checkpoint at it must sign that hash, and the run re-checks the entry's hash and the checkpoint's signature. An edit or deletion of that entry fails at its sequence, and so does a position moved in the table to a forged entry, which nobody without the signing key can sign. The table lives outside the append-only audit tables and is written by the API role (`database.url`), which can therefore also change it. It survives restarts and leader changes; deleting a tenant's row makes the next run verify that chain from the start.
- **Full sweeps.** An incremental run does not read the entries before the position again. A full sweep does: it verifies every chain from sequence 1 on the first run of each new holder (a restart or a leader change) and then once every 24 hours. An edit before the position is therefore counted by the next full sweep, not by the next run; in between, `rustdrive admin audit verify` and the anchors find it.
- **Errors.** A tenant whose run ends in an error rather than a verdict (an unreachable KMS, an unreadable row) is logged as `audit chain could not be verified` with the tenant and the error, and the run goes on with the next tenant. The run then fails with the first such error.
- **Failures.** A failed run never moves the position. Each failed run increments `rustdrive_audit_verify_failures_total{reason}` and logs `audit chain verification failed` with the tenant, sequence, reason and the verifier's explanation. The reasons are `hash` (an entry's content no longer matches its hash, or a verified entry changed), `link` (an entry does not link to its predecessor), `missing` (a gap, a checkpoint beyond the head, or a verified entry deleted), `checkpoint` (a checkpoint that does not match its entry, names an untrusted key or does not verify, or a position no checkpoint signs), `coverage` (too many or too old entries without a checkpoint, as when the writer stopped signing) and `other`. Every reason is exported at 0 from start-up, so the alert on its increase works before the first failure.
- **Read replica.** With `database.replica_url` set, each tenant's chain is read on the replica first (task 1.9). The chain is append-only and a replica only lags, so a run that passes there has verified a prefix of the primary's chain, and the position it records is one the primary holds too. A failure or an error on the replica is not believed: the tenant is verified again on the primary, and only the primary's verdict is counted or recorded. Replication lag (a replica that has not yet replayed the recorded position) therefore never raises a failure; it only means the primary serves that run. The progress rows and `audit.verify_failed` events are always written on the primary.
- **Event.** The first run that finds a given failure (sequence and reason) also writes an `audit.verify_failed` event naming the sequence (`seq`), the reason and the explanation (`detail`). It is hidden from the change feed and always audited, so it lands in the tenant's own chain. Later runs that find the same failure count it again (the alert keeps firing while the chain is broken) but write no new event. A `coverage` failure clears by itself once the writer signs again; the other failures stay until an operator has investigated, with `rustdrive admin audit verify --tenant <org>` reporting the whole chain.

## Anchoring checkpoints on Arweave

Anchoring publishes each tenant's newest signed checkpoint on Arweave, outside the database, so a rewrite that also replaces the checkpoints is still detected (phase 6, decisions C13 and C14). It needs `arweave.mode` other than `off` and credits for the tenant (`rustdrive admin credits grant`).

A tenant admin with `drive.admin.audit` turns it on with `PUT /v1/admin/audit/anchoring` (`enabled`, `intervalMinutes` from 15 to 10080, default 60). Each change writes an `audit.anchoring_updated` entry. Without the permission or the admin role the answer is 403 and the setting stays.

### What is anchored

- The `audit.anchor_scan` singleton runs every minute on the `worker` role. For each tenant with anchoring enabled, once `interval_minutes` have passed since its newest anchor was made (uploaded, skipped or failed), it queues one `audit.anchor` job for the newest checkpoint (deduplicated by sequence). A tenant gets at most one anchor per interval. An anchor whose polls stopped (their job dead-lettered) is polled again by the next scan.
- The job reserves the estimated price (the gateway's price plus `arweave.price_margin_percent`) from the tenant's credits and uploads one JSON data item: `{tenant, seq, headHash, signature, kmsKeyId, at}`, with the head hash and signature in hex. It holds no entry content: no actor, target or payload. Its tags are `App-Name: Rustdrive`, `Type: audit-checkpoint`, `Tenant` and `Seq`, and the installation wallet signs it.
- The job then polls the gateway every `arweave.poll_interval_seconds`. At `arweave.confirmations` the anchor is `confirmed` and the reservation settled; not confirmed within `arweave.confirm_window_hours` of its submission, it is `failed` and refunded. A failed anchor is not retried: the next checkpoint is anchored instead.
- A tenant without enough credits gets `skipped_no_credits` and nothing is uploaded; the scan tries again an interval later. A skipped anchor's `submittedAt` is when it was skipped, and an anchor that failed before its upload records when it failed there.

The anchors are recorded in `audit_anchors` (state, item ID, bundle, cost and times), shown by `GET /v1/admin/audit/anchoring`. The checkpoints stay append-only and the audit writer does not change: `audit_anchors` is a separate table written by the API role, with no foreign key into the audit tables.

### Verifying anchors

The anchor step of `audit verify` runs when `--anchors` (or `"anchors": true`) is given, or by default when the tenant has anchoring enabled; `--no-anchors` skips it. It does not trust `audit_anchors`: it finds the tenant's anchors on the gateway by GraphQL, by the `App-Name`, `Type` and `Tenant` tags and the installation wallet (`arweave.wallet_address`) as owner. So deleting the local rows hides nothing. Then:

- each anchor found must equal the anchor of the local checkpoint of its `Seq` (same head hash, signature, key and time); a rewritten or deleted checkpoint, or an anchor without a valid `Seq`, is reported in `mismatched` with its sequence
- each anchor `audit_anchors` records as confirmed must be returned by the gateway; one that is not is reported in `missing`
- a gateway that cannot be reached or answers wrongly, `arweave.mode` set to `off`, or no wallet address makes the step `unchecked`; a gateway that fails part-way still fails the step when an anchor compared before the error did not match (nothing is reported `missing` then)

An anchor pins its checkpoint, and so every entry up to it, as long as the wallet's key is not in the rewriter's hands: anyone holding the installation wallet could publish forged anchors. Keep `arweave.wallet_file` on the `worker` nodes only.

## Tenant moves

A tenant moved to another shard (phase 8, `rustdrive admin tenant move`; see [sharding](ops/sharding/README.md)) takes its audit chain along unchanged, so every hash, checkpoint and Arweave anchor verifies on the new shard exactly as it did on the old one.

- **Numbers are kept.** The entry hash covers `eventSeq`, so a move never renumbers: events keep their sequence numbers on the destination (`events` and `audit_log` are keyed by tenant and sequence, migrations 1100–1104), and the destination's sequence is advanced past every copied number, so the tenant's next event and entry follow its last ones.
- **Nothing is chained twice.** Before the copy the move drains the source: the source's audit writer chains every queued event of the tenant (it keeps doing so while the tenant is fenced). Copied events are marked `moved_in`, and the enqueue trigger skips them, so the destination's writer never chains them again.
- **The chain is copied through the audit role.** The entries and checkpoints are inserted with the destination's `database.shards.<id>.audit_url` credential (`rustdrive_audit_writer`), entries in chain order, with every trigger active: the link trigger re-checks each entry against its predecessor as it arrives, and a copy whose chain does not link is refused and rolled back.
- **Verified before cut-over.** The move compares every copied table on both shards, row count and an order-independent checksum of the rows (`rustdrive_move_checksum`, migration 1120), and verifies the chain on the destination from entry 1 with the same head, checkpoints and anchors as the source. A missing or altered entry changes the checksum of `audit_log` and aborts the move with a report naming the table. After cut-over the destination appends a `tenant.moved` entry naming both shards, chained after every entry the source made.
- **The source copy is purged after the retention.** The source keeps the tenant's rows, inert behind the gate, for `move.source_retention_hours` (24 h by default); then the per-shard `tenants.departed_purge` singleton deletes them in batches of `move.copy_batch_rows`. Audit rows go through `rustdrive_purge_departed_audit(tenant, retention, limit)` (migration 1122), a definer function granted to `rustdrive_api`. It refuses (SQLSTATE 42501) unless the tenant is `departed` or `importing` on that shard and either the shard never served it (the partial copy of an aborted move; the chain lives on the source) or it left longer than the retention ago, and never less than an hour ago whatever retention the caller passes. The `DELETE` triggers let a row through only inside that function and only for such a tenant, and the API role still has no `DELETE` privilege on the audit tables.
- **The residency behind the purge cannot be faked.** `rustdrive_api` writes `tenant_residency` (the mover changes residency with it), so migration 1121 guards the table with a trigger that binds every role but the owner and superusers: only the transitions a move makes (`importing` → `active` or `departed`, `active` → `fenced`, `fenced` → `active` or `departed`, `departed` → `importing`), new rows only `importing` or `active`, no row ever deleted, and the facts the purge reads, whether the shard ever served the tenant and when it left, recorded by the database (`ever_served`, `departed_at`, `changed_at`), never by the caller. A role that drives the legal transitions can make a tenant depart, as a move does, but its chain then survives the retention. One consequence: a tenant cannot move back onto a shard it left less than the retention ago; the copy refuses (409) until the old chain may go.

### Online moves

An online move (phase 9, `--mode online`; see [online moves](ops/sharding/online-moves.md)) replicates the chain with PostgreSQL logical replication while the tenant keeps writing, so the chain arrives through the subscription's apply worker instead of the audit role's copy, and the checksum under the fence is replaced, for a large tenant, by three passes (`--verify incremental`; `--verify full`, and every tenant whose full check fits under a second, keep the phase-8 checksum under the fence and skip passes 1 and 3):

- **Pass 1, before the fence.** Every replicated table, `audit_log` included, is compared in chunks of `move.online.verify_chunk_rows` rows in key order, each chunk's count and digest computed exactly as `rustdrive_move_checksum` does, so a chunk spanning a whole table has the table's checksum. A chunk that differs is compared again later; one that still differs after three comparisons made with the destination caught up to the source's position read after the chunk (and the source chunk unchanged) means a change that never arrived (a wrong filter), and the move aborts before fencing. Pass 1 records the source's audit head and `verified_seq`, the last event sequence it compared.
- **Pass 2, under the fence.** Row counts of every table; every row the apply wrote after pass 1 (the destination's applied-key log, keys only) compared with the source row by row; the audit heads equal on both shards and the destination's tail after pass 1's head equal to the source's row by row (count and digest of every column, `entry_hash` and `prev_hash` included), so the destination holds the source's entries, whose links the source's trigger checked as they were appended; no event that is not `moved_in` on the destination above `verified_seq`, or above the lowest event applied since pass 1 started when that is lower (sequence order is not commit order, so an event numbered below `verified_seq` can still arrive; the replica trigger marks every applied event, so the destination's writer never chains it again); and every pass-1 chunk still unresolved compared again exactly. Any difference aborts the move naming the table. The move does not re-verify the chain's hashes: under the subscription's replica role the destination's link triggers do not fire. `rustdrive admin audit verify --tenant <id>` after the move (and the periodic verifier) does.
- **Pass 3, after cut-over.** The destination's snapshot is exported at cut-over (before the tenant writes there) and compared table by table with the departed source, `rustdrive_move_checksum` on both, within `move.online.post_verify_timeout_seconds`. A difference records `mismatch` with the tables, counts `rustdrive_tenant_move_post_verify_total{result="mismatch"}` and holds the source rows: the departed purge leaves them, the move does not finish and the tenant cannot move again until an operator repairs the destination and runs `rustdrive admin tenant move-release-source --org <org>`. A pass that cannot finish (the snapshot gone with the node that held it, or its time up) records `incomplete`.

The source's audit rows stay behind the gate exactly as after a fenced move, and are purged only through `rustdrive_purge_departed_audit` once the retention has passed and nothing holds them.

What the move cannot protect against is the same as without it: an owner or superuser of either shard can disable the triggers. The checkpoints and anchors verify on the destination as before, so a rewrite there is detected the same way.

## Tests

- `crates/application/src/audit/tests.rs` uses the in-memory fakes. It covers: contiguous chains under four concurrent writers sharing one `SingletonLock`; late commits; the checkpoint policy and signing after every batch; Ed25519 signature checks; tamper, rehash, forged-signature, untrusted-key and removed-tail detection; a rewrite that drops the later checkpoints; the coverage bounds by count and by age; and 403 plus the audited denial without `drive.admin.audit`.
- `crates/adapters/postgres/tests/audit.rs` needs `RUSTDRIVE_TEST_DATABASE_URL`. It covers: concurrent writers against PostgreSQL and the drained queue; the API role's `INSERT`/`UPDATE`/`DELETE` refused, with no access to the queue; updates refused even to the owner while the triggers are on; the trigger refusing gaps and broken links; a row edited in the database failing verification at its sequence; a rehashed rewrite without its checkpoints failing verification; an unknown event kind not stalling the writer; and a rolled-back audited action leaving no entry.
- `crates/interfaces/http/tests/admin_audit.rs` covers the endpoints, JSONL export and 403.
- Online moves: `crates/application/src/tenancy/moves/online/verify_tests.rs` (fakes: the three passes, a chunk retried until it matches, a wrong filter and a missing table aborting pass 1, an event up to `verified_seq` not `moved_in` and a replication failure while pass 1 walks aborting it, an altered applied row, an event not `moved_in` above `verified_seq` and a late event below it failing pass 2, a suppressed change failing pass 3 and holding the source past the retention until released, `incomplete` on a lost snapshot or timeout, full verification skipping passes 1 and 3) and `crates/adapters/postgres/tests/online_verify.rs` (`RUSTDRIVE_TEST_DATABASE_URL` for the chunk, row, `moved_in` and snapshot reads; the logical pair of `scripts/pg_logical_pair.sh` for online moves verified end to end, writes going through the tenant gate).
- Periodic verification: `crates/application/src/audit/periodic_tests.rs` (incremental runs from the recorded position, an edit before it not re-read until the daily full sweep or a new holder's first run, an edit of the verified entry, a position moved to a rewritten or unsigned entry or backed by a forged checkpoint, a checkpoint committed during a run not taken as the position unverified, hash, link and coverage failures, one event per failure, an unreadable tenant not stopping the others, a lost lock, and every verifier failure path driven through the real verifier and mapped to its reason), `crates/adapters/postgres/tests/audit_verify.rs` (the progress rows and the API role's grant; a row rewritten in the database counting a `hash` failure and writing `audit.verify_failed`; progress surviving a restart and a later process's full sweep finding an edit before it; a position rewritten in the table to an unsigned entry counting a `checkpoint` failure; with `deploy/compose.replica.yaml`, every chain verified through the two-second replica, the primary deciding while the replica is behind) and `crates/bin/rustdrive/src/wiring/audit_verify.rs` (registration and the counter's series).
- Tenant moves: `crates/adapters/postgres/tests/tenant_copy.rs` (a tenant with a row in every table copied between two databases with the production roles: equal counts and checksums, the chain verifying on the destination with the source's head and both checkpoints, a rewritten link on the source refused by the destination's link trigger, a missing entry failing the `audit_log` checksum) and `crates/adapters/postgres/tests/departed_purge.rs` (rows kept during the retention and deleted after it; the API role refused, 42501, when it deletes audit rows of a tenant the shard serves or calls the purge function for one; the owner refused by the trigger without the purge function).
- The isolation sweep's tenant across a move: `crates/client/tests/tenant_isolation/copy.rs` (tenant A as the two-shard sweep seeds it, through the API and with a row of every kind, copied to the other shard: equal counts and checksums in every table, the same chain head, and its next event numbered past every copied one).
- Anchoring: `crates/application/src/audit/anchors/tests.rs` (the anchor's content and the comparison), `crates/application/src/usecases/anchoring/tests.rs` (the setting, the scan's interval, uploads, confirmation, credits skipped, settled and refunded, against the fakes), `crates/adapters/postgres/tests/anchoring.rs` (the repositories, an anchor verified against the real audit tables, the local rows deleted, and a checkpoint rewritten by the table owner with the triggers disabled failing at its sequence) and `crates/interfaces/http/tests/anchoring.rs` (the routes, 403, the audited change and the verify report).
