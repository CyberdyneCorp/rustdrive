# Retention and legal hold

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
