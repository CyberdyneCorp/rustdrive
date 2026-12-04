# blob-encryption Specification

## Purpose
Encrypt every stored blob by default under a per-tenant key hierarchy, support confidential folders without deduplication, and provide key rotation and crypto-shredding.

## Requirements

### Requirement: Encryption by default
Every blob SHALL be encrypted on a Rustdrive node before it is written to blob storage. Blob storage SHALL never receive plaintext file content. There SHALL be no setting that disables encryption for file content.

#### Scenario: Inspect stored objects
- **WHEN** an operator reads a stored object directly from blob storage
- **THEN** its bytes SHALL be ciphertext with a format header and SHALL NOT contain the plaintext

### Requirement: Segmented authenticated format
Blobs SHALL use an authenticated encryption format of fixed-size plaintext segments (1 MiB) with a header naming the format version, cipher and key version. Segment nonces SHALL bind the segment index and a final-segment flag, so reordering, truncation or extension is detected.

#### Scenario: Tenant selects the FIPS-aligned cipher
- **WHEN** a tenant is configured for AES-256-GCM and already holds blobs written with the default cipher
- **THEN** new blobs SHALL be written with AES-256-GCM
- **AND** existing blobs SHALL still decrypt, because each header names its cipher

#### Scenario: Truncated blob
- **WHEN** the last segment of a stored blob is removed
- **THEN** decryption SHALL fail with an integrity error

#### Scenario: Swapped segments
- **WHEN** two segments of a stored blob are swapped
- **THEN** decryption SHALL fail with an integrity error

### Requirement: Key hierarchy
Each blob SHALL have its own data key (DEK), stored only wrapped by the tenant's key-encryption key (KEK). Each tenant KEK SHALL be wrapped by a master key held in the configured KMS. Unwrapped keys SHALL exist only in memory and SHALL be zeroized after use.

#### Scenario: Database leak
- **WHEN** an attacker obtains a database dump without KMS access
- **THEN** no DEK SHALL be recoverable from it

### Requirement: Per-tenant dedup
Outside confidential folders, blobs SHALL be identified by a per-tenant content locator derived from the plaintext hash and a tenant secret, so identical content dedups within a tenant and never across tenants. No DEK SHALL be shared across tenants. Simple uploads SHALL derive the DEK from the content; resumable uploads SHALL use a random DEK and still dedup by locator when they commit. The locator and the object name SHALL be distinct keyed hashes under distinct tenant secrets.

#### Scenario: Identical content in two tenants
- **WHEN** tenants A and B store byte-identical content
- **THEN** their blobs SHALL have different locators and different DEKs

### Requirement: Opaque object names
Object names in blob storage SHALL be a keyed hash with a tenant secret, so they reveal neither content hashes nor which tenant owns an object.

#### Scenario: Guess-and-confirm across tenants
- **WHEN** an operator knows the SHA-256 of a file and lists blob storage
- **THEN** no object name SHALL equal or be derivable from that hash without the tenant secret

### Requirement: Confidential folders
A folder marked confidential SHALL cause every version stored under it to use a random DEK and no dedup. Only users with manage access SHALL set or clear the flag, and it SHALL apply to new uploads only.

#### Scenario: Mark confidential without manage access
- **WHEN** a shared-drive member who is not an organizer marks a folder confidential
- **THEN** the system SHALL respond 403

### Requirement: Key rotation
An admin SHALL be able to rotate a tenant KEK. Rotation SHALL re-wrap all of the tenant's DEKs under the new KEK version without re-encrypting blob content, and SHALL be resumable if interrupted.

#### Scenario: Rotate and read
- **WHEN** an admin runs `rustdrive admin keys rotate` for a tenant and then downloads files written before rotation
- **THEN** the downloads SHALL succeed and every wrapped DEK SHALL name the new key version

### Requirement: Crypto-shredding
An admin SHALL be able to destroy a single blob's DEK or a whole tenant's KEK. After destruction the affected content SHALL be unreadable through every interface, and the operation SHALL be recorded in the audit log.

#### Scenario: Shred a blob
- **WHEN** an admin destroys a blob's DEK
- **THEN** every download of a version referencing that blob SHALL fail with 410 and code `content_destroyed`

#### Scenario: Shred without permission
- **WHEN** a non-admin attempts to destroy a key
- **THEN** the system SHALL respond 403 and record the denial
