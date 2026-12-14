## ADDED Requirements

### Requirement: Storage quota errors
An S3 write that would exceed the tenant's storage limit or the caller's cap SHALL fail with `403 QuotaExceeded`, a message naming the scope, and store nothing. PutObject and UploadPart SHALL be checked by their declared length before the body is read; CopyObject and CompleteMultipartUpload when they commit, and a refused completion SHALL keep the upload and its parts. Reads, listings, deletes, AbortMultipartUpload and tagging SHALL never fail with `QuotaExceeded`.

#### Scenario: Put past the limit
- **WHEN** a client puts a 2 GB object into a tenant with 1 GB free
- **THEN** the system SHALL respond `403 QuotaExceeded` before reading the body and SHALL create no file or version

#### Scenario: Completion past the limit
- **WHEN** a client completes a multipart upload whose parts total more than the free bytes
- **THEN** the system SHALL respond `403 QuotaExceeded`
- **AND** ListParts SHALL still list every part

#### Scenario: Delete at the limit
- **WHEN** a tenant is over its limit and a client deletes objects
- **THEN** the deletes SHALL succeed

#### Scenario: Credential without write permission at the limit
- **WHEN** a caller with only read permission on the folder puts an object into a full tenant
- **THEN** the system SHALL respond `403 AccessDenied`, not `QuotaExceeded`, and reveal nothing about usage
