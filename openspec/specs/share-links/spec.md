# share-links Specification

## Purpose
Sharing by link: links scoped to one file or folder subtree, with optional password, expiry and download limits, that stop working when their creator loses access, can be listed and revoked, and record their activity.

## Requirements

### Requirement: Create a share link
A user with `manage` on a file or folder SHALL be able to create a share link through `POST /v1/files/{id}/links` with role `view`, `comment` or `edit`, and optionally an expiry time, a password and a maximum download count. The response SHALL return the link URL with a token of at least 128 bits of randomness exactly once. The system SHALL store only a hash of the token, and a hash of the password if one is set.

#### Scenario: Create a view link with expiry
- **WHEN** an owner creates a `view` link on folder A expiring in 7 days
- **THEN** the response SHALL contain a URL of the form `/s/{token}` and the link's settings
- **AND** later reads of the link list SHALL NOT reveal the token

#### Scenario: Non-manager cannot create a link
- **WHEN** a viewer of file F requests a share link
- **THEN** the system SHALL respond with HTTP 403

### Requirement: Link resolution is scoped to its subtree
`GET /v1/s/{token}` SHALL resolve the token locally to its node, role and constraints, without a ReBAC check. A link SHALL grant its role on that node and its descendants only. It SHALL NOT grant any access to ancestors, siblings or other drives.

#### Scenario: Browse inside a folder link
- **WHEN** an anonymous client opens a `view` link to folder A and lists subfolder A/B
- **THEN** the listing SHALL succeed and return A/B's children

#### Scenario: Escape the link subtree
- **WHEN** a client holding a link to folder A requests a node outside A using that link
- **THEN** the system SHALL respond with HTTP 404

#### Scenario: View link cannot write
- **WHEN** a client holding a `view` link attempts to upload into the linked folder
- **THEN** the system SHALL respond with HTTP 403

### Requirement: Link constraints are enforced
An expired link, a revoked link or a link whose download cap is reached SHALL resolve to HTTP 410. A password-protected link SHALL require the password, sent in the `Rustdrive-Link-Password` header, before any content or listing is returned; without it the response SHALL be HTTP 401 with code `password_required`. Failed password attempts SHALL be rate limited per token and per client IP. Unknown tokens SHALL respond with HTTP 404 in the same time as wrong passwords, so tokens cannot be probed.

#### Scenario: Expired link
- **WHEN** a client opens a link after its expiry time
- **THEN** the system SHALL respond with HTTP 410 and return no node data

#### Scenario: Download cap reached
- **WHEN** a link with a cap of 3 downloads has served 3 downloads and a fourth is requested
- **THEN** the system SHALL respond with HTTP 410

#### Scenario: Password not sent
- **WHEN** a client opens a password-protected link without the password header
- **THEN** the system SHALL respond with HTTP 401 and code `password_required`, and return no node data

#### Scenario: Wrong password
- **WHEN** a client submits a wrong password 10 times within a minute
- **THEN** further attempts from that IP on that token SHALL receive HTTP 429 until the window passes

### Requirement: Links stop working when the creator loses access
Resolving a link SHALL fail with HTTP 410 when the link's creator no longer holds `manage` on the linked node, or when the node is trashed or deleted.

#### Scenario: Creator's access revoked
- **WHEN** the creator of a link to file F loses `manage` on F
- **THEN** the link SHALL resolve to HTTP 410

### Requirement: Manage and revoke links
A user with `manage` on a node SHALL be able to list its links with role, expiry, download count and creator, and to revoke any of them. Revocation SHALL take effect on the next resolution on every node.

#### Scenario: Revoke a link
- **WHEN** an owner revokes a link
- **THEN** the next request with that token SHALL receive HTTP 410

### Requirement: Link activity is recorded
Creating and revoking a link SHALL write `link.created` and `link.revoked` events and audit entries. Each download through a link SHALL write an audit entry with the link id, node, client IP and time.

#### Scenario: Download through a link is audited
- **WHEN** an anonymous client downloads file F through a link
- **THEN** the audit log SHALL contain an entry naming the link id and F
