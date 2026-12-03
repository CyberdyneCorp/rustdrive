## ADDED Requirements

### Requirement: Audited actions
The system SHALL write a per-tenant audit entry, derived from the event stream, for denied authorization decisions, permanent deletions, trash empties, key operations (rotation, shredding), confidential-flag changes, shared-drive membership changes and admin actions. Later phases SHALL add their own audited actions.

#### Scenario: Denied access is audited
- **WHEN** a user is denied access to a file
- **THEN** an audit entry SHALL record actor, action, target and time

### Requirement: Hash chain
Each tenant's audit entries SHALL form an ordered chain where each entry's hash is the SHA-256 of the previous entry's hash concatenated with the entry's canonical JSON. Entries SHALL be appended by a single writer per tenant at a time, so the chain cannot fork. The database role used by API nodes SHALL be able to insert audit entries but not update or delete them.

#### Scenario: Concurrent appends
- **WHEN** many nodes produce auditable events at once
- **THEN** the resulting chain SHALL have contiguous sequence numbers and no fork

#### Scenario: Update attempt by the API role
- **WHEN** the API's database role issues an UPDATE or DELETE on the audit table
- **THEN** the database SHALL refuse it

### Requirement: Signed checkpoints
At a configurable interval (hourly by default) the system SHALL sign the chain head of each tenant with a KMS-held Ed25519 key and store the checkpoint.

#### Scenario: Checkpoint created
- **WHEN** the checkpoint interval elapses with new entries
- **THEN** a checkpoint SHALL exist with the head sequence, head hash and a valid signature

### Requirement: Verification
Admins SHALL be able to verify a tenant's chain from the start or from a given sequence, via `rustdrive admin audit verify [--from seq]` and the admin API. Verification SHALL recompute every hash and check every checkpoint signature and SHALL report the first sequence that fails.

#### Scenario: Tampered row
- **WHEN** one audit row is edited directly in the database and verification runs
- **THEN** verification SHALL fail and name that row's sequence

#### Scenario: Verify without permission
- **WHEN** a user without `drive.admin.audit` calls the verify endpoint
- **THEN** the system SHALL respond 403

### Requirement: Audit read and export
Admins with `drive.admin.audit` SHALL be able to page through the audit log and export it as JSONL.

#### Scenario: Export
- **WHEN** an admin exports the audit log
- **THEN** the result SHALL be one JSON object per line including sequence and entry hash
