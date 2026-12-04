# file-download Specification

## Purpose
Stream decrypted file content with Range and conditional-request support, failing safely on corrupted segments and destroyed keys.

## Requirements

### Requirement: Streamed download
The system SHALL return a file's current or a named version's plaintext by streaming it from blob storage and decrypting it on the serving node, without buffering the whole file in memory. Downloads SHALL NOT redirect clients to blob storage.

#### Scenario: Download a 5 GB file
- **WHEN** a user downloads a 5 GB file
- **THEN** the bytes SHALL match the uploaded file and the serving node's memory use SHALL stay bounded independent of file size

#### Scenario: Download without access
- **WHEN** a user downloads a file in a drive they cannot access
- **THEN** the system SHALL respond 404 and record the denial in the audit log

### Requirement: Range requests
The system SHALL support single byte-range requests, decrypting only the encrypted segments that overlap the range.

#### Scenario: Read the last 100 bytes
- **WHEN** a client requests `Range: bytes=-100`
- **THEN** the system SHALL respond 206 with the last 100 plaintext bytes and a correct `Content-Range`

#### Scenario: Unsatisfiable range
- **WHEN** a client requests a range starting beyond the file size
- **THEN** the system SHALL respond 416 with `Content-Range: bytes */<size>`

#### Scenario: Several ranges
- **WHEN** a client requests more than one range, or a range in a unit other than bytes
- **THEN** the system SHALL ignore the `Range` header and respond 200 with the whole content

### Requirement: Conditional download
Downloads SHALL carry an ETag tied to the version and honor `If-None-Match` and `If-Range`.

#### Scenario: Unchanged content
- **WHEN** a client downloads with `If-None-Match` equal to the current version's ETag
- **THEN** the system SHALL respond 304 without reading blob storage

#### Scenario: Resume after the file changed
- **WHEN** a client sends `If-Range` with an old ETag after a new version was uploaded
- **THEN** the system SHALL return the full new version with status 200

### Requirement: Integrity on read
Decryption SHALL authenticate every segment. A segment that fails authentication SHALL abort the stream and be reported as an error, never served.

#### Scenario: Corrupted blob
- **WHEN** a stored segment has been altered
- **THEN** the download SHALL abort at that segment and the system SHALL log an integrity error
