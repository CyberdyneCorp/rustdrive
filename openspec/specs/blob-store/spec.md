# blob-store Specification

## Purpose
Defines the storage-agnostic contract for opaque blobs (put, get with ranges, head, delete, copy, multipart) that every S3-compatible backend must satisfy, verified by a shared conformance suite, so the rest of Rustdrive never depends on a specific object store.

## Requirements

### Requirement: Blob storage contract
The system SHALL store blob bytes only through a blob storage contract that supports: put an object, get an object as a stream, get a byte range, read size and existence (head), delete, list keys by prefix, and multipart upload (create, upload part, complete, abort). The contract SHALL treat bytes as opaque and SHALL NOT interpret or transform them. No component other than the blob storage adapter SHALL talk to the object store directly.

#### Scenario: Round trip
- **WHEN** a caller puts an object of 10 MiB under a key and then gets it
- **THEN** the bytes returned SHALL be identical to the bytes put

#### Scenario: Missing object
- **WHEN** a caller gets or heads a key that does not exist
- **THEN** the contract SHALL return a typed not-found result, distinct from a transport or permission error

### Requirement: Streaming without full buffering
Put, get and multipart operations SHALL stream data. Memory used by one transfer SHALL stay bounded by the stream chunk size and the multipart part size chosen by the caller, and SHALL NOT grow with object size.

#### Scenario: Large object
- **WHEN** a caller uploads a 2 GiB object through multipart with an 8 MiB part size
- **THEN** the peak memory attributable to that transfer SHALL stay below 64 MiB

### Requirement: Range reads
The contract SHALL return exactly the requested inclusive byte range of an object. A range past the end of the object SHALL return a typed range-not-satisfiable result.

#### Scenario: Middle range
- **WHEN** a caller reads bytes 1048576–2097151 of a 5 MiB object
- **THEN** it SHALL receive exactly those 1048576 bytes

#### Scenario: Range past end
- **WHEN** a caller reads from offset 6 MiB of a 5 MiB object
- **THEN** the contract SHALL return range-not-satisfiable

### Requirement: Multipart lifecycle
A multipart upload SHALL be invisible to get, head and list until it is completed. Aborting SHALL release its parts. Completing SHALL make the object visible atomically under its key.

#### Scenario: Incomplete upload not visible
- **WHEN** a caller uploads two parts and has not completed the upload
- **THEN** head on the target key SHALL return not-found

#### Scenario: Abort
- **WHEN** a caller aborts a multipart upload
- **THEN** completing it afterwards SHALL fail
- **AND** the target key SHALL remain not-found

### Requirement: Conditional copy within the store
The contract SHALL support a server-side copy from one key to another without streaming the bytes through the caller, and SHALL report success only once the destination is readable.

#### Scenario: Move staging to content key
- **WHEN** a caller copies a staging key to a content key and then deletes the staging key
- **THEN** a get on the content key SHALL return the original bytes
- **AND** a head on the staging key SHALL return not-found

### Requirement: Conformance across backends
One conformance suite SHALL exercise every requirement in this capability. It SHALL pass against RustFS and against MinIO, each at a pinned image version, on every CI run. An adapter or backend version that fails the suite SHALL NOT be used.

#### Scenario: CI run
- **WHEN** CI runs on a pull request
- **THEN** the conformance suite SHALL run against both RustFS and MinIO
- **AND** a failure on either backend SHALL fail the pipeline

### Requirement: Credentials and transport
The adapter SHALL authenticate to the object store with credentials from configuration and SHALL refuse plain HTTP endpoints unless an explicit development flag is set. A rejected credential SHALL surface as a typed permission error, not as not-found.

#### Scenario: Wrong credentials
- **WHEN** the adapter is configured with an invalid secret key and a caller heads any key
- **THEN** the contract SHALL return a permission error
- **AND** `/readyz` SHALL report the blob store as failing

#### Scenario: Plain HTTP refused in production mode
- **WHEN** the endpoint is `http://` and the development flag is not set
- **THEN** the process SHALL refuse to start and name the setting
