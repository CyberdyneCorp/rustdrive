# Key rotation and crypto-shredding

Every blob has its own data key (DEK), stored only wrapped by the tenant's key-encryption key (KEK); the KEK is wrapped by the KMS master key (see [encryption.md](encryption.md)). An admin can rotate a tenant's KEK and can destroy ("crypto-shred") one blob's DEK or every KEK of the tenant. The code is in `crates/application/src/usecases/keys/`.

## Who may do it

| Interface | Needs |
| --- | --- |
| `GET /v1/admin/keys`, `POST /v1/admin/keys/rotate`, `POST /v1/admin/keys/shred` | scope `rustdrive:admin` and permission `drive.admin.keys` |
| `rustdrive admin keys ...` (`rotate`, `status`, `abort`, `shred`) | database and KMS access (the operator); recorded as actor `operator:cli` |

A caller without the permission gets 403 `forbidden`, and the denial is written as an audited `authz.denied` event. Every key operation writes an audited event: `key.rotation_started`, `key.rotated` (the rotation's end: completed or failed by its job, or aborted by the operator), `key.dek_shredded`, `key.kek_shredded`. They never appear in the change feed.

## Rotation

`POST /v1/admin/keys/rotate` (202 with the rotation) or `rustdrive admin keys rotate --tenant <org> [--wait]`:

1. In one transaction: the next KEK version is created (fresh key material from the KMS, wrapped by the tenant's master key) and becomes active, the current one is retired, a `key_rotations` row is recorded as `running`, and a `keys.rotate` job is queued. New uploads wrap their DEKs under the new KEK at once.
2. The worker role's `keys.rotate` job re-wraps live DEKs in batches of 500, in blob ID order. Each batch is one transaction that also records the progress (`resume_after`, `rewrapped`). Blob content is never re-encrypted.
3. When a pass finds nothing left, one more pass starts from the first blob, to catch blobs committed behind the cursor (an upload that began before the rotation wraps its DEK under the old KEK). The rotation completes when a pass from the beginning finds nothing; `key.rotated` records the count.

The retired KEK stays readable: an upload started before the rotation may commit a blob under it later, and the next rotation re-wraps such blobs (it re-wraps every DEK not under the target version).

**Resuming.** A killed worker loses at most the batch in flight: the job is retried after its lease expires and continues from the recorded progress, on any worker. If the job used up its attempts (it is dead-lettered), run `rotate` again: while a rotation is running, `rotate` returns it and queues its job again instead of starting another. One rotation runs per tenant at a time; a concurrent start answers 409 `conflict`. Each rotation has its own `keys.rotate` job (deduplicated per rotation, so at most one is queued or running for it), and a job works only on the rotation its payload names: a job left over from an earlier rotation (failed by a shred, or finished but not yet acknowledged) does nothing and never absorbs the job of a later one.

**Aborting.** A blob whose DEK cannot be re-wrapped (a corrupt wrapped DEK, a missing KEK row) fails every batch, so the job is retried until it is dead-lettered, and its last error names the blob (`blob <id>: ...`). `rustdrive admin keys abort --tenant <org>` marks the running rotation failed (`error: aborted by operator:cli`, an audited `key.rotated` event with the operator as actor) so that a new rotation can start. Nothing is undone: the target KEK stays active and the retired KEKs still unwrap the DEKs not yet re-wrapped, which the next rotation re-wraps. Deal with the named blob (for example, shred a version that uses it) before rotating again, or the next rotation stops at the same blob. Without a running rotation `abort` fails.

**Caches.** Unwrapped KEKs are cached per process ([encryption.md](encryption.md)). The process that starts or finishes a rotation, or shreds, drops the tenant's cached keys; other processes read the active KEK and destroyed states from the database on every use, so they see the change at once.

`GET /v1/admin/keys` or `rustdrive admin keys status --tenant <org>` reports the active KEK version, the cipher of new blobs and the running or latest rotation. With `--wait`, `rotate` prints the same rotation line every two seconds until it completes (exit 0) or fails (exit 1); it keeps waiting while the job is retried or dead-lettered, so stop it and check the job (`GET /v1/admin/jobs?state=dead`) if the count stops moving:

```text
tenant org-acme: active KEK v2, cipher xchacha20poly1305
rotation 00000000-0000-0000-0000-000000000007: v1 -> v2, running, 1200 DEKs re-wrapped
```

A failed rotation names its error:

```text
rotation 00000000-0000-0000-0000-000000000007: v1 -> v2, failed, 3 DEKs re-wrapped
error: the tenant's KEKs were shredded
```

## Crypto-shredding

Irreversible. Nothing is restored from a backup of the database alone: the plaintext keys exist only in memory.

| Target | Request | CLI | Effect |
| --- | --- | --- | --- |
| One blob | `{"target": "blob", "versionId": "<id>"}` | `shred --tenant <org> --version-id <id>` | The blob behind the version loses its wrapped DEK and its dedup locator and is marked `destroyed`. Every version sharing that blob is unreadable. Its [thumbnail](thumbnails.md#encryption-and-lifetime) and [AI insights](ai.md#storage-and-lifetime) are dropped in the same transaction: the records go and the keys of the picture and the document are destroyed. Shredding it again is a no-op (no second event). An unknown version is 404. |
| The tenant | `{"target": "tenant", "confirmTenantId": "<caller's tenant id>"}` | `shred --tenant <org> --all --confirm <org>` | Every KEK version is destroyed (its wrapped bytes erased) and a fresh KEK becomes active. All existing content is unreadable, thumbnails and AI insights included (their keys are wrapped by the same KEKs); new uploads keep working. A running rotation is marked failed. A missing or wrong confirmation is 400. |

### Legal holds

Content under a [legal hold](retention.md) is not shredded. Both operations answer 409 `retained`, change nothing and write an audited `retention.refused`:

- **one blob**, while any version that uses it is held. Identical files share a blob and its key, so this can be a version of a file other than the one you named;
- **the tenant**, while any hold is active, whatever it covers.

The operator's `shred` command is refused the same way. Rotation is not affected: retired keys stay readable. The database refuses the key change as well, if code ever skips the check. To shred anyway, someone with `drive.admin.legal_hold` lifts the hold first, with a reason on record; see [privacy.md](privacy.md#erasure-against-preservation).

### After a shred

A download of shredded content answers 410 with code `content_destroyed`. The same content uploaded again becomes a new blob: a destroyed blob, or one under a destroyed KEK, never dedups.

Shredding never deletes stored objects. Without its key the ciphertext is unreadable, and a destroyed blob's convergent object key may already hold a newer live blob of the same content (object keys are unique among active blobs only), so deleting the object could destroy live data. Unreferenced objects are garbage-collected in a later phase, which must skip any key an active blob holds.

A rotation that meets a blob whose own KEK was destroyed marks that blob destroyed instead of re-wrapping it.

A thumbnail being made while its content is shredded is not kept: the `thumbnail` job's commit locks the content's blob row and the KEKs that wrap its key and the picture's, and stores the picture only while none of them is shredded; otherwise it deletes the picture's object. The `ai.process` job does the same for AI insights, and holds the organization's consent as well. Rotation re-wraps the keys of thumbnails and insights like any other blob's.

A shred does not reach what a model gateway received earlier ([privacy.md](privacy.md#erasure-right-to-be-forgotten)).

## Tests

- `cargo test -p rustdrive-application usecases::keys` (fakes): reads succeed after rotation with a cold cache; a killed job resumes from its recorded progress; blobs committed behind the cursor are re-wrapped; rotating while a rotation runs resumes it with one job; a rotation started while the previous rotation's job is still unacknowledged gets a job of its own, and a job left over from a shredded rotation does nothing; a rotation stuck on a corrupt DEK names the blob and can be aborted; blob and tenant shredding give `content_destroyed` and keep other or new content readable; a rotation whose target KEK was shredded fails; non-admins get 403 with an audited denial for every operation.
- `cargo test -p rustdrive-http --test admin_keys`: the three endpoints, `content_destroyed` reads after a shred, the confirmation rules, and 403 plus `authz.denied` for a caller with the admin scope but without `drive.admin.keys`.
- `cargo test -p rustdrive-postgres --test key_rotation` (needs `RUSTDRIVE_TEST_DATABASE_URL`): rotation, resume after a killed job and tenant (KEK) shredding against PostgreSQL. Blob (DEK) shredding by version needs the PostgreSQL version history (W3-VERSIONS) and is covered with fakes only until then; a PostgreSQL blob-shred test and an end-to-end 410 on `GET /v1/files/{id}/content` follow with W3-VERSIONS and W3-DOWNLOAD.
- `cargo test -p rustdrive --test process` (needs `RUSTDRIVE_TEST_DATABASE_URL`): the `admin keys` commands (rotate, status, abort, shred) against a migrated database with a local-file KMS.
