# audit-anchoring Specification

## Purpose
Tamper evidence for the audit chain beyond the installation: signed audit checkpoints anchored to Arweave by admins, and verification of those anchors.

## Requirements

### Requirement: Anchor signed checkpoints to Arweave
When anchoring is enabled for a tenant, the system SHALL upload each signed audit checkpoint to Arweave as a data item that contains only the tenant ID, checkpoint sequence number, head hash, signature and timestamp. It SHALL record the data item ID in the checkpoint's anchor record once confirmed; checkpoints themselves stay append-only. No audit entry content SHALL be uploaded.

#### Scenario: Checkpoint anchored
- **WHEN** a checkpoint is created for a tenant with anchoring enabled
- **THEN** a data item with the head hash and signature SHALL be uploaded
- **AND** once confirmed, the checkpoint's anchor record SHALL hold the Arweave data item ID

#### Scenario: No audit content leaves
- **WHEN** an anchored data item is fetched from Arweave
- **THEN** it SHALL contain no actor IDs, targets or payloads from audit entries

### Requirement: Anchoring settings require admin rights
Enabling or disabling anchoring and setting its interval SHALL require the `drive.admin.audit` permission, and each change SHALL be audited.

#### Scenario: Non-admin enables anchoring
- **WHEN** a user without `drive.admin.audit` tries to enable anchoring
- **THEN** the system SHALL respond `403` and the setting SHALL remain unchanged

### Requirement: Verify anchors
`rustdrive admin audit verify` and `POST /v1/admin/audit/verify` SHALL, in addition to recomputing the chain and checking signatures, find the tenant's anchored checkpoints on Arweave by their tags and the installation wallet, independently of local anchor records, and check that each anchor's head hash and signature match the local checkpoint. A mismatch or a missing anchor SHALL fail verification and name the checkpoint.

#### Scenario: Anchors match
- **WHEN** verify runs on an untampered log with anchored checkpoints
- **THEN** it SHALL report success, including the number of anchors checked

#### Scenario: Local checkpoint rewritten
- **WHEN** a local checkpoint's head hash is changed after it was anchored
- **THEN** verify SHALL fail and name that checkpoint's sequence number as not matching its anchor

#### Scenario: Arweave unreachable
- **WHEN** verify cannot reach the Arweave gateway
- **THEN** it SHALL report anchors as `unchecked`, not as passed, and the CLI SHALL exit with status 3, distinct from the status 1 of a failed verification
