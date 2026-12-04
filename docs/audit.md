# Audit log

Every tenant has a tamper-evident audit log: a hash chain of entries plus checkpoints signed with an Ed25519 key held by the KMS. If anyone edits, removes or inserts an entry, verification fails and names the sequence number where it fails.

## What is audited

An audit entry comes from an event that was written in the same transaction as the change and marked `audited` (decision A3). These events are always audited:

| Action | Event kind |
| --- | --- |
| Denied access (403 or 404 because of authorization) | `authz.denied` |
| Permanent deletion of a file or a version | `file.deleted`, `version.deleted` |
| Emptying the trash | `trash.emptied` |
| Shared-drive membership changes | `drive.member_added`, `drive.member_removed` |
| Tenant creation | `tenant.created` |
| Key rotation and crypto-shredding | `key.rotation_started`, `key.rotated`, `key.dek_shredded`, `key.kek_shredded` |
| Admin actions | `admin.job_requeued`, `admin.audit_verified`, `admin.audit_exported` |

A use case can also mark any other event as audited (`NewEvent::audited`). For example, a change to a folder's confidential flag is a `file.updated` event marked this way. The list of kinds lives in `crates/domain/src/event.rs` (`always_audited`).

If the transaction rolls back, its event never existed, so no entry is ever written for it. If the transaction commits, exactly one entry is written for its event.

## How entries are written

1. The commit transaction inserts the event with `audited = true`.
2. A singleton **audit writer** (the `audit.writer` lock; one node in the cluster holds it) reads audited events that are committed but not yet chained, in sequence order. For each event it appends the next entry of that tenant's chain.
3. The writer also signs checkpoints (see below).

The writer finds unchained events with an anti-join on `audit_log.event_seq`. It does not keep a cursor that could move past them. Suppose one transaction gets a lower event sequence but commits later than another. Its event is chained on the next tick and is never skipped.

### Entry hash

```
entry_hash = SHA-256(prev_hash ‖ JCS(entry))
```

- `JCS` is RFC 8785 canonical JSON. It covers every entry field except the two hashes: `tenant`, `seq`, `eventSeq`, `actor`, `action`, `target`, `payload` and `at` (RFC 3339, UTC).
- `prev_hash` is the `entry_hash` of the previous entry. The first entry of a tenant uses 32 zero bytes.
- `seq` counts 1, 2, 3, ... per tenant, with no gaps.
- `target` is `node:<id>`, `drive:<id>`, or for a denial `<target_kind>:<target>` taken from the payload.

### Checkpoints

The writer signs a tenant's chain head after `audit.checkpoint_every_entries` new entries, or once the oldest unsigned entry is `audit.checkpoint_every_seconds` old, whichever comes first. It signs with the KMS key `kms.signing_key_id` (Ed25519; with Vault, a transit key of type `ed25519`). The signed message is:

```
"rustdrive-audit-checkpoint-v1" ‖ tenant UUID (16 bytes) ‖ seq (8 bytes, big-endian) ‖ entry_hash
```

A checkpoint stores the sequence, the entry hash, the signature and the key name. A checkpoint is what exposes rewriting: someone who edits an entry and recomputes every later hash still cannot forge the signature.

## Database roles

Migration `0100_audit_roles.sql` creates two group roles if they do not exist yet. It also adds triggers, because grants do not bind a table owner or a superuser.

| Role | May |
| --- | --- |
| `rustdrive_api` | Read and write the drive tables, including tables added by later migrations. Read `audit_log` and `audit_checkpoints`; no other access to them. |
| `rustdrive_audit_writer` | Read `events` and `tenants`. Read and insert into `audit_log` and `audit_checkpoints`. |

The triggers apply to every role, the owner and superusers included:

- Only members of `rustdrive_audit_writer` (and superusers) may insert into the audit tables.
- Each new entry must follow its tenant's previous entry, and its `prev_hash` must equal that entry's hash.
- `UPDATE`, `DELETE` and `TRUNCATE` on the audit tables always fail.

Production setup: migrate as the schema owner. Grant `rustdrive_api` to the login used in `database.url`, and `rustdrive_audit_writer` to a separate login used in `database.audit_url`. Only the audit writer gets the second credential. In development, `database.audit_url` defaults to `database.url`, and the compose superuser can do both.

A migration user without `CREATEROLE` needs the two roles created beforehand:

```sql
CREATE ROLE rustdrive_api NOLOGIN;
CREATE ROLE rustdrive_audit_writer NOLOGIN;
```

## Verifying

Verification recomputes every hash and checks that each entry links to the one before it. It checks every checkpoint: the hash must match the entry, and the signature must be valid under the public key the KMS reports for `kms_key_id`. It reports the first sequence that fails:

- an entry whose content no longer matches its hash: that entry
- an entry whose `prev_hash` does not match its predecessor (the predecessor was rewritten and rehashed): that entry
- a missing entry (a gap): the missing sequence
- a checkpoint with a bad signature or a hash that does not match: the checkpoint's sequence
- a checkpoint beyond the last entry (the tail was removed): the first missing sequence

With `--from <seq>` (or `"from"` in the API), verification starts there. The entry before `from` anchors the first link, and earlier entries are not checked.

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

- `crates/application/src/audit/tests.rs` uses the in-memory fakes. It covers: contiguous chains under four concurrent writers sharing one `SingletonLock`; late commits; the checkpoint policy; Ed25519 signature checks; tamper, rehash, forged-signature and removed-tail detection; and 403 plus the audited denial without `drive.admin.audit`.
- `crates/adapters/postgres/tests/audit.rs` needs `RUSTDRIVE_TEST_DATABASE_URL`. It covers: concurrent writers against PostgreSQL; the API role's `INSERT`/`UPDATE`/`DELETE` refused; updates refused even to the owner; the trigger refusing gaps and broken links; a row edited in the database failing verification at its sequence; and a rolled-back audited action leaving no entry.
- `crates/interfaces/http/tests/admin_audit.rs` covers the endpoints, JSONL export and 403.
