## ADDED Requirements

### Requirement: Deleting preserved objects
DeleteObject and DeleteObjects on a file under a legal hold or minimum retention SHALL move it to the trash as for any file, without revealing that it is preserved. An S3 request refused because content is preserved SHALL get `403 AccessDenied`.

#### Scenario: Delete a held object
- **WHEN** a client with write access deletes the key of a held file
- **THEN** the system SHALL respond `204`, and the file SHALL be in the trash with all its versions

## MODIFIED Requirements

### Requirement: Unsupported operations fail explicitly
Operations outside the supported set (bucket policies, ACL writes, object lock, lifecycle, replication, versioning configuration) SHALL return `501 NotImplemented`, never a silent success. PutObject, CopyObject and CreateMultipartUpload SHALL accept the canned ACL `private` as a no-op and SHALL refuse any other `x-amz-acl` value and any `x-amz-grant-*` header with `501 NotImplemented`, writing nothing. PutObject, CopyObject and CreateMultipartUpload SHALL refuse any `x-amz-object-lock-*` header, and DeleteObject and DeleteObjects any governance-bypass header and any version ID other than `null`, with `501 NotImplemented` and without changing anything (per key for a version ID in DeleteObjects).

#### Scenario: Bucket policy write
- **WHEN** a client calls PutBucketPolicy
- **THEN** the system SHALL respond `501 NotImplemented`

#### Scenario: Public canned ACL on a write
- **WHEN** a client puts an object with `x-amz-acl: public-read`
- **THEN** the system SHALL respond `501 NotImplemented` and SHALL NOT create the object

#### Scenario: Private canned ACL on a write
- **WHEN** a client puts an object with `x-amz-acl: private`
- **THEN** the object SHALL be written as without the header

#### Scenario: Lock header on a write
- **WHEN** a client puts an object with `x-amz-object-lock-mode: COMPLIANCE`
- **THEN** the system SHALL respond `501 NotImplemented` and SHALL NOT create the object

#### Scenario: Delete of one version
- **WHEN** a client deletes a key with a version ID
- **THEN** the system SHALL respond `501 NotImplemented` and the file SHALL NOT be trashed
