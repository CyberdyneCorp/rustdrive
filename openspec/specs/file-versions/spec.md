# file-versions Specification

## Purpose
Keep the version history of each file and let callers list, label, keep forever, restore and delete versions.

## Requirements

### Requirement: Version history
Every content upload to an existing file SHALL create a new version and make it current. The system SHALL list a file's versions newest first with size, author and time, one page at a time with signed page tokens.

#### Scenario: Three uploads
- **WHEN** a user uploads content to the same file three times
- **THEN** the version list SHALL show three versions, newest first, and the newest SHALL be current

#### Scenario: List versions without access
- **WHEN** a user without access to the file lists its versions
- **THEN** the system SHALL respond 404

#### Scenario: Version of another file
- **WHEN** a user addresses a version through a file it does not belong to
- **THEN** the system SHALL respond 404

### Requirement: Restore a version
Restoring a version SHALL create a new current version that references the restored version's blob, keeping history intact. It SHALL need write access, SHALL increase the blob's reference count by one, and SHALL be refused with 409 while the file is in the trash and with 410 `content_destroyed` once the version's content was shredded.

#### Scenario: Restore an old version
- **WHEN** a user restores version 1 of a file with three versions
- **THEN** the file SHALL have four versions and the current content SHALL equal version 1's
- **AND** version 1's blob SHALL have one more reference
- **AND** a `version.created` event SHALL be recorded

#### Scenario: Restore with read access only
- **WHEN** a user who can read but not write the file restores a version
- **THEN** the system SHALL respond 403

### Requirement: Labels and keep-forever
Users with write access SHALL be able to label a version and mark it keep-forever. Keep-forever versions SHALL be excluded from any automatic pruning. An empty label SHALL clear the label; a label SHALL have at most 255 characters and no control characters. A change SHALL record a `version.updated` event with the changed fields.

#### Scenario: Label a version
- **WHEN** a user labels version 2 "signed"
- **THEN** the version list SHALL show the label on version 2

#### Scenario: Label too long
- **WHEN** a user sets a label of 256 characters
- **THEN** the system SHALL respond 400

### Requirement: Delete a version
Users with manage access SHALL be able to delete a non-current version; the blob's reference count SHALL decrease and an audited `version.deleted` event SHALL be recorded. The current version SHALL NOT be deletable on its own. Keep-forever versions MAY be deleted by hand.

#### Scenario: Delete the current version
- **WHEN** a user deletes the current version
- **THEN** the system SHALL respond 409

#### Scenario: Delete an old version
- **WHEN** a user with manage access deletes version 1 of a file with three versions
- **THEN** the version list SHALL show versions 3 and 2
- **AND** version 1's blob SHALL have one reference fewer

#### Scenario: Delete with write access only
- **WHEN** a user who can write but not manage the file deletes a version
- **THEN** the system SHALL respond 403
