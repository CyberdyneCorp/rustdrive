# Arweave archives and credits

A file's current version can be archived to Arweave, which stores data permanently. Two modes exist:

- **`full`**: the version's stored ciphertext, byte for byte as it is in the blob store. Arweave never receives plaintext or keys.
- **`anchor`**: a proof of existence, `{"sha256", "size", "mimeType", "at"}`: the SHA-256 of the version's plaintext, its size, its MIME type and the time the proof was made (RFC 3339, whole seconds). It contains no file bytes. Anyone who holds the same file can compute its SHA-256 and confirm that it was anchored; the estimate says so.

Every upload is signed with one installation wallet (`arweave.wallet_file`, read only by the worker role; see [operations.md](../operations.md)). Tenants never supply or see a key, and they pay through **credits**, a local ledger in winston (10^-12 AR). The code is in `crates/application/src/usecases/arweave/` and `crates/application/src/usecases/credits/`.

## Archiving a file

`POST /v1/files/{fileId}/arweave` needs scope `rustdrive:write`, the permission `drive.storage.arweave_upload` and write access to the file. The admin role holds the permission; members and guests get it only through an organization grant. The checks run in this order:

| Condition | Answer |
| --- | --- |
| No token | 401 `unauthenticated` |
| Token without `rustdrive:write` | 403 `insufficient_scope` |
| No `drive.storage.arweave_upload` | 403 `forbidden` |
| The file is not readable by the caller | 404 `not_found` |
| Readable but not writable | 403 `forbidden` |
| `arweave.mode = off` | 503 `unavailable` |
| A folder | 400 `invalid_request` |
| The version's key was crypto-shredded | 410 `content_destroyed` |
| The item would exceed `arweave.max_item_bytes` | 413 `payload_too_large` |

The call is made twice.

