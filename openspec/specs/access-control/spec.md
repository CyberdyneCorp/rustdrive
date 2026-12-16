# access-control Specification

## Purpose
Who may do what to which file or folder: a relationship-based permission model (organization, drive, folder, file) evaluated by Pyloros, inherited down the folder tree and kept consistent across moves, enforced identically by every interface (REST, S3, WebDAV, MCP, CLI, TUI), and applied to listings and the change feed so a caller only ever sees what they may read.

## Requirements

### Requirement: Relationship-based permission model
The system SHALL decide access to drives, folders and files with a relationship model in the identity provider. The model has types `group`, `drive`, `folder` and `file`, and permissions `read`, `comment`, `write` and `manage`. Each permission SHALL imply the weaker ones: `manage` ⇒ `write` ⇒ `comment` ⇒ `read`. The system SHALL be the only writer of relationships for these types.

#### Scenario: Editor can write and read
- **WHEN** a user holds the `editor` relation on a file
- **THEN** checks for `write`, `comment` and `read` on that file SHALL be allowed
- **AND** a check for `manage` SHALL be denied

#### Scenario: Viewer cannot write
- **WHEN** a user holds only the `viewer` relation on a file and attempts to rename it
- **THEN** the system SHALL reject the request with HTTP 403 and a problem+json body
- **AND** the file SHALL be unchanged

### Requirement: Inheritance along the folder tree
A permission granted on a folder SHALL apply to every descendant file and folder through the `parent` relation. A drive organizer SHALL hold `manage` on every node in the drive. A drive member, member group or member organization SHALL hold `read` on every node in the drive.

#### Scenario: Folder share reaches nested file
- **WHEN** a user is granted `viewer` on folder A and file F sits in A/B/
- **THEN** the user SHALL be able to read F

#### Scenario: Drive organizer manages nested folder
- **WHEN** a user is an organizer of a shared drive
- **THEN** the user SHALL be allowed to delete any folder in that drive permanently

#### Scenario: Sibling folder stays private
- **WHEN** a user is granted `viewer` on folder A only
- **THEN** reading a file in sibling folder C SHALL be denied with HTTP 404, so the file's existence is not revealed

### Requirement: Moves keep inheritance consistent
Moving a node SHALL replace its single `parent` relationship. Effective permissions on the moved subtree SHALL follow the new parent from the moment the move commits. Grants made directly on moved nodes SHALL be kept.

#### Scenario: Move out of a shared folder
- **WHEN** file F is moved from a folder shared with user U to a folder U cannot access
- **THEN** U's next read of F SHALL be denied
- **AND** a direct grant on F to another user SHALL still apply

### Requirement: Every interface enforces the same checks
Every operation that reads or changes a node SHALL check the required permission before acting, whichever interface it arrives through. Reads and downloads SHALL require `read`. Uploads, edits and trash SHALL require `write`. Permanent delete, sharing changes and ownership transfer SHALL require `manage`. A move SHALL require `write` on the node, its current parent and the destination folder.

#### Scenario: Download without read permission
- **WHEN** a user without `read` on file F requests `GET /v1/files/{F}/content`
- **THEN** the system SHALL respond with HTTP 404 and stream no bytes

#### Scenario: Move into a folder without write
- **WHEN** a user with `write` on file F moves it into folder D where the user has only `read`
- **THEN** the system SHALL reject the move with HTTP 403 and leave F in place

#### Scenario: Permanent delete requires manage
- **WHEN** an editor of file F requests `DELETE /v1/files/{F}`
- **THEN** the system SHALL reject the request with HTTP 403

### Requirement: Filtered listings
Folder listings and searches SHALL return only nodes the caller can `read`. Pagination SHALL stay stable: a page SHALL never contain an unreadable node, and the next-page cursor SHALL continue after the last node checked. The children of one page SHALL be checked in bulk requests, never with one request per child.

#### Scenario: Mixed-permission folder
- **WHEN** a folder holds 10 children and the caller can read 6 of them through direct grants, without read on the folder
- **THEN** the listing SHALL contain exactly those 6 children

#### Scenario: Listing latency budget
- **WHEN** a folder with 1,000 children is listed page by page in the perf budget test
- **THEN** p99 latency per page SHALL be under 150 ms with the identity provider co-located

### Requirement: Change feed filtered by current access
Change-feed reads SHALL return only events for nodes the caller can `read` at read time. An event for a node the caller lost access to SHALL be omitted, and the cursor SHALL still advance past it.

