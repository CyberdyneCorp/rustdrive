# Blob garbage collection

Rustdrive stores each distinct content once per tenant (a *blob*) and counts the versions that
reference it. Deleting a file, a version or a whole folder only lowers those counts. Blob GC
reclaims the store objects of blobs nobody references any more, and reconciliation removes store
objects that no blob row names. Both run on worker nodes as singletons: at most one node runs
each at a time (decisions S8, S9 and S11 in
`openspec/changes/phase-7-scale-ops/streams.md`).

| Singleton | Every | Does |
| --- | --- | --- |
| `blob.gc` | 5 minutes | Collects unreferenced blobs whose grace period is over: deletes the object, then the row |
| `blob.reconcile` | 6 hours | Lists the store by tenant prefix (`t/<tenant>/`, `staging/<tenant>/`), deletes objects that stayed without a row for the grace period, and reports rows whose object is missing |

## Settings

The keys are listed in [../operations.md](../operations.md#settings)
(`RUSTDRIVE_GC__MODE`, `RUSTDRIVE_GC__GRACE_HOURS`, `RUSTDRIVE_GC__BATCH` as environment variables).

| Key | Default | Meaning |
| --- | --- | --- |
| `gc.mode` | `dry_run` | `off`, `dry_run` or `enforce` (below) |
| `gc.grace_hours` | `168` (7 days) | How long a blob stays unreferenced, or an object without a row, before it may be deleted |
| `gc.batch` | `500` | Blobs claimed per transaction, objects listed per page |

### Modes

- **`off`**: neither singleton does anything. They stay registered, so the lock pool sizing
  (`database.lock_connections`) does not change with the mode.
- **`dry_run`** (the default): both passes run and report what they would reclaim, and change
  nothing. Blobs are not claimed, objects are not deleted. Reconciliation still records orphan
  sightings, which only starts their grace period.
- **`enforce`**: blobs and orphan objects are deleted once their grace period is over. A node
  refuses to start in `enforce` with `gc.grace_hours` below 24, naming the key.

`enforce` runs dry, as `dry_run` does, while automatic deletion is stopped: `retention.paused` is
set, or the database's clock and the worker's disagree
([retention.md](../retention.md#when-automatic-deletion-stops)). Both singletons check at the start
of each pass; the `blob.gc pass` log line then says `dry_run: true`. Claimed blobs stay
`collecting` and are finished once deletion resumes. Pausing matters after a database restore: a
blob written after the backup has no row in the restored database, so reconciliation would take its
object for an orphan.

A new installation, or one upgraded to phase 7, should run in `dry_run` first: watch
`rustdrive_gc_dry_run_bytes` and the `blob.gc pass` log lines for a few days, check that what
would be reclaimed matches what was deleted, then set `gc.mode = "enforce"` on the workers and
restart them. CI and the reference cluster run in `enforce`.

## What is collected, and when

1. **Marking.** When a blob's reference count drops to zero, a database trigger stamps it as a
   GC candidate (`blobs.gc_candidate_at`). A blob that was unreferenced when migration 1000 ran
   was stamped then, so its grace period starts at the upgrade. Blobs whose key was shredded are
   collected the same way once nothing references them.
2. **Revival.** If a candidate gains a reference again (an upload of the same content in the
   same tenant), the trigger clears the stamp and records the revival
   (`rustdrive_gc_revived_total`). The blob is kept.
3. **Claim.** Every 5 minutes `blob.gc` takes the candidates whose stamp is older than the grace
   period, skips the ones a hold keeps (below), and moves the rest to the state `collecting`.
   From then on no upload can reuse them: an upload of the same content writes a new blob.
4. **Delete.** For each claimed blob, under a per-object lock that every upload of the same
   content also takes, the object is deleted, unless an active blob of the tenant names the same
   object key, and then the row. A crash in between leaves the row `collecting`; the next pass
   finishes it. The same transaction drops the content's
   [thumbnail](../thumbnails.md#encryption-and-lifetime): its record goes, its picture's key is
   destroyed and its one reference released, so the picture is itself a candidate, collected
   after another grace period. The content's [AI insights](../ai.md#storage-and-lifetime) go in
   the same way, with the document that holds them. The foreign keys from `thumbnails` and
   `ai_insights` do not cascade, so a row with either cannot be deleted any other way.

A blob is never collected while a version references it: the claim rechecks the count in the
same transaction, and the trigger refuses a new reference to a blob already claimed. A
thumbnail's picture counts one reference, held by its record, so it lives as long as its
content (the grace period included) or until an operator purges thumbnails. The document of AI
insights counts one reference in the same way.

### Holds

Some copies of a file do not count as references, because they were made from the stored
ciphertext and keep their own record. While one of them still needs the store object, the blob
is *held*: the claim skips it, counts the skip in `rustdrive_gc_held_total{source}`, and looks
again on the next pass.

| `source` | Held while | Why |
| --- | --- | --- |
| `site_build` | a site in `building` has a snapshot that names the blob | the build job reads the files |
| `ipfs_pin` | an IPFS pin of the blob is `pinning` | the pin job streams the ciphertext to the IPFS node |
| `arweave_archive` | an Arweave archive of the blob is `pending` | the upload job reads the ciphertext, again after a crash before it recorded the submission |
| `site_snapshot` | any other site snapshot names the blob | the `sites` role serves the Rustdrive target from the blob store |

A blob that several sources hold counts once, under the first source in this order.

- **Site snapshots hold forever** in this release: every snapshot of every site, current or not,
  published or not, keeps its blobs. A file deleted from a published folder therefore keeps
  being served by its site, and its storage is reclaimed only when the snapshot goes away. A
  snapshot retention policy is on the roadmap backlog.
- **What permanent holds cost.** A held candidate stays marked, so every 5-minute pass, in
  `dry_run` and in `enforce`, walks every candidate held by a site snapshot again, runs the hold
  query for each page and counts it again in `rustdrive_gc_held_total`. A dry run also keeps
  every blob it would collect in memory for the whole pass. Both grow with the number of files
  deleted from published folders and never shrink until snapshot retention exists; watch the
  pass duration in the `blob.gc pass` log lines and `rate(rustdrive_gc_held_total[1h])` on
  installations that publish and delete a lot.
- **Pins and archives hold only while their job reads the blob.** Once a pin is `pinned`, IPFS
  has its own copy; once an archive is `submitted`, Arweave has it. A `failed`, `unpinning` or
  `unpinned` pin and a `confirmed` or `failed` archive hold nothing. `ipfs.orphan_sweep` unpins
  pins whose version is gone.

## Reconciliation

Every 6 hours `blob.reconcile` compares each tenant's objects with the rows, page by page:

- **Orphans.** An object that no blob row (in any state), upload or staged S3 part names is an
  orphan. Its first sighting is recorded (`blob_orphan_sightings`), and it is deleted, under the
  object lock and after checking again, only when it is still an orphan a grace period after it
  was first seen (`rustdrive_gc_orphans_deleted_total`). A staging object that an upload still
  names is never an orphan. A sighting whose object is named again is forgotten.
- **Missing objects.** An active blob whose object is not in the store is reported, never
  repaired: the row stays, `rustdrive_gc_missing_objects` is set to the count of the last pass,
  and each one is logged at `error` with its tenant, blob ID and object key
  (`blob.reconcile: the object of an active blob is missing from the blob store`).

## Metrics and alerts

Every worker exposes these on `observability.metrics_addr` from startup (zero until the first
pass); the `Rustdrive / Blob GC` dashboard (`deploy/dashboards/gc.json`) shows them.

| Metric | Type | Meaning |
| --- | --- | --- |
| `rustdrive_gc_candidates` | gauge | Unreferenced blobs past the grace period that the last pass looked at |
| `rustdrive_gc_deleted_total` | counter | Blobs collected (row deleted) |
| `rustdrive_gc_reclaimed_bytes_total` | counter | Bytes of the objects deleted (plaintext size of the blob) |
| `rustdrive_gc_revived_total` | counter | Candidates referenced again before collection |
| `rustdrive_gc_held_total{source}` | counter | Skips of a held candidate, per pass, by source |
| `rustdrive_gc_orphans_deleted_total` | counter | Orphan objects deleted by reconciliation |
| `rustdrive_gc_missing_objects` | gauge | Blob rows without an object at the last reconciliation |
| `rustdrive_gc_dry_run_bytes` | gauge | Bytes the last dry-run pass would have reclaimed |

Counters move as each change commits, so a pass that fails halfway still counts the blobs and
orphans it deleted; a held blob counts once its claim transaction ends, and again on each pass
that skips it. Revivals are counted at the start of each pass, from the previous count on this
node or from the moment it took the `blob.gc` lock: a takeover never counts again what the
previous holder counted, and the revivals between the previous holder's last pass and the
takeover go uncounted.

The three gauges describe the last pass of the node that holds the lock. A node that releases
the lock or finds it lost resets them to zero, so `max()` over the workers (the alert and the
dashboard) follows the current holder after a failover. A pass that fails keeps the gauges of
the previous pass, except that a reconciliation that found missing objects before failing sets
`rustdrive_gc_missing_objects` to what it found.

Each pass also logs one `info` line (`blob.gc pass`, `blob.reconcile pass`) with its counts. A
dry run logs each blob it would collect, and each object it would delete, at `debug`.

The alert `RustdriveGcMissingObjects` (`deploy/alerts/rules.yaml`) fires as soon as
`rustdrive_gc_missing_objects` is above zero. A missing object means data loss for the versions
that use the blob, so investigate before anything else:

1. Find the blob IDs in the worker logs (the `error` lines above).
2. Check the store directly for the object key (versioning, replication or a restore may still
   have it), and the store's own logs for deletes of that key.
3. Restore the object under the same key if you can; the next reconciliation clears the gauge.
   Otherwise the affected versions answer with an error on download; their rows stay until a
   user or an administrator deletes them.

## Restoring what GC deleted

GC deletes nothing that a version, a site snapshot, a pin being made or a pending archive still
needs, and only after the grace period. To be able to undo a mistaken delete (a version deleted
by hand, for example), keep the grace period at least as long as your restore window: a blob
deleted from the store after the grace period can only come back from a store backup.
