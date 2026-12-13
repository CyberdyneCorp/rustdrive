# sharing Specification

## Purpose
Sharing files and folders with people and groups: grants with a role, listing, changing and revoking them, always at least one owner, ownership transfer, the Shared with me view, and every sharing change recorded as an event and in the audit log.

## Requirements

### Requirement: Grant access to a node
A user with `manage` on a file or folder SHALL be able to grant a role on it to a user, a group or an organization of the same tenant through `POST /v1/files/{id}/permissions`. User grants SHALL accept the roles `viewer`, `commenter`, `editor` and `owner`. Group grants SHALL accept `viewer` and `editor`. Organization grants SHALL accept `viewer`. The grant SHALL take effect when the request returns.

#### Scenario: Share folder with a user as editor
- **WHEN** the owner of folder A grants `editor` to user U
- **THEN** the response SHALL return the new permission with its id, subject and role
- **AND** U SHALL be able to upload into A immediately

#### Scenario: Share with a group
- **WHEN** the owner grants `viewer` on file F to group G
- **THEN** every member of G SHALL be able to read F

#### Scenario: Non-manager cannot share
- **WHEN** an editor of file F tries to grant `viewer` to another user
- **THEN** the system SHALL respond with HTTP 403 and write no relationship

#### Scenario: Unsupported role for subject type
- **WHEN** a manager tries to grant `editor` to an organization
- **THEN** the system SHALL respond with HTTP 422 naming the allowed roles

### Requirement: List, change and revoke grants
A user with `read` on a node SHALL be able to list its direct grants. Inherited grants SHALL be listed with the ancestor they come from. A user with `manage` SHALL be able to change the role of a direct grant (`PATCH`) or revoke it (`DELETE`). Revoking SHALL remove the access the grant gave from the moment the request returns.

#### Scenario: Inherited grant shown with its source
- **WHEN** a viewer lists permissions on file F, and F inherits `editor` for user U from folder A
- **THEN** the list SHALL include U's `editor` role marked as inherited from A

#### Scenario: Revoke removes access
- **WHEN** the owner revokes user U's `viewer` grant on file F
- **THEN** U's next read of F SHALL be denied

#### Scenario: Revoking an inherited grant at the child is rejected
- **WHEN** a manager tries to delete, on file F, a grant that F inherits from folder A
- **THEN** the system SHALL respond with HTTP 409 and point to A as the grant's source

### Requirement: A node keeps at least one owner
A file or folder in a personal drive SHALL always have at least one owner. The owner of a personal drive SHALL own every node in it through the drive and keep `manage` whatever the node's grants say; owner grants SHALL make further owners. The last owner grant of a node SHALL NOT be revoked or downgraded by anyone but the drive's owner, who MAY do so because the node stays theirs. Nodes in a shared drive SHALL be owned by the drive, and drive organizers SHALL hold `manage`.

#### Scenario: Remove the only owner
- **WHEN** user U, who holds the only `owner` grant on a file in O's personal drive, tries to downgrade it to `editor`
- **THEN** the system SHALL respond with HTTP 409 and keep the grant

#### Scenario: The drive owner is never locked out
- **WHEN** O, the owner of a personal drive, revokes the only `owner` grant on a file in it, held by user U
- **THEN** the grant SHALL be revoked
- **AND** O SHALL keep `manage` on the file

### Requirement: Transfer ownership
The owner of a node in a personal drive SHALL be able to transfer ownership to another user of the same tenant through `POST /v1/files/{id}/transfer-ownership`. The caller's own grant SHALL become `editor` unless the request names another lesser role. A folder transfer SHALL move ownership of the folder only; descendants keep their owners and inherit access as before.

#### Scenario: Transfer to a colleague
- **WHEN** user O, who holds an `owner` grant on file F in another user's personal drive, transfers F to user U
- **THEN** U SHALL hold `owner` on F
- **AND** O SHALL hold `editor` on F and no longer `manage` it

#### Scenario: The drive owner transfers
- **WHEN** the owner of the personal drive holding file F transfers F to user U
- **THEN** U SHALL hold `owner` on F
- **AND** the drive's owner SHALL hold an `editor` grant on F and keep `manage` through the drive

#### Scenario: Non-owner cannot transfer
- **WHEN** an editor of file F requests an ownership transfer
- **THEN** the system SHALL respond with HTTP 403

### Requirement: Shared with me
`GET /v1/shared-with-me` SHALL list nodes shared directly with the caller, with a group the caller belongs to, or with the caller's organization. Nodes in the caller's own drives SHALL be excluded. Results SHALL be paginated with a cursor and ordered by share time, newest first. Organization and group shares SHALL be included up to 10,000 candidates per request; past that bound the response SHALL say that the list is truncated.

#### Scenario: Direct share appears
- **WHEN** user U is granted `viewer` on file F by another user
- **THEN** F SHALL appear first in U's shared-with-me list

#### Scenario: Revoked share disappears
- **WHEN** U's only grant on F is revoked
- **THEN** F SHALL no longer appear in U's shared-with-me list

### Requirement: Sharing changes are recorded as events and audited
Each grant, role change, revocation and ownership transfer SHALL write a `permission.added` or `permission.removed` event in the same transaction as the change, and an audit log entry with actor, subject, role and target.

#### Scenario: Grant produces an event
- **WHEN** a manager grants `viewer` on file F to user U
- **THEN** the change feed SHALL contain a `permission.added` event for F naming U and the role
- **AND** the audit log SHALL contain the matching entry

### Requirement: Relationship writes are reliable
A sharing change SHALL be committed locally together with an outbox entry. The outbox entry SHALL be delivered to the identity provider at least once, in commit order per node, and retried until it succeeds. A sharing request SHALL return only after the relationship write is acknowledged or the request fails with HTTP 503 and the local change is rolled back.

#### Scenario: Identity provider unavailable during a grant
- **WHEN** a manager grants access while the ReBAC write endpoint is unreachable past the request timeout
- **THEN** the request SHALL fail with HTTP 503
- **AND** neither the grant nor its shared-with-me entry SHALL exist afterward

### Requirement: Groups are administered by tenant admins
A caller with scope `rustdrive:admin` and the `drive.admin.groups` permission SHALL be able to create and delete groups of the tenant and to add and remove their members through `/v1/admin/groups`. Group names SHALL be unique within a tenant. Membership changes SHALL reach the relationship graph through the same outbox as grants, so a member's access through a group starts and ends when the request returns. Deleting a group SHALL end every grant made to it.

#### Scenario: Group member gains access
- **WHEN** an admin adds user U to group G, and G holds `viewer` on folder F
- **THEN** U SHALL be able to read F and its descendants once the request returns

#### Scenario: Member without the permission cannot administer groups
- **WHEN** a `rustdrive:member` token calls `POST /v1/admin/groups`
- **THEN** the system SHALL respond with HTTP 403
