# Audit log

Every tenant has a tamper-evident audit log: a hash chain of entries plus checkpoints signed with an Ed25519 key held by the KMS. If anyone edits, removes or inserts an entry, verification fails and names the sequence number where it fails. The guarantee has limits; see [What verification can and cannot detect](#what-verification-can-and-cannot-detect).

## What is audited

An audit entry comes from an event that was written in the same transaction as the change and marked `audited` (decision A3). These events are always audited:

| Action | Event kind |
| --- | --- |
| Denied access (403 or 404 because of authorization) | `authz.denied` |
| An MCP tool call refused for a missing scope or permission (phase 4b) | `mcp.tool_denied` |
| Permanent deletion of a file or a version | `file.deleted`, `version.deleted` |
| Emptying the trash | `trash.emptied` |
| A quarantined upload the virus scan flagged and deleted (with the signature name) | `file.infected` |
| A quarantined upload never scanned in time, deleted by the quarantine sweep | `file.quarantine_expired` |
| Shared-drive membership changes | `drive.member_added`, `drive.member_removed` |
| Grants on files and folders, ownership transfers | `permission.added`, `permission.removed` |
| Groups and their members | `group.created`, `group.deleted`, `group.member_added`, `group.member_removed` |
| Tenant creation | `tenant.created` |
| Key rotation and crypto-shredding | `key.rotation_started`, `key.rotated`, `key.dek_shredded`, `key.kek_shredded` |
| Admin actions | `admin.job_requeued`, `admin.audit_verified`, `admin.audit_exported` |

A use case can also mark any other event as audited (`NewEvent::audited`). For example, a change to a folder's confidential flag is a `file.updated` event marked this way. The list of kinds lives in `crates/domain/src/event.rs` (`always_audited`).

If the transaction rolls back, its event never existed, so no entry is ever written for it. If the transaction commits, exactly one entry is written for its event.

## How entries are written

1. The commit transaction inserts the event with `audited = true`. A trigger (`migrations/0101_audit_pending.sql`) adds the event's sequence to the `audit_pending` queue in the same transaction, so the queue row commits or rolls back with the event.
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

The triggers fire for every role, the owner and superusers included:

- Only members of `rustdrive_audit_writer` (and superusers) may insert into the audit tables.
- Each new entry must follow its tenant's previous entry, and its `prev_hash` must equal that entry's hash.
- `UPDATE`, `DELETE` and `TRUNCATE` on the audit tables fail.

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

To close these gaps, publish checkpoints outside the database. For example, export them regularly to write-once storage, and compare the newest published checkpoint with the database. A checkpoint published outside the database pins every entry up to it, whatever later happens to the database.

### Command line

```
rustdrive admin audit verify --tenant <org> [--from <seq>]
```

`--tenant` takes the organization ID (or the tenant UUID). The command reads through `database.url` and the KMS from the configuration. An intact chain prints the following and exits 0:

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

A unit test in `crates/bin/rustdrive/src/admin/audit.rs` checks that both outputs match this document.

### API

Each audit endpoint needs the `rustdrive:admin` scope and the `drive.admin.audit` permission. A caller without the permission gets 403 `forbidden`, and the denial is audited.

| Endpoint | Returns |
| --- | --- |
| `GET /v1/admin/audit?from=&pageSize=&pageToken=` | One page of the caller's tenant's entries in sequence order (`AuditPage`) |
| `GET /v1/admin/audit/export?from=` | Every entry from `from` as JSON Lines (`application/jsonl`): one `AuditEntry` object per line, with `seq`, `prevHash` and `entryHash` in hex. The response is streamed page by page, and an error mid-way cuts the body off. |
| `POST /v1/admin/audit/verify` with `{"from": 1}` | `VerifyAuditReport`: `ok`, `entriesChecked`, `checkpointsChecked`, `checkedThrough`, `firstFailedSeq`, `reason` |

Verify and export write `admin.audit_verified` and `admin.audit_exported` entries themselves.

## Tests

- `crates/application/src/audit/tests.rs` uses the in-memory fakes. It covers: contiguous chains under four concurrent writers sharing one `SingletonLock`; late commits; the checkpoint policy and signing after every batch; Ed25519 signature checks; tamper, rehash, forged-signature, untrusted-key and removed-tail detection; a rewrite that drops the later checkpoints; the coverage bounds by count and by age; and 403 plus the audited denial without `drive.admin.audit`.
- `crates/adapters/postgres/tests/audit.rs` needs `RUSTDRIVE_TEST_DATABASE_URL`. It covers: concurrent writers against PostgreSQL and the drained queue; the API role's `INSERT`/`UPDATE`/`DELETE` refused, with no access to the queue; updates refused even to the owner while the triggers are on; the trigger refusing gaps and broken links; a row edited in the database failing verification at its sequence; a rehashed rewrite without its checkpoints failing verification; an unknown event kind not stalling the writer; and a rolled-back audited action leaving no entry.
- `crates/interfaces/http/tests/admin_audit.rs` covers the endpoints, JSONL export and 403.
