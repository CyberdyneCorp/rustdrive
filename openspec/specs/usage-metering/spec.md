# usage-metering Specification

## Purpose
Know how much each organization and user stores. Defines the usage counters and who a version is attributed to, how they stay equal to the stored versions through moves and reconciliation, the daily snapshots, and who may read them.

## Requirements

### Requirement: Logical usage counts every stored version
A tenant's used bytes SHALL be the sum of the logical (uploaded) sizes of all its stored versions, current and older, trash included; deduplication and shared blobs SHALL NOT reduce it. Deleting a version, deleting for good, emptying the trash and the trash purge SHALL reduce it by the sizes of the versions they remove. Unfinished resumable uploads SHALL be reported separately as pending.

#### Scenario: Duplicate upload counts twice
- **WHEN** a user uploads the same 1 GB file twice into two folders of one tenant
- **THEN** the tenant's used bytes SHALL grow by 2 GB, even though one blob is stored

#### Scenario: Trash still counts
- **WHEN** a user trashes a 3 GB file
- **THEN** the tenant's used bytes SHALL not change

#### Scenario: Emptying the trash frees space
- **WHEN** the trash holding that file (with two versions of 3 GB and 1 GB) is emptied
- **THEN** the tenant's used bytes SHALL drop by 4 GB

#### Scenario: Copy counts the copy
- **WHEN** a user copies a 2 GB file
- **THEN** the tenant's used bytes SHALL grow by 2 GB

### Requirement: Usage is attributed to the uploader
A version SHALL count against the user who created it: the uploader of an upload or new version, the caller of a copy, a version restore or a WebDAV safe save, and the creator of the file request for an upload through a file request. Moving, renaming, sharing, transferring ownership, trashing or restoring a file SHALL NOT change whom its versions count against.

#### Scenario: Upload into a shared drive
- **WHEN** user U uploads a 1 GB file into a shared drive
- **THEN** U's used bytes SHALL grow by 1 GB

#### Scenario: Anonymous file-request upload
- **WHEN** an anonymous uploader sends a 500 MB file through user O's file request
- **THEN** O's used bytes and the tenant's SHALL grow by 500 MB

#### Scenario: Move across drives
- **WHEN** U's file is moved from U's personal drive into a shared drive by an organizer
- **THEN** U's used bytes SHALL not change

### Requirement: Durable counters change with the data
The system SHALL keep durable per-tenant and per-user counters of used and pending bytes and SHALL change them in the same transaction as the versions and upload sessions they count, so that no committed state ever shows a version without its bytes counted or the other way round.

#### Scenario: Failed commit leaves the counter
- **WHEN** an upload's commit transaction fails after its bytes were staged
- **THEN** the tenant's and the uploader's used bytes SHALL be unchanged

#### Scenario: Counter after a crash
- **WHEN** a node crashes in the middle of a permanent delete of a large folder
- **THEN** the counters SHALL equal the sizes of the versions still stored, for every part that committed

### Requirement: Reconcile corrects drift
A singleton per shard SHALL periodically (default every 6 hours per tenant) recompute each resident tenant's and user's used and pending bytes from versions and upload sessions on a consistent snapshot, and correct any difference without blocking uploads or losing concurrent changes. A correction SHALL write a `usage.corrected` event (not in the feed) and feed a drift metric. Until a tenant's first reconcile, nothing SHALL be refused for storage reasons.

#### Scenario: Drift is corrected
- **WHEN** a tenant's counter is 5 GB below the sum of its versions' sizes because of a manual database fix
- **THEN** the next reconcile SHALL raise the counter by 5 GB
- **AND** the drift metric SHALL record 5 GB for the tenant scope and a `usage.corrected` event SHALL be written

#### Scenario: Uploads during a reconcile
- **WHEN** uploads commit while a reconcile of their tenant is summing
- **THEN** no upload SHALL wait for the reconcile
- **AND** after it the counter SHALL equal the sum of the versions' sizes

#### Scenario: Reconcile one tenant now
- **WHEN** an operator runs `rustdrive admin usage reconcile --tenant O`
- **THEN** tenant O SHALL be reconciled at once and the drift per scope printed

#### Scenario: Dry run
- **WHEN** an operator runs the reconcile with `--dry-run`
- **THEN** it SHALL print the drift per scope and change nothing

### Requirement: Daily usage snapshots
The system SHALL record one usage snapshot per tenant and UTC day with the day's closing used bytes, peak used bytes, pending bytes, physical (deduplicated) bytes, version count, plan and effective limit, and SHALL keep snapshots for a configurable period (default 400 days). A day missed because no worker ran SHALL be recorded late with the time it was taken, never estimated.

#### Scenario: Snapshot after midnight
- **WHEN** a tenant peaked at 80 GB and closed at 70 GB on 2026-12-14 (UTC)
- **THEN** a snapshot for 2026-12-14 SHALL hold peak 80 GB and used 70 GB

#### Scenario: Worker down over midnight
- **WHEN** no worker runs from 23:00 to 03:00 UTC
- **THEN** the previous day's snapshot SHALL be written when the reconcile next runs, with its actual time taken

### Requirement: Usage export through Rustdrive
Tenant admins with `drive.admin.quotas` and the admin scope SHALL read their tenant's daily snapshots, without physical bytes, at `GET /v1/admin/usage/snapshots?from&to`. Operators with `drive.operator.read` SHALL read every tenant's, with physical bytes, at `GET /v1/operator/usage/snapshots` and export them with `rustdrive admin usage snapshots (--tenant <org> | --all) --from --to [--csv]`. Usage SHALL NOT be sent to Pyloros.

#### Scenario: Admin reads a month
- **WHEN** an admin requests snapshots from 2026-11-01 to 2026-11-30
- **THEN** the response SHALL list one row per day the tenant existed, without physical bytes

#### Scenario: Member reads snapshots
- **WHEN** a member without `drive.admin.quotas` requests the snapshots
- **THEN** the system SHALL respond 403

#### Scenario: Operator exports CSV
- **WHEN** an operator runs the snapshot export with `--all --csv` for a month
- **THEN** stdout SHALL be one CSV row per tenant and day with organization ID, day, used, peak, pending and physical bytes, plan and limit

#### Scenario: Tenant user asks the operator endpoint
- **WHEN** a tenant admin without the install-wide operator permission calls `GET /v1/operator/usage/snapshots`
- **THEN** the system SHALL refuse it as for every operator endpoint and reveal no snapshot

### Requirement: Usage moves with its tenant
A tenant's counters, plan cache, caps and snapshots SHALL live on the tenant's shard and move with it in a fenced or online tenant move, so that after cut-over the destination enforces the same limits from the same figures. Background plan sync and reconcile SHALL act only on tenants resident and active on their shard.

#### Scenario: Usage after a move
- **WHEN** a tenant with 40 GB used and a 50 GB limit is moved to another shard while users upload
- **THEN** after cut-over the destination SHALL report the counters equal to the sum of the moved versions' sizes and refuse uploads beyond the 50 GB limit

#### Scenario: Importing tenant is not reconciled
- **WHEN** a tenant is importing on the destination shard of an online move
- **THEN** the destination's reconcile and plan sync SHALL skip it
