# Retention and legal hold

How an organization keeps content that must not be lost, and what that does and does not guarantee.

## Legal holds

A **legal hold** keeps content that a dispute, an audit or an investigation may need. While one covers a file, nobody can delete it or any of its versions for good, or make them unreadable: not the owner, not an administrator, not a background job.

Placing, extending, listing and lifting holds needs the scope `rustdrive:admin` and the permission `drive.admin.legal_hold`, which the admin role does not imply by itself ([authz.md](authz.md#separating-legal-holds-from-administration)). The permission gives no access to the held content: holds list their targets as IDs and kinds, without names.

The use cases are in `crates/application/src/usecases/legal_holds/`. The REST routes and the screens that call them are not released yet.

### What a hold is on

A hold has a name, a required reason and 1 to 1000 targets:

| Target | Covers |
| --- | --- |
| A file | the file and every version of it |
| A folder | everything below it |
| A drive | everything in it |
| A user | their personal drive, and every version they created in any drive, with the file it belongs to |

Coverage is worked out from where a file is and who created its versions, so content added later is covered at once. Holds overlap freely: content is free only when no active hold covers it.

**Content that leaves a held folder stays held.** When a file or folder is moved out, restored to the drive root, or rescued there because the folder around it is deleted, every hold it leaves gains it as a target of its own (marked `derived`; these do not count toward the 1000). The person who moves it is not told. A **copy** placed outside is a new file and is not held; the original is.

**Not covered:**

- comments, annotations, labels and metadata documents: they are edited in place and keep no history;
- an upload still in quarantine, until it passes its virus scan: an infected upload is deleted as always;
- share links, grants and file requests, which expire and can be removed as before. Files a request received are content and are covered;
- extra copies on IPFS, which can still be unpinned ([storage/ipfs.md](storage/ipfs.md)).

### What still works

Held files can be read, edited, renamed, moved, shared, trashed and restored, and they count toward the storage quota. Trash is reversible, so S3 `DeleteObject` and WebDAV `DELETE` also keep working.

| Action on held content | Result |
| --- | --- |
| Delete for good, a file or a folder with anything held in it | refused, `409` `retained`; nothing in the folder is deleted |
| Delete a version | refused, `409` `retained` |
| Empty the trash | held items stay, the rest is deleted; the result says how many were kept |
| Trash period passes | the item stays in the trash |
| WebDAV safe save (an app that writes a new file, then deletes the old one) | the two files are not merged into one; the backup goes to the trash |
| Crypto-shred a version's content, or the organization's keys | refused, `409` `retained` ([keys.md](keys.md#legal-holds)) |
| Rotate keys | works; old keys stay readable |

A large delete runs in parts. A hold placed while one runs stops it at the next part: what is left is kept, in the trash, and the answer to placing the hold names the targets that had already lost something. The same item cannot be restored; once the hold is lifted, the delete can be finished.

### Lifting a hold

Lifting needs a reason and the hold's name typed as it is. A lifted hold stays on record and cannot be made active again; place a new one instead. Content another hold covers stays kept.

For **7 days** after the last hold on an item is lifted, automatic deletion still leaves it alone, so a hold lifted by mistake can be placed again. A person can delete it at once.

### Who learns about a hold

Only holders of `drive.admin.legal_hold`. A refusal says "this content is kept by your organization's retention rules" and nothing else. Holds never appear in the change feed or in webhooks.

The audit log ([audit.md](audit.md)) records, with the actor:

| Action | When | Payload |
| --- | --- | --- |
| `legal_hold.placed` | a hold is placed | `hold`, `name`, `reason`, `targets` |
| `legal_hold.changed` | targets are added | `hold`, `added`; `derived: true` when a move added them |
| `legal_hold.released` | a hold is lifted | `hold`, `name`, `reason` |
| `retention.refused` | a deletion is refused, or skips held content | `operation` and what it was on; never a hold |

`operation` is one of `node.delete`, `trash.empty` (with `kept`), `trash.purge`, `version.delete`, `creation.undo`, `keys.shred_blob` and `keys.shred_tenant`.

## What is guaranteed, and by what

| Threat | Protection |
| --- | --- |
| Any user or administrator, through any interface | Refused by Rustdrive |
| A bug, or a new code path that forgets to ask | Refused by the database: triggers on files, versions, blob keys and organization keys |
| Someone writing SQL with Rustdrive's own database role | Plain deletes are refused. Not protected against someone who first changes what coverage is worked out from (a file's place, a version's file or creator) |
| The owner of the database | Not protected |
| A stolen storage credential, or the storage administrator | Not protected: a hold is a rule in Rustdrive, not a lock in the object store |
| Loss of the database or of the KMS keys | Not protected: the stored objects are encrypted and cannot be read without both |
| Restoring the database to a point before the hold | The hold is lost. Keep an export of the audit log outside the installation, which names every hold and its targets |

What remains against the last groups is evidence: every change of a hold is in the hash-chained audit log.

## How it works

Every transaction that deletes content for good, shreds a key or moves a subtree first takes the organization's row in `tenant_retention`, shared; placing, extending or lifting a hold takes it exclusively. So a hold waits for the deletions in flight (at most one part each) and every later one sees it. `crates/application/src/retention/gate.rs` holds the check and documents the lock order.

Every way to delete content is registered in `scripts/deletion_paths.toml` with how it treats held content. `scripts/check_deletion_paths.py` fails CI when the code has a deletion that is not registered, and `crates/adapters/postgres/tests/deletion_paths.rs` runs each registered path against held content.

Organizations without holds pay for one extra row read per deleted item; the measured cost is in [reference-runs](ops/reference-runs/README.md#deletion-gate-overhead).

## Tests

- `cargo test -p rustdrive-application retention::` and `usecases::legal_holds` (fakes): each refusal changes nothing and is audited; holds follow moves, restores, rescued items and undone moves; permissions, limits and overlapping holds.
- With `RUSTDRIVE_TEST_DATABASE_URL`: `cargo test -p rustdrive-postgres --test retention` (coverage, triggers), `--test deletion_paths` (every deletion path) and `--test hold_races` (holds placed while a 10,000-node delete or a shred runs).
