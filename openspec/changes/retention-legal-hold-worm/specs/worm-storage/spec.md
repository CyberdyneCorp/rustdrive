## ADDED Requirements

### Requirement: Minimum retention of new versions
A retention policy SHALL be able to require a minimum retention in days, in governance or compliance mode. A version created in, or moved into, its scope SHALL be preserved until that many days later. When several policies apply, the longest SHALL win. Leaving the scope or changing the policy SHALL NOT shorten a version's date. Existing versions SHALL be included only when the administrator asks for it.

#### Scenario: Delete before the date
- **WHEN** a user deletes for good a file whose version is retained until next year
- **THEN** the system SHALL respond 409 `retained` and state the date

#### Scenario: Move out of the scope
- **WHEN** a retained file is moved to a folder without a policy
- **THEN** its retention date SHALL be unchanged

### Requirement: Governance and compliance modes
A caller with `drive.admin.retention` SHALL be able to shorten governance retention with a recorded reason. No caller SHALL be able to shorten compliance retention or change its mode. Compliance mode SHALL be unavailable until the operator enables it with a maximum period, and setting it SHALL require a typed confirmation that it cannot be undone.

#### Scenario: Shorten compliance (denied)
- **WHEN** an administrator with every permission shortens a version's compliance retention
- **THEN** the system SHALL refuse it and keep the date

#### Scenario: Compliance not enabled
- **WHEN** an administrator sets compliance mode on an installation where the operator did not enable it
- **THEN** the system SHALL refuse the policy

#### Scenario: Shorten governance without the permission (denied)
- **WHEN** the file's owner without `drive.admin.retention` shortens its governance retention
- **THEN** the system SHALL respond 403 and keep the date

### Requirement: Storage lock follows the latest date
The stored object of a retained version SHALL be locked in the object store until at least the latest retention date of all versions that share it. When a version with a later date starts sharing it, the lock SHALL be extended. A lock date SHALL never be moved earlier. Each retained version SHALL report whether its storage lock is pending or in place, and deletion SHALL be refused while it is pending.

#### Scenario: Deduplicated content with a longer retention
- **WHEN** content locked until 2027 is uploaded again into a folder that retains until 2030
- **THEN** one object SHALL be stored and its lock SHALL end no earlier than the 2030 date

#### Scenario: Store unavailable
- **WHEN** the object store fails while a lock is being set
- **THEN** the upload SHALL stay committed, the lock SHALL be reported as pending and retried, and deletion SHALL be refused

### Requirement: Dedicated locked bucket
Locked objects SHALL be stored in a separate bucket created with object lock. Enabling the feature SHALL NOT change or migrate the existing bucket. Staging objects, unfinished uploads and multipart parts SHALL never be stored in the locked bucket. The system SHALL refuse to enable minimum retention when the bucket has no object lock or its credential may bypass governance retention.

#### Scenario: Bucket without object lock
- **WHEN** the configured bucket was created without object lock
- **THEN** startup SHALL fail, naming the setting

#### Scenario: Overwritten object
- **WHEN** someone writes another object under the same name in the locked bucket
- **THEN** downloads SHALL still return the original content

### Requirement: Collection of locked objects
An unreferenced object SHALL NOT be deleted before its lock ends. A refusal by the object store SHALL NOT stop the collection of other objects. After the lock ends the object SHALL be deleted completely, leaving no hidden version.

#### Scenario: Locked and unreferenced
- **WHEN** the last version using a locked object is deleted after its governance retention was shortened
- **THEN** collection SHALL keep the object until its lock date and delete it afterwards

### Requirement: Lock verification
The system SHALL regularly compare stored locks with the recorded dates and raise an alert when an object is missing, unlocked or locked for a shorter time.

#### Scenario: Lock missing
- **WHEN** a retained version's object has no lock in the store
- **THEN** the verification SHALL raise an alert and set the lock again

### Requirement: Guarantees are stated
Wherever minimum retention is configured, the system SHALL state that the stored object is encrypted, so that reading it later also needs the database and the keys.

#### Scenario: Enabling minimum retention
- **WHEN** an administrator opens the form for minimum retention
- **THEN** it SHALL state the need to keep database and key backups for at least the same period
