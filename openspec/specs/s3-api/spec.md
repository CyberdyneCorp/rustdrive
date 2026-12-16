# s3-api Specification

## Purpose
The S3-compatible gateway: SigV4 and presigned requests over drives mapped to buckets, listing, object read/write, multipart upload, tags and metadata, explicit errors for unsupported operations, and compatibility with common S3 clients.

## Requirements

### Requirement: SigV4 authentication
The S3 endpoint SHALL authenticate every request with AWS Signature Version 4, using Rustdrive-issued access keys, signed either in the `Authorization` header or in the query string (a presigned URL). Unsigned (anonymous) requests SHALL be refused.

#### Scenario: Valid signature
- **WHEN** a client signs a request with an active access key and correct secret
- **THEN** the request SHALL run as the key's owner, within the key's scope

#### Scenario: Bad signature
- **WHEN** the signature does not match
- **THEN** the system SHALL respond `403 SignatureDoesNotMatch`

#### Scenario: Signature for another region
- **WHEN** a request is signed for a region other than `s3.region`
- **THEN** the system SHALL refuse it with `400 AuthorizationHeaderMalformed`

#### Scenario: Anonymous request
- **WHEN** a request carries no signature
- **THEN** the system SHALL respond `403 AccessDenied`

### Requirement: Presigned URLs
A presigned URL SHALL be verified on every use like a header signature: its access key SHALL be looked up again, so the key's revocation, expiry and scope apply to URLs already handed out. `X-Amz-Expires` SHALL be at most seven days. Presigned URLs SHALL reach the S3 gateway, which decrypts as for any request; presigned URLs straight to RustFS remain reserved for published plaintext (D8).

#### Scenario: Presigned URL after revocation
- **WHEN** a client uses a presigned URL whose access key was revoked after the URL was made
- **THEN** the system SHALL respond `403 InvalidAccessKeyId` and return no content

#### Scenario: Presigned URL outside the key's scope
- **WHEN** a presigned URL made with a key limited to folder `F` names an object outside `F`
- **THEN** the system SHALL refuse it as it refuses that key's signed requests

#### Scenario: Presigned URL validity
- **WHEN** a presigned URL has expired, or its `X-Amz-Expires` exceeds seven days
- **THEN** the system SHALL refuse it

### Requirement: Bucket and key mapping
Each drive the user can read SHALL appear as a bucket, named by the drive's slug (unique in the tenant, DNS-compatible, kept across renames); the caller's own personal drive SHALL be the bucket `personal`, and other users' personal drives SHALL NOT be buckets. A tenant admin SHALL be able to define a bucket alias that maps to a folder. An object key SHALL be the `/`-separated path of a file under the bucket root. ListBuckets SHALL return only buckets whose root the caller can read.

#### Scenario: ListBuckets returns readable drives
- **WHEN** a user with access to drives `personal` and `team-docs` calls ListBuckets
- **THEN** the response SHALL list exactly those two buckets (plus aliases the user can read)

#### Scenario: Bucket alias for a folder
- **WHEN** a bucket alias `invoices` maps to folder `/Finance/Invoices`
- **AND** a client gets key `2026/jan.pdf` from bucket `invoices`
- **THEN** the system SHALL return the file at `/Finance/Invoices/2026/jan.pdf`

#### Scenario: Unreadable bucket
- **WHEN** a user requests a bucket for a drive they cannot read
- **THEN** the system SHALL respond `404 NoSuchBucket` and SHALL NOT reveal that the drive exists

### Requirement: Listing with prefix and delimiter
ListObjectsV2 SHALL support `prefix`, `delimiter=/`, `max-keys`, `continuation-token` and `start-after`, and ListObjects (version 1) `prefix`, `delimiter=/`, `max-keys` and `marker`. An empty `delimiter` or `continuation-token` SHALL count as absent. With `delimiter=/` it SHALL return direct children as objects and subfolders as common prefixes. Results SHALL include only nodes the caller can read and SHALL exclude trashed nodes.

#### Scenario: Folder-style listing
- **WHEN** a client lists bucket `team-docs` with `prefix=reports/` and `delimiter=/`
- **THEN** files directly in `reports/` SHALL be returned as `Contents`
- **AND** subfolders SHALL be returned as `CommonPrefixes`

#### Scenario: Unreadable children are hidden
- **WHEN** a folder contains a file the caller has no read permission on
- **THEN** that file SHALL NOT appear in the listing

#### Scenario: Pagination
- **WHEN** a listing has more results than `max-keys`
- **THEN** the response SHALL set `IsTruncated=true` and a `NextContinuationToken` that returns the next page

#### Scenario: Version-one pagination
- **WHEN** a ListObjects (version 1) listing has more results than `max-keys`
- **THEN** the response SHALL set `IsTruncated=true` and a `NextMarker` that, sent as `marker`, returns the next page

### Requirement: Object read operations
GetObject and HeadObject SHALL return the current version's decrypted bytes and metadata. GetObject SHALL support `Range`, `If-Match`, `If-None-Match`, `If-Modified-Since` and `If-Unmodified-Since`; a `304 Not Modified` SHALL carry the `ETag` and `Last-Modified` headers. The ETag SHALL be stable for a given version.

#### Scenario: Ranged read
- **WHEN** a client sends GetObject with `Range: bytes=1048576-2097151`
- **THEN** the system SHALL respond `206` with exactly those plaintext bytes

