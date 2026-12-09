# access-keys Specification

## Purpose
Scoped, revocable machine credentials (S3 access keys and WebDAV app passwords) that let non-interactive clients reach a drive without the account password, with expiry, last-used tracking and brute-force protection.

## Requirements

### Requirement: Issue access keys and app passwords
The system SHALL let an authenticated user create credentials for non-OAuth protocols: an S3 access key (key ID + secret) or a WebDAV app password. Each credential SHALL belong to exactly one user and tenant and SHALL act with that user's Pyloros identity. The secret SHALL be returned once at creation and never again.

#### Scenario: Create an S3 access key
- **WHEN** a signed-in member calls `POST /v1/access-keys` with `kind: s3`
- **THEN** the system SHALL return a key ID and a secret access key
- **AND** a later `GET /v1/access-keys` SHALL list the key without its secret

#### Scenario: Create a WebDAV app password
- **WHEN** a signed-in member calls `POST /v1/access-keys` with `kind: webdav` and a label
- **THEN** the system SHALL return a generated app password once
- **AND** the stored record SHALL hold only a hash of the password

#### Scenario: Guest cannot create credentials
- **WHEN** a user whose product role is `rustdrive:guest` calls `POST /v1/access-keys`
- **THEN** the system SHALL respond `403` with a problem+json body
- **AND** no credential SHALL be created

#### Scenario: Credential formats
- **WHEN** a credential is created
- **THEN** its key ID SHALL be `RDK` followed by 17 base32 characters (`A-Z`, `2-7`), unique across the deployment
- **AND** an S3 secret access key SHALL be 40 characters and an app password 32 base32 characters

### Requirement: Credential scopes
A credential SHALL support an optional read-only scope and an optional root folder. A credential scoped to a root folder SHALL only reach that folder's subtree. A read-only credential SHALL be refused every write. Scopes SHALL narrow access and never widen it: every request SHALL still pass the ReBAC check for the owning user.

#### Scenario: Folder-scoped key reaches only its subtree
- **WHEN** a key scoped to folder `/Projects` lists or reads a path outside `/Projects`
- **THEN** the request SHALL be denied
- **AND** the denial SHALL be written to the audit log

#### Scenario: Read-only key refuses writes
- **WHEN** a read-only credential attempts a PUT, DELETE, COPY, MOVE or multipart upload
- **THEN** the request SHALL be denied with the protocol's access-denied error
- **AND** no version, node or event SHALL be created

#### Scenario: Scope cannot exceed the user's own access
- **WHEN** a user creates a key scoped to a folder they can only read
- **AND** uses that key to write into the folder
- **THEN** the write SHALL be denied by the ReBAC check

#### Scenario: Scope root outside the user's access is refused
- **WHEN** a user requests a key scoped to a folder they cannot read, or to a node of another tenant
- **THEN** the system SHALL respond `404`, as for any node the caller cannot read
- **AND** no credential SHALL be created

#### Scenario: Scope root that is not a folder is refused
- **WHEN** a user requests a key scoped to a file, or to a folder in the trash
- **THEN** the system SHALL respond `400`
- **AND** no credential SHALL be created

### Requirement: Revocation, expiry and last-used tracking
A credential SHALL support an optional expiry time and SHALL be revocable by its owner or a tenant admin. A revoked or expired credential SHALL be refused on its next request on any node. The system SHALL record the time of each credential's last successful use.

#### Scenario: Revoked key is refused immediately
- **WHEN** the owner calls `DELETE /v1/access-keys/{id}`
- **THEN** the next request signed with that key on any node SHALL be refused
- **AND** a revocation event and audit entry SHALL be written

#### Scenario: Expired key is refused
- **WHEN** a request uses a credential whose `expires_at` is in the past
- **THEN** the request SHALL be refused as unauthenticated

#### Scenario: Last-used time is visible
- **WHEN** a credential authenticates a request successfully
- **THEN** `GET /v1/access-keys` SHALL show a `last_used_at` no older than one minute before that request

#### Scenario: Another user cannot revoke my key
- **WHEN** a member who is not a tenant admin tries to revoke another user's credential
- **THEN** the system SHALL respond `404`
- **AND** the credential SHALL stay active

### Requirement: Credentials never replace the account password
App passwords and access keys SHALL be independent of the user's Pyloros account password. The S3 and WebDAV endpoints SHALL NOT accept the account password or OAuth refresh tokens.

#### Scenario: Account password is rejected on WebDAV
- **WHEN** a WebDAV client sends Basic auth with the user's Pyloros account password
- **THEN** the request SHALL be refused as unauthenticated

### Requirement: Brute-force protection
The system SHALL rate-limit failed authentication attempts per credential ID and per client IP on the S3 and WebDAV endpoints.

#### Scenario: Repeated failures are throttled
- **WHEN** a client sends more than the configured number of failed authentications within the window
- **THEN** further attempts from that IP or for that key ID SHALL be refused with `429` (S3: `SlowDown`) until the window passes

#### Scenario: Wrong S3 signatures count as failures
- **WHEN** a client sends S3 requests for an existing key ID signed with a wrong secret
- **THEN** each `SignatureDoesNotMatch` answer SHALL count as a failed authentication for that key ID and client IP
