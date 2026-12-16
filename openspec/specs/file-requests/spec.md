# file-requests Specification

## Purpose
Collecting files from people without an account: an upload-only request link with limits on file size, file count, total size, content-checked MIME types and expiry, abuse controls for anonymous uploads, a subfolder per uploader, and quarantine until the virus scan releases each file.

## Requirements

### Requirement: Create a file request
A user with `write` on a folder SHALL be able to create an upload-only file request through `POST /v1/folders/{id}/requests` with a title, instructions, maximum file size, maximum file count, allowed MIME types, whether sign-in is required, and an expiry time. The response SHALL return a link of the form `/r/{token}` exactly once. The system SHALL store only a hash of the token.

#### Scenario: Create a request
- **WHEN** an editor of folder A creates a request with max 10 files of 50 MiB each, PDFs only, expiring in 14 days
- **THEN** the response SHALL contain the `/r/{token}` link and the request's settings

#### Scenario: Viewer cannot create a request
- **WHEN** a user with only `read` on folder A tries to create a file request on A
- **THEN** the system SHALL respond with HTTP 403

### Requirement: Uploaders can only upload
A file-request token SHALL allow only `GET /v1/r/{token}` (title, instructions and limits) and `POST /v1/r/{token}/uploads`. It SHALL NOT allow listing, reading, downloading, overwriting or deleting any node, including files the same uploader sent.

#### Scenario: Uploader tries to list the folder
- **WHEN** a client holding a request token requests a listing of the target folder
- **THEN** the system SHALL respond with HTTP 404

#### Scenario: Uploader sends an allowed file
- **WHEN** a client uploads a 2 MiB PDF through a request that allows PDFs
- **THEN** the system SHALL respond with HTTP 201 and return only a receipt id, size and time

### Requirement: Uploads land in a per-uploader subfolder
Each upload SHALL be stored in a subfolder of the target folder named after the uploader and the date, as `<name or email> <YYYY-MM-DD>`. A signed-in uploader SHALL be named from their identity. An anonymous uploader SHALL give a name, which is shown with an "unverified" marker. A name collision SHALL never overwrite an existing file; the new file SHALL get a unique name.

#### Scenario: Two uploads by the same signed-in user on one day
- **WHEN** a signed-in user sends two files on 2026-12-03
- **THEN** both files SHALL be in subfolder `<their email> 2026-12-03` of the target folder

#### Scenario: Same file name uploaded twice
- **WHEN** an uploader sends `report.pdf` twice into the same subfolder
- **THEN** both files SHALL exist, the second with a distinct name

### Requirement: Request limits are enforced
The system SHALL reject uploads that exceed the maximum file size, the maximum file count, the total size cap, or that do not match the allowed MIME types. MIME type SHALL be checked from the content, not only from the client's declared type. An expired or closed request SHALL respond with HTTP 410. A request that requires sign-in SHALL reject anonymous uploads with HTTP 401.

#### Scenario: File too large
- **WHEN** an uploader sends a 60 MiB file to a request with a 50 MiB limit
- **THEN** the system SHALL reject it with HTTP 413 and store nothing

#### Scenario: Disallowed type disguised as PDF
- **WHEN** an uploader sends an executable named `invoice.pdf` to a PDF-only request
- **THEN** the system SHALL reject it with HTTP 415

#### Scenario: Anonymous upload to a sign-in request
- **WHEN** an anonymous client uploads to a request that requires sign-in
- **THEN** the system SHALL respond with HTTP 401

### Requirement: Anonymous upload abuse controls
Uploads through a file request SHALL be rate limited per client IP and per token. When a limit is exceeded, the system SHALL respond with HTTP 429 and a `Retry-After` header.

#### Scenario: Burst from one IP
- **WHEN** one IP sends more uploads per minute than the configured per-IP limit
- **THEN** further uploads from that IP SHALL receive HTTP 429 with `Retry-After`

### Requirement: Files are quarantined until scanned
An uploaded file SHALL stay invisible to the folder's users until the virus scan passes. A file flagged as infected SHALL be deleted, SHALL never become visible, and SHALL be recorded in the audit log. If the scanner is unavailable, the file SHALL stay quarantined and the scan SHALL be retried.

#### Scenario: Clean upload becomes visible
- **WHEN** an uploaded file passes the scan
- **THEN** it SHALL appear in the target folder's listing for users with `read`

#### Scenario: Infected upload
- **WHEN** an uploaded file matches the EICAR test signature
- **THEN** it SHALL never appear in any listing, and the audit log SHALL record the rejection

### Requirement: Owner is notified of uploads
When a file-request upload becomes visible, the system SHALL write a `file_request.upload_received` event with the request id, the new node id and the uploader's display name.

#### Scenario: Upload received event
- **WHEN** a scanned upload becomes visible in the target folder
- **THEN** the request owner's change feed SHALL contain a `file_request.upload_received` event for it

### Requirement: Manage file requests
The request creator and users with `manage` on the target folder SHALL be able to list, update, close and delete file requests. Closing a request SHALL make its link respond with HTTP 410 while keeping uploaded files.

#### Scenario: Close a request
- **WHEN** the owner closes a request
- **THEN** new uploads through its link SHALL receive HTTP 410
- **AND** files already uploaded SHALL remain in the folder

### Requirement: File-request uploads count against the request's creator
An upload through a file request SHALL count against the tenant's limit and the request creator's cap. When it would exceed either, the system SHALL refuse it with `507` and a generic message that reveals no usage figures, and SHALL store nothing.

#### Scenario: Request creator is at their cap
- **WHEN** an anonymous uploader sends a file through user O's request and O is at their cap
- **THEN** the system SHALL respond `507` with a message that the request cannot accept files now, without any byte counts
- **AND** no file, version or receipt SHALL be created