1. **Estimate**: `{"mode": "full"}` (or `"anchor"`; `full` is the default). Nothing is reserved or uploaded. The answer (200) holds `mode`, `size` (the bytes the upload sends: the ciphertext for `full`, the proof for `anchor`), `cost` (the gateway's price for that size plus `arweave.price_margin_percent`, in winston, as a decimal string), the tenant's `balance`, `permanent: true`, a `notice` stating what the upload reveals and that it can never be deleted, and a single-use `confirmationToken` valid for `publishing.confirmation_ttl_seconds` (`expiresAt`).
2. **Confirmation**: the same body with `"confirmationToken"`. The size is computed again. The token is bound to the caller, the file, its current version, the mode and the size, and it keeps the previewed cost: a reused or expired token, another caller's token, another mode or a new version answer 409 `confirmation_invalid`, and a new estimate is needed. The gateway's price is not asked again: it moves with network pricing and exchange rates, and the user accepted the previewed cost (its margin absorbs the drift until the upload). Then, in one transaction, the token is redeemed, the previewed cost is reserved from the tenant's credits, the archive is recorded `pending`, the `arweave.upload` job is queued and the audited `arweave.archive_requested` event is written. The answer is 202 with the archive. When the balance is below the cost the answer is 402 `insufficient_credits` with `balance` and `required` (winston strings) in the problem body; nothing is reserved, queued or uploaded, and the token stays valid until it expires, so the user can retry after credits are granted.

Unknown request fields are refused (400), so a client cannot send its own cost.

## Upload and confirmation

The worker role runs two job kinds.

**`arweave.upload`** loads the `pending` archive and builds one ANS-104 data item:

- `full`: the stored ciphertext, read from the blob store only, tagged `Content-Type: application/octet-stream`, `App-Name: Rustdrive`, `Encrypted: true`, `Cipher` (the blob's AEAD), `Key-Version` (the tenant KEK version that wraps its DEK) and `Segment-Size`. The tags say nothing about the content.
- `anchor`: the proof above, tagged `Content-Type: application/json`, `App-Name: Rustdrive`, `Type: proof-of-existence`. The job decrypts the version only to hash it; nothing decrypted leaves the hashing step (`anchor_file.rs` is the one Arweave file allowed to open the decrypting reader, which `scripts/check_plaintext_boundary.py` enforces).

The item is signed with the installation wallet and sent through the configured transport (`arweave.mode`): `bundler` (production) or `direct` (a layer-1 bundle; arlocal in development and CI). Both go through the egress guard, which allows only the hosts of `arweave.gateway_url` and `arweave.bundler_url`. The archive then becomes `submitted` with its item ID (and bundle transaction for `direct`), and the first `arweave.poll` job is queued `arweave.poll_interval_seconds` later. A gateway or bundler error retries the job with the queue's backoff; when the kind's last attempt fails the archive is `failed` with reason `upload_failed` and its credits are refunded. If the version's key was destroyed between the confirmation and the upload, nothing is sent: the archive fails with `content_destroyed` and is refunded. The upload is at least once: a worker that dies after sending but before recording sends again.

**`arweave.poll`** asks the gateway for the submission's confirmations once per run:

- at `arweave.confirmations` the archive is `confirmed`, the reservation is settled, and the audited `arweave.confirmed` event (`itemId`, `bundleTx`) is written;
- more than `arweave.confirm_window_hours` after submission, if the gateway shows no mined item (not found, pending or unreachable), it is `failed` with reason `not_confirmed`, the reservation is refunded, and the audited `arweave.failed` event (`reason`, `refunded`) is written. An item already mined with fewer confirmations than the threshold is permanent and paid for, so it is never refunded: it keeps being polled until it reaches the threshold;
- otherwise the confirmations seen so far are recorded and the next poll is queued.

An unreachable gateway counts as "not confirmed yet", so an outage never fails an upload before its window ends. Time comes from the `Clock` port, which tests replace.

**`arweave.reconcile`** (a singleton, every 5 minutes, only while `arweave.mode` is not `off`) covers jobs that die without their handler finishing: a worker crash or kill on a job's last attempt leaves it `running` until its lease expires, and the queue then dead-letters it without calling the handler. The singleton finds archives still `pending` or `submitted`, unchanged for 10 minutes, that no queued or running `arweave.upload` or `arweave.poll` job names. A `pending` one is `failed` with reason `upload_failed` and refunded (audited `arweave.failed`); a `submitted` one gets a new `arweave.poll` job, since only the gateway can tell whether it was confirmed. No archive keeps its credits reserved without a job.

States: `pending` → `submitted` → `confirmed`, or `failed` from `pending` or `submitted`. The storage state (`GET /v1/files/{fileId}/storage`) lists each archive with its state, cost, item ID, confirmations, failure reason and `shredded` flag. `shredded` means the content key of a `full` archive was destroyed; it is always `false` for an `anchor`, whose public proof shredding does not erase. `arweave.archive_requested`, `arweave.confirmed` and `arweave.failed` are visible in the change feed to readers of the file, so the web panel updates live.

## Credits

Each tenant has a balance (`tenant_credits`) and a ledger (`credit_ledger`) in winston. Movements:

| Kind | When | Balance |
| --- | --- | --- |
| `grant` | An operator runs `rustdrive admin credits grant` | + amount |
| `reserve` | An archive is confirmed (also an anchor or an Arweave site publish) | − cost |
| `settle` | The upload is confirmed | unchanged (the reservation is spent) |
| `refund` | The upload failed | + the reserved cost |

A reservation locks the tenant's balance row, so two confirmations that together would overdraw cannot both succeed: the second answers 402. A reservation ends exactly once, by a settlement or a refund. The balance never goes below zero.

**Granting.** Operators add credits from a machine with database access; no running server and no REST route are involved:

```console
$ rustdrive admin credits grant --tenant org-acme --winston 5000000000
granted 5000000000 winston to tenant org-acme; balance 5000000000 winston
```

`--tenant` is the organization ID and `--winston` at least 1. An unknown organization exits non-zero with `no tenant for organization ...`. The grant writes the ledger row and an audited `credits.granted` event (`amount`, `balance`) with actor `operator:cli` in one transaction; the event is not visible in the change feed. Pyloros entitlements are planned to replace manual grants.

**Reading.** `GET /v1/admin/credits` needs scope `rustdrive:admin` and the tenant admin role (403 `insufficient_scope` or `forbidden` otherwise, with an audited `authz.denied` event). It answers the `balance` and one page of the `ledger`, newest first (`pageSize`, `pageToken`); each entry has `kind`, `amount`, `refKind` (`arweave_archive`, `audit_anchor` or `site_snapshot`), `refId`, `actor` and `at`.

## Audit

The audit log ([audit.md](../audit.md)) records:

| Event | Actor | Payload |
| --- | --- | --- |
| `arweave.archive_requested` | the user who confirmed | `archiveId`, `versionId`, `mode`, `cost`, the file |
| `arweave.confirmed` | system | `archiveId`, `versionId`, `mode`, `cost`, `itemId`, `bundleTx` |
| `arweave.failed` | system | `archiveId`, `versionId`, `mode`, `cost`, `reason`, `refunded` |
| `credits.granted` | `operator:cli` | `amount`, `balance` |

Events never carry file content, plaintext hashes or wallet data.

## Erasure: crypto-shredding

Arweave copies cannot be deleted. Rustdrive's answer to erasure requests is crypto-shredding ([keys.md](../keys.md)): destroying the version's DEK, or every KEK of the tenant, leaves the archived ciphertext without any key that can decrypt it, in Rustdrive or anywhere else, because keys never leave Rustdrive and are never uploaded. After a shred:

- downloading the version answers 410 `content_destroyed`;
- the storage state reports a `full` Arweave copy with `shredded: true` (an anchor stays `shredded: false`: its proof is unaffected);
- a new archive of the version answers 410, and a confirmed archive whose key is destroyed before its upload is never sent.

Anchor-only proofs hold no file bytes but do hold the plaintext's SHA-256, which shredding cannot remove; whoever holds the same file can still confirm that it existed at the anchored time. See [privacy.md](../privacy.md).
