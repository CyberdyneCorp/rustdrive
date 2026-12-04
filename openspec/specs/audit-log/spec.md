# audit-log Specification

## Purpose
Keep a tamper-evident, hash-chained audit log per tenant with signed checkpoints, and let administrators read, export and verify it.

## Requirements

### Requirement: Audited actions
The system SHALL write a per-tenant audit entry, derived from the event stream, for denied authorization decisions, permanent deletions, trash empties, key operations (rotation, shredding), confidential-flag changes, shared-drive membership changes and admin actions. Later phases SHALL add their own audited actions.

#### Scenario: Denied access is audited
- **WHEN** a user is denied access to a file
- **THEN** an audit entry SHALL record actor, action, target and time

### Requirement: Audit entries follow committed events
An audited action SHALL write its event, flagged as audited, in the same transaction as the change. The audit writer SHALL append the chain entry from that event after commit, so every committed audited action reaches the chain and a rolled-back one never does.

#### Scenario: Rolled-back audited action
- **WHEN** a permanent delete fails and its transaction rolls back
- **THEN** no event and no audit entry SHALL exist for it

#### Scenario: Committed audited action
- **WHEN** a permanent delete commits
- **THEN** the audit writer SHALL append exactly one chain entry for its event

### Requirement: Hash chain
Each tenant's audit entries SHALL form an ordered chain where each entry's hash is the SHA-256 of the previous entry's hash concatenated with the entry's canonical JSON. Entries SHALL be appended by a single writer per tenant at a time, so the chain cannot fork. Only the audit writer's database role SHALL be able to insert audit entries; the role used by API nodes SHALL only read them, and no role SHALL be able to update or delete them.

#### Scenario: Concurrent appends
- **WHEN** many nodes produce auditable events at once
- **THEN** the resulting chain SHALL have contiguous sequence numbers and no fork

#### Scenario: Update attempt by the API role
- **WHEN** the API's database role issues an INSERT, UPDATE or DELETE on the audit table
- **THEN** the database SHALL refuse it

### Requirement: Signed checkpoints
The system SHALL sign the chain head of each tenant with a KMS-held Ed25519 key and store the checkpoint after a configurable number of new entries (1000 by default) or once the oldest unsigned entry reaches a configurable age (5 minutes by default), whichever comes first.

#### Scenario: Checkpoint created
- **WHEN** the checkpoint entry count or interval is reached with new entries
- **THEN** a checkpoint SHALL exist with the head sequence, head hash and a valid signature

### Requirement: Verification
Admins SHALL be able to verify a tenant's chain from the start or from a given sequence, via `rustdrive admin audit verify [--from seq]` and the admin API. Verification SHALL recompute every hash and check every checkpoint signature and SHALL report the first sequence that fails.

#### Scenario: Tampered row
- **WHEN** one audit row is edited directly in the database and verification runs
- **THEN** verification SHALL fail and name that row's sequence

#### Scenario: Verify without permission
- **WHEN** a user without `drive.admin.audit` calls the verify endpoint
- **THEN** the system SHALL respond 403

### Requirement: Checkpoint coverage
Verification SHALL accept only checkpoints signed by the configured signing key or a configured retired one. It SHALL fail when more entries, or older entries, follow the newest checkpoint than the checkpoint policy lets the writer leave unsigned.

#### Scenario: Rewrite that drops later checkpoints
- **WHEN** an owner rehashes the chain from an edited entry and deletes every checkpoint after it
- **THEN** verification SHALL fail at the first entry after the newest remaining checkpoint

#### Scenario: Untrusted signing key
- **WHEN** a checkpoint names a key that is neither the signing key nor a retired one
- **THEN** verification SHALL fail at that checkpoint's sequence without asking the KMS for that key

### Requirement: Audit read and export
Admins with `drive.admin.audit` SHALL be able to page through the audit log and export it as JSONL.

#### Scenario: Export
- **WHEN** an admin exports the audit log
- **THEN** the result SHALL be one JSON object per line including sequence and entry hash
