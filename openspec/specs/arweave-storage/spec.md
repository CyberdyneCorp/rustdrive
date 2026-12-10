# arweave-storage Specification

## Purpose
Permanent archival of a file's encrypted blob to Arweave after an explicit, cost-estimated confirmation, with confirmation tracking, an anchor-only mode, audit records, and erasure of permanent copies by crypto-shredding.

## Requirements

### Requirement: Cost estimate before upload
`POST /v1/files/{id}/arweave` without a confirmation token SHALL NOT upload anything. It SHALL return the estimated cost in tenant credits, the byte size, the mode, a statement that the upload is permanent, and a single-use confirmation token that expires after 10 minutes.

#### Scenario: Estimate returned
- **WHEN** a user with `drive.storage.arweave_upload` requests an archive without a confirmation token
- **THEN** the response SHALL contain the cost, size, a permanence notice and a confirmation token
- **AND** no data item SHALL be sent to Arweave

### Requirement: Confirmed archive of ciphertext
With a valid confirmation token, the system SHALL build an ANS-104 data item of the version's ciphertext with tags `Content-Type`, `App-Name: Rustdrive`, `Encrypted: true`, `Cipher` and `Key-Version`. It SHALL sign the item with the installation's Arweave wallet (tenants never supply a key), upload it through the configured transport, reserve the cost from tenant credits and return `202`.

#### Scenario: Archive confirmed
- **WHEN** the user repeats the request with the confirmation token
- **THEN** the system SHALL respond `202` and the storage state SHALL show Arweave state `pending`
- **AND** the uploaded data item SHALL carry the tag `Encrypted: true` and contain no plaintext

#### Scenario: Missing permission
- **WHEN** a user without `drive.storage.arweave_upload` requests an estimate or an archive
- **THEN** the system SHALL respond `403`

#### Scenario: Insufficient credits
- **WHEN** the tenant's credits are below the estimated cost
- **THEN** the system SHALL respond `402` with a problem+json body of code `insufficient_credits` and upload nothing

#### Scenario: Reused or expired token
- **WHEN** a confirmation token is used a second time or after it expired
- **THEN** the system SHALL respond `409` with code `confirmation_invalid` and upload nothing

### Requirement: Anchor-only mode
With `mode: "anchor"`, the system SHALL upload a data item that contains only the SHA-256 of the version's plaintext, its size, mime type and timestamp as proof of existence, and no file bytes.

#### Scenario: Anchor-only upload
- **WHEN** a user archives a file with `mode: "anchor"`
- **THEN** the data item SHALL contain the SHA-256 and metadata and SHALL NOT contain file content

### Requirement: Confirmation tracking
The system SHALL poll the bundler or gateway until the transaction is confirmed, then record the transaction ID and write an `arweave.confirmed` event. Uploads that are not confirmed within a configurable window SHALL be marked `failed` and their credits refunded.

#### Scenario: Confirmed
- **WHEN** the data item reaches the confirmation threshold
- **THEN** the file version's archive record SHALL hold the transaction ID and state `confirmed`, and an `arweave.confirmed` event SHALL be written

#### Scenario: Never confirmed
- **WHEN** an upload is not confirmed within the window
- **THEN** its state SHALL be `failed` and the debited credits SHALL be returned

### Requirement: Erasure of permanent copies by crypto-shredding
Destroying a version's DEK or the tenant KEK SHALL make archived ciphertext on Arweave unreadable through Rustdrive and with any key Rustdrive holds. The storage state SHALL then report the Arweave copy as `shredded`.

#### Scenario: Shredded archive
- **WHEN** a tenant admin crypto-shreds a version that has a confirmed Arweave copy
- **THEN** downloading that version SHALL fail with `410 Gone`
- **AND** the storage state SHALL show the Arweave copy as `shredded`

### Requirement: Archive actions are audited
Every estimate confirmation, archive and anchor SHALL write an audit entry with the actor, file, mode, cost and transaction ID once known.

#### Scenario: Audit entry
- **WHEN** a user confirms an archive
- **THEN** the audit log SHALL contain an entry with the actor, file, mode and cost
