# ipfs-storage Specification

## Purpose
Pinning a file's encrypted blob to IPFS with a verified, recorded CID, cluster-replicated pin state on multi-node installs, unpinning, an optional remote pinning service, and per-file storage-state reporting.

## Requirements

### Requirement: Pin a file's encrypted blob to IPFS
The system SHALL let a principal with the `drive.storage.pin_ipfs` permission and write access to a file request an IPFS pin through `POST /v1/files/{id}/ipfs/pin`. The pin SHALL contain the file's current version as stored ciphertext, never plaintext. The request SHALL return `202` and the pin SHALL complete in the background.

#### Scenario: Pin request accepted
- **WHEN** a user with `drive.storage.pin_ipfs` and write access requests a pin
- **THEN** the system SHALL respond `202`
- **AND** the file's storage state SHALL show IPFS state `pinning`

#### Scenario: Missing storage permission
- **WHEN** a user without `drive.storage.pin_ipfs` requests a pin
- **THEN** the system SHALL respond `403` and queue nothing

#### Scenario: No write access
- **WHEN** a user with `drive.storage.pin_ipfs` but only read access to the file requests a pin
- **THEN** the system SHALL respond `403` and queue nothing

#### Scenario: Content on IPFS is ciphertext
- **WHEN** a pin completes and the CID's bytes are fetched from IPFS
- **THEN** they SHALL equal the stored ciphertext and SHALL NOT contain the plaintext

### Requirement: CID verification and recording
The system SHALL add content with CIDv1 and raw leaves, verify that the CID IPFS returns matches the CID computed locally from the ciphertext, and only then pin it and record the CID on the file version's pin record (a blob is shared by every file with the same content, so the record never lives on the blob). On mismatch the pin SHALL fail and nothing SHALL be recorded as pinned.

#### Scenario: CID matches
- **WHEN** a pin completes
- **THEN** the recorded CID SHALL equal the CID computed by `ipfs add --cid-version=1 --raw-leaves` on the same bytes
- **AND** an `ipfs.pinned` event SHALL be written

#### Scenario: CID mismatch
- **WHEN** the IPFS node returns a CID different from the locally computed one
- **THEN** the pin state SHALL be `failed` with reason `cid_mismatch` and no `ipfs.pinned` event SHALL be written

### Requirement: Replicated pin state on multi-node installs
When more than one Rustdrive node runs, pins SHALL go through an IPFS Cluster so the pin set is replicated. The system SHALL refuse to start a multi-node worker set configured with a per-node Kubo sidecar and no cluster.

#### Scenario: Misconfigured multi-node install
- **WHEN** two worker nodes start with IPFS mode `sidecar` and no cluster endpoint
- **THEN** the worker role SHALL fail its readiness check with a configuration error naming IPFS Cluster

### Requirement: Unpin
`DELETE /v1/files/{id}/ipfs/pin` SHALL remove Rustdrive's pin and set the state to `unpinned`. It SHALL NOT promise removal from other IPFS nodes that fetched the content.

#### Scenario: Unpin
- **WHEN** a user with `drive.storage.pin_ipfs` and write access unpins a file
- **THEN** the pin SHALL be removed from the Rustdrive cluster and the state SHALL be `unpinned`

### Requirement: Optional remote pinning service
When a tenant admin configures a remote Pinning Service API endpoint, the system SHALL also pin the CID there and report the remote pin status separately. Every request to that endpoint SHALL go through the egress guard with the tenant allowlist.

#### Scenario: Remote pin
- **WHEN** a tenant has a remote pinning service configured and a pin completes locally
- **THEN** the CID SHALL be submitted to the remote service and its status SHALL appear in the file's storage state

### Requirement: Storage state reporting
`GET /v1/files/{id}/storage` SHALL return, for a user who can read the file, the RustFS presence, IPFS state and CID, remote pin state and Arweave state and transaction ID.

#### Scenario: Read storage state
- **WHEN** a user with read access requests the storage state of a pinned file
- **THEN** the response SHALL include IPFS state `pinned` and the CID

#### Scenario: No read access
- **WHEN** a user without read access requests the storage state
- **THEN** the system SHALL respond `404`