#### Scenario: Read without permission
- **WHEN** a caller without read permission sends GetObject
- **THEN** the system SHALL respond `403 AccessDenied`
- **AND** the denial SHALL be written to the audit log

### Requirement: Object write operations
PutObject SHALL create the file (and missing parent folders) or add a new version to an existing file. CopyObject SHALL copy within or across buckets the caller can access, without re-uploading bytes. DeleteObject and DeleteObjects SHALL move files to trash. Every write SHALL go through the shared upload, version and trash use cases: it is encrypted, versioned, evented and audited exactly like a REST upload.

#### Scenario: Put creates a version
- **WHEN** a client puts key `a/b.txt` where `a/b.txt` already exists
- **THEN** the file SHALL get a new version
- **AND** a `version.created` event SHALL be written

#### Scenario: Put creates missing folders
- **WHEN** a client puts key `x/y/z.txt` and folders `x` and `x/y` do not exist
- **THEN** both folders and the file SHALL be created

#### Scenario: Delete goes to trash
- **WHEN** a client deletes key `a/b.txt`
- **THEN** the file SHALL be trashed, restorable through the REST API, and SHALL no longer appear in listings

#### Scenario: Deleting a key the caller cannot see
- **WHEN** a caller deletes a key naming a file they cannot read, or one outside their credential's folder
- **THEN** the system SHALL answer as for a missing key (`204`, or `Deleted` in DeleteObjects), trash nothing, and write the denial to the audit log

#### Scenario: Write without permission
- **WHEN** a caller with only read permission on the folder puts an object
- **THEN** the system SHALL respond `403 AccessDenied` and nothing SHALL be written

#### Scenario: Copy reuses the blob
- **WHEN** a client copies a 1 GB object to another key
- **THEN** the new file's version SHALL reference the same blob, without the bytes being uploaded again

#### Scenario: DeleteObjects key limit
- **WHEN** a DeleteObjects request names more than 1000 keys
- **THEN** the system SHALL respond `400 MalformedXML` and delete none of them

### Requirement: Multipart upload
The S3 endpoint SHALL support CreateMultipartUpload, UploadPart, UploadPartCopy, CompleteMultipartUpload, AbortMultipartUpload, ListParts and ListMultipartUploads. UploadPartCopy SHALL refuse a source range outside the source object with `416 InvalidRange`. Upload state SHALL survive a restart of the node that started it, and any node SHALL accept further parts. Incomplete uploads SHALL be aborted after a configurable expiry.

#### Scenario: Parts on different nodes
- **WHEN** a client uploads part 1 to node A and part 2 to node B, then completes the upload on node A
- **THEN** the file SHALL contain both parts in order

#### Scenario: Abort leaves nothing behind
- **WHEN** a client aborts a multipart upload
- **THEN** no node, version or event SHALL be created, and staged data SHALL be removed

#### Scenario: A retried completion commits once
- **WHEN** a client sends CompleteMultipartUpload again, on any node, while its first completion is still streaming
- **THEN** the second request SHALL fail with `409 OperationAborted` and the object SHALL get exactly one new version

#### Scenario: A folder-scoped credential and other uploads
- **WHEN** a credential limited to folder `F` lists, lists the parts of, or aborts an upload of its user's whose key lies outside `F`
- **THEN** the upload SHALL not be listed and the other requests SHALL fail with `404 NoSuchUpload`, leaving the upload intact

### Requirement: Tags and user metadata
PutObjectTagging, GetObjectTagging and DeleteObjectTagging SHALL read and write the file's `s3.tags` metadata namespace. `x-amz-meta-*` headers SHALL be stored in the `s3.meta` namespace and returned on Get and Head. Metadata namespaces starting with `s3.` SHALL be writable only through the S3 endpoint; the REST API and MCP SHALL refuse writes to them with `403` and SHALL still return them to readers.

#### Scenario: Tags round-trip through metadata
- **WHEN** a client sets tag `project=apollo` on an object
- **THEN** `GET /v1/files/{id}/metadata/s3.tags` SHALL return `{"project": "apollo"}`

#### Scenario: REST cannot write the S3 namespaces
- **WHEN** an editor sends `PUT /v1/files/{id}/metadata/s3.tags`
- **THEN** the system SHALL respond `403` and the tags SHALL be unchanged

### Requirement: Unsupported operations fail explicitly
Operations outside the supported set (bucket policies, ACL writes, object lock, lifecycle, replication, versioning configuration) SHALL return `501 NotImplemented`, never a silent success. PutObject, CopyObject and CreateMultipartUpload SHALL accept the canned ACL `private` as a no-op and SHALL refuse any other `x-amz-acl` value and any `x-amz-grant-*` header with `501 NotImplemented`, writing nothing.

#### Scenario: Bucket policy write
- **WHEN** a client calls PutBucketPolicy
- **THEN** the system SHALL respond `501 NotImplemented`

#### Scenario: Public canned ACL on a write
- **WHEN** a client puts an object with `x-amz-acl: public-read`
- **THEN** the system SHALL respond `501 NotImplemented` and SHALL NOT create the object

#### Scenario: Private canned ACL on a write
- **WHEN** a client puts an object with `x-amz-acl: private`
- **THEN** the object SHALL be written as without the header

### Requirement: Client compatibility
The S3 endpoint SHALL pass the project's selected ceph/s3-tests subset and the rclone, aws-cli and mc smoke suites in CI.

#### Scenario: Conformance in CI
- **WHEN** CI runs the s3-tests subset against the compose stack
- **THEN** every selected test SHALL pass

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
