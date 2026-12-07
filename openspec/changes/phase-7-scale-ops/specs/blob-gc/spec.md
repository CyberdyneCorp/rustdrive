## ADDED Requirements

### Requirement: Two-phase deletion of unreferenced blobs
When a blob's reference count drops to zero, the system SHALL mark it as a GC candidate with a timestamp. Crypto-shredded blobs SHALL be collected the same way once unreferenced. It SHALL delete the blob's object from the blob store only after a configurable grace period (default 7 days) has passed with the count still at zero, and SHALL then remove the blob row.

#### Scenario: Blob deleted after the grace period
- **WHEN** the last version referencing a blob is permanently deleted
- **AND** the grace period passes
- **THEN** the object SHALL be deleted from the blob store and the blob row removed

#### Scenario: Blob kept during the grace period
- **WHEN** a blob's reference count is zero for less than the grace period
- **THEN** its object SHALL still exist in the blob store

### Requirement: Revival during the grace period
If a blob marked as a GC candidate gains a reference again before deletion (for example a dedup hit on a new upload), the system SHALL clear its candidate mark and keep the object.

#### Scenario: Dedup hit revives a blob
- **WHEN** a user uploads content identical to a GC-candidate blob in the same tenant
- **THEN** the upload SHALL reuse the blob, the candidate mark SHALL be cleared, and the object SHALL NOT be deleted

### Requirement: No deletion of referenced data
GC SHALL re-check the reference count in the same transaction that claims a blob for deletion. It SHALL NOT delete a blob that is referenced by any version, a site snapshot, an IPFS pin still being made, an Arweave archive still pending, or a site still being built. It SHALL NOT delete an object that an active blob or an upload in progress still uses, even when the blob row being collected names the same object.

#### Scenario: Concurrent reference
- **WHEN** a new version references a blob while GC is sweeping it
- **THEN** exactly one of the two SHALL win: either the version commit fails and retries with a new blob, or GC skips the blob; no committed version SHALL point at a deleted object

#### Scenario: Same content uploaded during a sweep
- **WHEN** a user uploads content identical to a blob that GC is collecting
- **THEN** the upload SHALL either reuse a live object or write its own, and its committed version SHALL point at an object that exists

#### Scenario: Site snapshot holds a blob
- **WHEN** a file is deleted but a published site snapshot still references its version
- **THEN** the blob SHALL NOT be deleted

### Requirement: Orphan reconciliation
The system SHALL periodically list blob-store objects and report objects with no blob row and blob rows with no object. Orphan objects older than the grace period SHALL be deleted; missing objects SHALL raise an alert and SHALL NOT be deleted from the database automatically.

#### Scenario: Orphan staging object
- **WHEN** an abandoned staging object is older than the grace period
- **THEN** reconciliation SHALL delete it and count it in the GC metrics

#### Scenario: Missing object
- **WHEN** a blob row's object is missing from the blob store
- **THEN** reconciliation SHALL raise an alert naming the blob and leave the row in place

### Requirement: GC observability
GC SHALL export counts of candidates, deleted objects, reclaimed bytes, revivals and reconciliation findings, and SHALL support a dry-run mode that reports what it would delete.

#### Scenario: Dry run
- **WHEN** an operator runs GC in dry-run mode
- **THEN** the report SHALL list the blobs and bytes that would be deleted, and nothing SHALL be deleted

### Requirement: GC modes
GC SHALL run in one of three modes set by configuration: `off`, `dry_run` and `enforce`. The default SHALL be `dry_run`, so an installation reports what it would reclaim before anything is deleted. The system SHALL refuse to start in `enforce` mode with a grace period shorter than 24 hours. GC SHALL run on at most one node at a time.

#### Scenario: Default mode deletes nothing
- **WHEN** a worker starts without GC settings
- **THEN** GC SHALL run in dry-run mode and SHALL NOT delete any object or blob row

#### Scenario: Short grace refused when enforcing
- **WHEN** a node is configured with `gc.mode = enforce` and `gc.grace_hours = 1`
- **THEN** it SHALL refuse to start, naming `gc.grace_hours`
