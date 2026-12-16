## ADDED Requirements

### Requirement: Retention policies by scope
The system SHALL let a tenant set, for the whole tenant, a drive or a folder: how long items stay in the trash (a number of days, or forever), how many of the newest versions are kept, and how many days a version is kept after it stopped being current. Each field SHALL be optional. For each field the policy of the nearest folder above the item that sets it SHALL apply, then the tenant's, then the installation's behavior.

#### Scenario: Folder overrides tenant
- **WHEN** the tenant keeps trash for 30 days, folder "Contracts" for 365 days, and a file from "Contracts" has been in the trash for 100 days
- **THEN** the purge SHALL keep the file

#### Scenario: Fields inherit separately
- **WHEN** a folder sets only the number of versions and the tenant sets the trash period
- **THEN** items in that folder SHALL use the folder's number of versions and the tenant's trash period

### Requirement: Defaults keep existing behavior
Without a policy the trash SHALL be kept for the installation's configured period (30 days by default) and versions SHALL never be pruned. Upgrading SHALL create no policy.

#### Scenario: Upgrade
- **WHEN** an installation with files of 200 versions is upgraded and no policy is set
- **THEN** no version SHALL be deleted automatically and the trash SHALL be purged exactly as before

### Requirement: Policy administration
Only callers with the permission `drive.admin.retention` SHALL read or change policies. Every change SHALL be recorded in the audit log with the old and new values and the actor.

#### Scenario: Drive organizer without the permission (denied)
- **WHEN** an organizer of a shared drive without `drive.admin.retention` sets a policy on that drive
- **THEN** the system SHALL respond 403, change nothing and record the denial

#### Scenario: Folder of another tenant (denied)
- **WHEN** an admin of tenant B sets a policy on a folder of tenant A
- **THEN** the system SHALL respond 404 and store nothing

### Requirement: Shortening is previewed and delayed
A change that can delete content sooner SHALL be refused unless the caller confirms a preview of the same change, which states how many trashed items, versions and bytes would become due. It SHALL take effect only after a configured delay (72 hours by default), during which the previous values apply and the change can be cancelled. A change that only keeps content longer SHALL apply at once.

#### Scenario: Shorter trash period
- **WHEN** an admin confirms a change from 30 to 7 days
- **THEN** an item trashed 10 days ago SHALL NOT be purged before the delay ends

#### Scenario: Change without a preview
- **WHEN** an admin sends a shortening change without a valid preview confirmation
- **THEN** the system SHALL refuse it and change nothing

### Requirement: Preserved content is never deleted for good
Content under a legal hold or an unexpired minimum retention SHALL NOT be permanently deleted or made unreadable by any user, administrator, protocol or background job of the system. A direct request SHALL get `409` with code `retained` and change nothing, including for the other items of the same request. Emptying the trash and background jobs SHALL skip preserved items and process the rest. The database SHALL refuse such a deletion even when the application does not check it.

#### Scenario: Delete a folder holding one preserved file
- **WHEN** a drive owner permanently deletes a folder in which one file is preserved
- **THEN** the system SHALL respond 409 `retained` and every item in the folder SHALL remain

#### Scenario: Empty the trash
- **WHEN** a drive owner empties a trash of ten items of which two are preserved
- **THEN** eight SHALL be deleted and the answer SHALL say two were kept

#### Scenario: Preserved trash does not block others
- **WHEN** a shard holds more preserved expired trash items than one purge batch, and another tenant has expired trash
- **THEN** the next purge SHALL delete the other tenant's expired trash

#### Scenario: Unchecked deletion
- **WHEN** a statement under the application's database role deletes the row of a preserved version or its file
- **THEN** the database SHALL refuse it

### Requirement: Automatic deletion pauses when it is unsafe
An operator SHALL be able to pause all automatic permanent deletion. The purge, pruning and garbage collection SHALL also delete nothing, and raise an alert, while the database clock differs from the worker's clock by more than the configured limit or has gone backwards.

#### Scenario: Clock set forward
- **WHEN** the database clock is a year ahead of the worker's clock
- **THEN** no trash, version or blob SHALL be deleted automatically and an alert SHALL be raised

#### Scenario: First start after a restore
- **WHEN** an operator starts a restored database with automatic deletion paused
- **THEN** nothing SHALL be deleted until the operator resumes it

### Requirement: Retention state moves with its tenant
Policies and holds SHALL move with a tenant between shards and SHALL stay in force before, during and after the move. Removing the rows left on the shard the tenant left SHALL stay possible.

#### Scenario: Held file after an online move
- **WHEN** a tenant with a held file is moved while in use
- **THEN** permanently deleting the file SHALL be refused on the source before the cut-over and on the destination after it
