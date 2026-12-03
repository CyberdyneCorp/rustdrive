## ADDED Requirements

### Requirement: Version history
Every content upload to an existing file SHALL create a new version and make it current. The system SHALL list a file's versions newest first with size, author and time.

#### Scenario: Three uploads
- **WHEN** a user uploads content to the same file three times
- **THEN** the version list SHALL show three versions, newest first, and the newest SHALL be current

#### Scenario: List versions without access
- **WHEN** a user without access to the file lists its versions
- **THEN** the system SHALL respond 404

### Requirement: Restore a version
Restoring a version SHALL create a new current version that references the restored version's blob, keeping history intact.

#### Scenario: Restore an old version
- **WHEN** a user restores version 1 of a file with three versions
- **THEN** the file SHALL have four versions and the current content SHALL equal version 1's
- **AND** a `version.created` event SHALL be recorded

### Requirement: Labels and keep-forever
Users with write access SHALL be able to label a version and mark it keep-forever. Keep-forever versions SHALL be excluded from any automatic pruning.

#### Scenario: Label a version
- **WHEN** a user labels version 2 "signed"
- **THEN** the version list SHALL show the label on version 2

### Requirement: Delete a version
Users with manage access SHALL be able to delete a non-current version; the blob's reference count SHALL decrease. The current version SHALL NOT be deletable on its own.

#### Scenario: Delete the current version
- **WHEN** a user deletes the current version
- **THEN** the system SHALL respond 409
