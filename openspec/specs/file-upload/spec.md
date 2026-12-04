# file-upload Specification

## Purpose
Accept simple and resumable (tus) uploads, hash and encrypt content while it streams, deduplicate identical blobs, and commit the blob, version, node and event atomically.

## Requirements

### Requirement: Simple upload
The system SHALL accept a single-request upload of up to 32 MiB that creates a new file or a new version of an existing file.

#### Scenario: Upload a small file
- **WHEN** a user uploads a 1 MiB file to a folder they can write
- **THEN** the file SHALL be listed with its size and MIME type, and a `file.created` event SHALL be recorded

#### Scenario: Oversized simple upload
- **WHEN** a client sends more than 32 MiB to the simple upload endpoint
- **THEN** the system SHALL respond 413 and point to the resumable upload endpoint

### Requirement: Resumable upload
The system SHALL implement the tus 1.0 core protocol with the creation and termination extensions. Upload state SHALL be durable, so any API node can accept the next chunk after a client reconnect or a node restart. Unfinished uploads SHALL expire after a configurable period (default 24 hours) and their staged data SHALL be removed.

#### Scenario: Resume on another node
- **WHEN** a client uploads part of a 5 GB file to node 1, node 1 restarts, and the client asks node 2 for the offset
- **THEN** node 2 SHALL return the committed offset and accept the remaining chunks
- **AND** the final file SHALL be byte-identical to the source

#### Scenario: Chunk at the wrong offset
- **WHEN** a client sends a chunk whose `Upload-Offset` does not match the stored offset
- **THEN** the system SHALL respond 409 and keep the stored offset

#### Scenario: Upload by another user
- **WHEN** a user sends a chunk to an upload created by another user
- **THEN** the system SHALL respond 404

### Requirement: Resumable chunk size
Every resumable-upload chunk except the last SHALL be a whole multiple of 5 MiB. The system SHALL advertise this multiple in its `OPTIONS` response and refuse other chunk sizes without storing them.

#### Scenario: Chunk that is not a multiple of 5 MiB
- **WHEN** a client sends a 1 MiB chunk that does not complete the upload
- **THEN** the system SHALL respond 400 and keep the stored offset

#### Scenario: Short final chunk
- **WHEN** a client sends a 1 MiB chunk that completes the upload
- **THEN** the system SHALL accept it

### Requirement: Atomic commit
A file or new version SHALL become visible only when all its bytes are stored. The node, version, blob reference and event SHALL be written in one transaction, the event flagged for audit when the action is audited; the audit chain entry SHALL be appended from that event after commit. A failure SHALL leave no visible partial file and no event.

#### Scenario: Failure before commit
- **WHEN** the database transaction fails after the last chunk is stored
- **THEN** no new version SHALL be visible and the client SHALL receive a 5xx it can retry

### Requirement: Content hashing and dedup
The system SHALL compute the SHA-256 of the plaintext during upload. Within one tenant, outside confidential folders, an upload whose content already exists SHALL reuse the existing blob and increase its reference count instead of storing a second copy.

#### Scenario: Same file uploaded twice
- **WHEN** a user uploads the same 100 MiB file into two folders of one tenant
- **THEN** both files SHALL reference one blob with reference count 2

#### Scenario: Confidential folder
- **WHEN** the same content is uploaded into a confidential folder
- **THEN** the system SHALL store a separate blob

### Requirement: Pre-commit extension point
The upload pipeline SHALL include a pre-commit step that can accept or reject a version before it becomes visible. In phase 1 this step SHALL accept every upload; hooks attach to it in phase 5.

#### Scenario: Phase 1 pipeline
- **WHEN** any upload completes in phase 1
- **THEN** the pre-commit step SHALL accept it without delay
