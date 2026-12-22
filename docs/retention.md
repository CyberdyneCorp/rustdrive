# Retention and legal hold

How long an organization keeps deleted files and old versions, how it keeps content that must
not be lost, and what that does and does not guarantee.

## Legal holds

A **legal hold** keeps content that a dispute, an audit or an investigation may need. While one covers a file, nobody can delete it or any of its versions for good, or make them unreadable: not the owner, not an administrator, not a background job.

Placing, extending, listing and lifting holds needs the scope `rustdrive:admin` and the permission `drive.admin.legal_hold`, which the admin role does not imply by itself ([authz.md](authz.md#separating-legal-holds-from-administration)). The permission gives no access to the held content: holds list their targets as IDs and kinds, without names.

Holds are placed and lifted in the web app and the terminal app, under **Admin → Retention** ([below](#in-the-web-app), [tui.md](tui.md)), or through the [REST API](api/retention.md#legal-holds). The use cases are in `crates/application/src/usecases/legal_holds/`.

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

Only holders of `drive.admin.legal_hold`. A refusal says "this content is kept by your organization's retention rules" and nothing else. Holds never appear in the change feed or in webhooks, and a reader of the audit log without the permission gets the entries about them as `restricted` ([audit.md](audit.md#api)).

The audit log ([audit.md](audit.md)) records, with the actor:

| Action | When | Payload |
| --- | --- | --- |
| `legal_hold.placed` | a hold is placed | `hold`, `name`, `reason`, `targets` |
| `legal_hold.changed` | targets are added | `hold`, `added`; `derived: true` when a move added them |
| `legal_hold.released` | a hold is lifted | `hold`, `name`, `reason` |
| `retention.refused` | a deletion is refused, or skips held content | `operation` and what it was on; never a hold |

`operation` is one of `node.delete`, `trash.empty` (with `kept`), `trash.purge`, `version.delete`, `versions.prune`, `creation.undo`, `keys.shred_blob` and `keys.shred_tenant`. The background jobs do not look at kept content, so `trash.purge` and `versions.prune` record only a hold placed while they were running. `rustdrive_retention_refusals_total` counts the same refusals by operation.

## Retention policies

A retention policy says how long deleted files stay in the trash and which old versions are kept.
Without one nothing changes: the trash is kept for `drive.trash_retention_days` (30 days) and no
version is ever deleted automatically.

### Rules and scopes

A policy belongs to the tenant or to a folder; a drive's policy is the one on its root folder. It
has three rules, each of which may be left unset:

| Rule | Values | Meaning |
| --- | --- | --- |
| Trash period | 1 to 3650 days, or forever | How long an item stays in the trash before it is deleted for good |
| Newest versions kept | 1 or more | How many of the newest versions are kept, the current one included |
| Days a version is kept | 1 to 36500 | How long a version is kept after it stopped being current |

Each rule is looked up on its own: the nearest folder above an item that sets it wins, then the
tenant, then the installation's behavior. So a folder that sets only the number of versions keeps
the tenant's trash period, and a folder may keep more or less than its tenant. A policy moves with
its folder and is gone once the folder is deleted for good. Content moved to another place follows
the policies there from then on.

Only holders of `drive.admin.retention` read and change policies ([authz.md](authz.md)). A drive's
organizers do not: a policy deletes other people's content without anyone pressing delete.

### Changing a policy

A change that can delete something sooner is a *shortening*, and a typing mistake in one would
delete content. So it

1. needs a **preview**, which says how many trashed items and old versions, and how many bytes,
   would be due by the new rules at that moment. Its confirmation token is good for this change
   only, by the same person, once, until any policy of the tenant changes or
   `publishing.confirmation_ttl_seconds` has passed;
2. takes effect **`retention.shorten_delay_hours`** (72) after it is confirmed. Until then the old
   rules apply, and the change can be cancelled or replaced.

A change that only keeps content longer needs no preview and applies at once. A change counts as a
shortening when anything below the folder could go sooner, not only the folder itself: a folder
that keeps its 5 newest versions and inherits "30 days" keeps less once the 30 days are removed
above it. Changes of other policies that still wait for their time are taken into account.

The preview counts content that a legal hold keeps as well, although it would not be deleted: its
figures must not give a hold away.

The routes are in [api/retention.md](api/retention.md#changing-a-policy).

Every change is stored as a new revision and recorded in the audit log as
`retention.policy_changed`, with the old and new rules and who made it. The event is in no change
feed or webhook.

### What is deleted, and when

Two singletons on the workers delete by policy. Both leave out what a legal hold keeps, also for 7
days after the hold is lifted, and go on with the rest.

**`trash.purge`**, every 15 minutes, deletes the trashed items whose period has passed. An item
follows the policies of the place it was trashed from. A trashed folder is deleted as a whole, so
it waits until the period of every folder inside it with a trash rule of its own has passed too.

**`versions.prune`**, every `retention.prune_interval_seconds` (one hour), deletes the old versions
that **every** version rule in force lets go. With "10 versions" and "30 days", a version goes when
it is not among the 10 newest and was replaced more than 30 days ago. A version's age counts from
when the next one was created, not from its own creation. Never deleted are:

- the current version;
- a version marked keep-forever (a label alone does not protect a version);
- the versions of a file in the trash, which goes as a whole;
- an upload still waiting for its virus scan.

A deleted version releases its storage and its quota and is recorded as `version.deleted` with
`reason: version_retention`. The stored bytes are reclaimed by [blob GC](ops/gc.md) after its grace
period.

### When automatic deletion stops

`trash.purge`, `versions.prune` and blob GC delete nothing while

- **`retention.paused`** is `true`. Set it before the first start of a restored database: the
  backup may be older than a legal hold, and what the hold kept would be deleted;
- **the clocks disagree**: a shard's database and the worker differ by more than
  `retention.max_clock_skew_seconds` (300). A clock set forward would end every period early;
- **the database's clock went back**: it shows an earlier time than the worker has already seen.
  Deletion goes on once it has passed that time again.

Deletions that somebody asks for are not affected. The other clean-up jobs go on too: expired
uploads, files refused by the virus scan, share links and old change-feed events.

`rustdrive_retention_clock_skew_seconds` and `rustdrive_retention_paused` show the state, the
alerts `RustdriveRetentionClockSkew` and `RustdriveRetentionPaused` report it, and the worker logs
`automatic deletion is stopped` with the reason. To resume:

1. Compare the clocks: `SELECT now()` on the shard's database, `date -u` on the worker that reports
   the skew. Correct the wrong one (usually its NTP service is not running).
2. Deletion resumes on the next pass; nothing needs a restart. The exception is when the database
   *and* the workers ran ahead together and were then corrected: the workers remember the wrong
   time and wait for it to come. Restart the workers to make them forget it.

A clock that goes back by less than the limit stops deletion only until it has caught up, which is
shorter than the limit, and raises no alert.

## In the web app

**Admin → Retention** has two parts, each shown only to holders of its permission: **Policies**
(`drive.admin.retention`) and **Legal holds** (`drive.admin.legal_hold`).

- **Policies** lists the organization and every folder with a policy, with the rules that apply and
  where each comes from. **Change** edits the rules and always shows the preview before
  **Confirm change**. A change that waits for its time is listed under its scope with **Cancel
  change**. To give another folder a policy, choose it or enter its ID.
- **Legal holds** lists active holds, or lifted ones too. **Place a hold**, **Add targets** and
  **Lift** are there, and **Targets** shows what a hold is on, by kind and ID. If a permanent delete
  had started on a target before the hold, a warning names it: part of its content is gone, and the
  rest is kept.

The ID of a file, folder or drive is the last part of the address when it is open in the web app.

Everyone else sees only the result: a refused delete says "This content is kept by your
organization's retention rules. It was not deleted.", and emptying the trash says how many items
were kept.

## Operator commands

They read the database and write nothing. No command places or lifts a hold: that takes a person with `drive.admin.legal_hold`, so that the audit log names them.

| Command | Does |
| --- | --- |
| `rustdrive admin retention status` | For each shard: whether automatic deletion runs or why it is stopped (`paused`, `clock_skew`), the database's time and the number of active holds. It judges by the configuration the command itself reads, so run it with the workers' configuration. A clock that went back shows only in the worker that saw it: see `rustdrive_retention_clock_skew_seconds` |
| `rustdrive admin hold list --tenant <org> [--all]` | The organization's active holds, with `--all` the lifted ones too |
| `rustdrive admin retention recheck --tenant <org> --audit-export <file>` | Compares the holds with an audit export kept elsewhere, after a restore ([procedure](ops/sharding/backups.md#legal-holds-after-a-restore)). Exits 1 while a hold has to be placed, extended or lifted again |

## What is guaranteed, and by what

| Threat | Protection |
| --- | --- |
| Any user or administrator, through any interface | Refused by Rustdrive |
| A bug, or a new code path that forgets to ask | Refused by the database: triggers on files, versions, blob keys and organization keys |
| Someone writing SQL with Rustdrive's own database role | Plain deletes are refused. Not protected against someone who first changes what coverage is worked out from (a file's place, a version's file or creator) |
| The owner of the database | Not protected |
| A stolen storage credential, or the storage administrator | Not protected: a hold is a rule in Rustdrive, not a lock in the object store |
| Loss of the database or of the KMS keys | Not protected: the stored objects are encrypted and cannot be read without both |
| Restoring the database to a point before the hold | The hold is lost. Keep an export of the audit log outside the installation, which names every hold and its targets, and [recheck after the restore](ops/sharding/backups.md#legal-holds-after-a-restore) |

What remains against the last groups is evidence: every change of a hold is in the hash-chained audit log.

## How it works

Every transaction that deletes content for good, shreds a key or moves a subtree first takes the organization's row in `tenant_retention`, shared; placing, extending or lifting a hold takes it exclusively. So a hold waits for the deletions in flight (at most one part each) and every later one sees it. `crates/application/src/retention/gate.rs` holds the check and documents the lock order.

Every way to delete content is registered in `scripts/deletion_paths.toml` with how it treats held content. Thumbnails are derived copies, not evidence ([thumbnails.md](thumbnails.md#encryption-and-lifetime)): a held version keeps its content referenced, so its thumbnail stays through blob GC; a refused shred leaves the thumbnail as it is; and the operator's purge (P32) may drop the thumbnail of held content, which stays readable and gets its thumbnail again at the next view. A picture whose commit does not happen is deleted at once (P33): nothing names it. [AI insights](ai.md#storage-and-lifetime) are derived copies as well: they stay through blob GC and a refused shred, but a person, an operator, a withdrawn consent (P34) or a folder made confidential (P36) ends those of held content while the content stays. An uncommitted document goes like an uncommitted picture (P35). `scripts/check_deletion_paths.py` fails CI when the code has a deletion that is not registered, and `crates/adapters/postgres/tests/deletion_paths.rs` runs each registered path against held content.

Organizations without holds pay for one extra row read per deleted item; the measured cost is in [reference-runs](ops/reference-runs/README.md#deletion-gate-overhead).

## Tests

The exit gate runs in `ci.yml`'s `test` job ([ci.md](ci.md#named-test-steps)), but for the online move, which needs logical replication and runs in `online-move.yml`.

- `cargo test -p rustdrive-application retention::` and `usecases::legal_holds` (fakes): each refusal changes nothing and is audited; holds follow moves, restores, rescued items and undone moves; permissions, limits and overlapping holds.
- `cargo test -p rustdrive-http --test retention`: the routes, who may call them, and that no view, change or refusal shows a hold.
- With `RUSTDRIVE_TEST_DATABASE_URL`: `cargo test -p rustdrive-postgres --test retention` (coverage, triggers), `--test deletion_paths` (every deletion path) and `--test hold_races` (holds placed while a 10,000-node delete or a shred runs), and `--test retention_upgrade` (an upgraded installation without policies or holds purges and deletes as before).
- `cargo test -p rustdrive --test tenant_move_online retention::`: policies, active and lifted holds and held trash through a fenced move and, with the logical pair, an online one.
- With `RUSTDRIVE_CONFORMANCE_ENDPOINT` too: `cargo test -p rustdrive --test retention_gate` (a held file through every deletion over REST, S3 and WebDAV and by the node's own jobs) and `--test retention_restore` (the [restore drill](ops/sharding/backups.md#legal-holds-after-a-restore)).
