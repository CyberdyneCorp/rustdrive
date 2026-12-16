## ADDED Requirements

### Requirement: Place a legal hold
Callers with the permission `drive.admin.legal_hold` SHALL be able to place a named hold, with a required reason, on files, folders, drives and users of their tenant. A hold on a folder or drive SHALL cover everything below it. A hold on a user SHALL cover that user's personal drive and every version they created in any drive. The hold SHALL take effect when the request succeeds, and SHALL NOT give its author access to the content.

#### Scenario: Hold a folder
- **WHEN** an authorized person places a hold on a folder
- **THEN** permanent deletion of any file or version below it SHALL be refused from then on

#### Scenario: Hold a user
- **WHEN** a hold names a user who uploaded a version to a shared drive
- **THEN** an organizer of that drive SHALL NOT be able to delete that version or its file for good

#### Scenario: Admin without the permission (denied)
- **WHEN** a tenant admin without `drive.admin.legal_hold` places, lists or lifts a hold
- **THEN** the system SHALL respond 403, change nothing and record the denial

### Requirement: New and moved content
Content added under a held folder, or by a held user, SHALL be covered at once. Content that leaves a held folder by any operation SHALL stay covered by the same hold. A copy placed outside SHALL NOT be covered.

#### Scenario: Upload into a held folder
- **WHEN** a user uploads a file into a held folder and then deletes it for good
- **THEN** the deletion SHALL be refused

#### Scenario: Move out and delete
- **WHEN** a user moves a file out of a held folder and then deletes it for good
- **THEN** the move SHALL succeed and the deletion SHALL be refused

#### Scenario: Restore outside the held folder
- **WHEN** an item trashed from a held folder is restored to the drive root because its folder is in the trash
- **THEN** it SHALL stay covered by the hold

### Requirement: Work continues under a hold
Reading, editing, uploading versions, renaming, moving, sharing, trashing and restoring held content SHALL keep working. Held content SHALL count toward storage quotas. Expiry or removal of share links, grants and file requests SHALL NOT be affected. An upload still in quarantine SHALL NOT be covered until it passes the virus scan.

#### Scenario: Trash a held file
- **WHEN** a user trashes a held file whose trash period then passes
- **THEN** the file SHALL remain in the trash and be restorable

#### Scenario: Infected upload into a held folder
- **WHEN** a file-request upload into a held folder is found infected
- **THEN** it SHALL be deleted as it is without a hold

### Requirement: Lift a legal hold
Lifting a hold SHALL need `drive.admin.legal_hold`, a reason and a typed confirmation. A lifted hold SHALL NOT be reactivated or removed from the record. Content SHALL stay preserved while any other hold covers it. Automatic deletion SHALL NOT remove content sooner than 7 days after its last hold was lifted.

#### Scenario: Two holds
- **WHEN** a file is covered by two holds and one is lifted
- **THEN** its permanent deletion SHALL still be refused

#### Scenario: Purge after lifting
- **WHEN** the only hold on a file that has been in the trash for a year is lifted
- **THEN** the purge SHALL keep the file for at least 7 more days

### Requirement: Holds are confidential and audited
Placing, changing and lifting a hold, and every deletion refused because of one, SHALL be recorded in the audit log with the actor. Holds SHALL NOT appear in the change feed, in webhooks or in any answer to a caller without `drive.admin.legal_hold`. A refusal SHALL say only that the organization's retention rules keep the content.

#### Scenario: Refused owner
- **WHEN** a file's owner tries to delete it for good while it is held
- **THEN** the refusal SHALL name neither the hold nor its reason
- **AND** the attempt SHALL be in the audit log

### Requirement: Recheck after a restore
An operator SHALL be able to compare the holds in a restored database with an audit export and get the holds placed or lifted after the restore point.

#### Scenario: Restored to before a hold
- **WHEN** a database is restored to a time before a hold was placed and the operator runs the recheck with a later audit export
- **THEN** the report SHALL list that hold with its targets