#### Scenario: Access revoked before read
- **WHEN** user U's access to file F is revoked and U then reads the change feed from a cursor before F's last update
- **THEN** no event for F SHALL appear in the response
- **AND** `next_cursor` SHALL point past those events

### Requirement: Decision cache with cross-node invalidation
A cached single-object decision SHALL be used for at most 5 seconds. Any relationship write SHALL drop the affected cached decisions on the writing node before the write is acknowledged. Every other node SHALL drop them within 2 seconds of the commit, driven by the event stream.

#### Scenario: Revocation on the same node
- **WHEN** an owner revokes user U's grant through node N and U's next request hits node N
- **THEN** that request SHALL be denied even if a cached allow existed

#### Scenario: Revocation on another node
- **WHEN** an owner revokes user U's grant through node N and U's next request hits node M more than 2 seconds later
- **THEN** that request SHALL be denied even if node M held a cached allow

### Requirement: Product-level RBAC permissions
The system SHALL read the roles `rustdrive:admin`, `rustdrive:member` and `rustdrive:guest` and their permissions from verified token claims. Product actions SHALL require the matching permission: `drive.create_shared` to create a shared drive, `drive.admin.audit` to read the tenant audit log, and `drive.admin.groups` to administer groups. A `rustdrive:guest` SHALL NOT own a personal drive or create shared drives.

#### Scenario: Member creates a shared drive
- **WHEN** a token carrying `drive.create_shared` calls `POST /v1/drives` with kind `shared`
- **THEN** the drive SHALL be created and the caller SHALL become its organizer

#### Scenario: Guest denied shared drive creation
- **WHEN** a `rustdrive:guest` token calls `POST /v1/drives` with kind `shared`
- **THEN** the system SHALL respond with HTTP 403

### Requirement: Tenant isolation in authorization
A relationship SHALL never connect a subject or object of one tenant to an object of another tenant. Checks across tenants SHALL be denied without consulting the relationship graph.

#### Scenario: Cross-tenant share attempt
- **WHEN** an owner in tenant A tries to grant `viewer` to a user who belongs only to tenant B
- **THEN** the system SHALL reject the grant with HTTP 422 and write no relationship

### Requirement: Denied decisions are audited
Every denied authorization decision on a node or a product action SHALL be recorded in the tenant audit log with actor, action, target and time. A denial SHALL NOT include file content.

#### Scenario: Denied download recorded
- **WHEN** a user is denied a download of file F
- **THEN** the audit log SHALL contain an entry with that actor, action `file.download`, target F and outcome `denied`

### Requirement: Authorization fails closed
If the identity provider cannot be reached or returns an error, and no valid cached decision exists, the system SHALL deny the request with HTTP 503 and a problem+json body. It SHALL NOT allow access on error.

#### Scenario: Identity provider down
- **WHEN** the ReBAC check endpoint times out for an uncached decision
- **THEN** the request SHALL fail with HTTP 503 and no data SHALL be returned

### Requirement: Bounded bulk checks
A request that needs many authorization decisions SHALL split them into bulk requests of at most 25 items. It SHALL send at most 4 of them at a time, and concurrent ratings SHALL share a fixed allowance of additional requests. Each decision SHALL be applied to the object it was asked for.

#### Scenario: Large rating on a slow identity provider
- **WHEN** 200 nodes are checked while the identity provider takes 9 ms per item
- **THEN** every bulk request SHALL finish within the 1 s request timeout, and the 200 decisions SHALL be ready within 500 ms

#### Scenario: Denied items keep their place
- **WHEN** a rating split into several bulk requests holds nodes the caller cannot read among nodes they can
- **THEN** exactly the unreadable nodes SHALL be denied

#### Scenario: Many ratings at once
- **WHEN** 20 ratings of 400 nodes run at the same time
- **THEN** at most 20 bulk requests plus the shared allowance of 8 SHALL be in flight

### Requirement: Bulk checks fail closed
A request that needs several bulk requests SHALL succeed only if every item was decided. A failed, partial or undetermined bulk request SHALL fail the whole request with HTTP 503 and SHALL NOT count as a denial or an allow.

#### Scenario: One bulk request fails
- **WHEN** one of a rating's bulk requests times out, or leaves one item undecided
- **THEN** the request SHALL answer HTTP 503 `unavailable`, whatever the other bulk requests answered
