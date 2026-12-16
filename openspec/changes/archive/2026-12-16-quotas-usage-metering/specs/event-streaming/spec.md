## MODIFIED Requirements

### Requirement: Authorization filtering at delivery time
The stream SHALL deliver an event only if the connected principal can read the event's node at the moment of delivery. Quota events, which name no node, SHALL be delivered only to principals holding `drive.admin.quotas` at the moment of delivery or, for a user-scope event, to the user it names, and only on streams not narrowed to a drive. Events SHALL carry IDs and changed fields, never file content.

#### Scenario: Access revoked mid-stream
- **WHEN** a client is watching a shared folder
- **AND** the owner removes the client's permission on that folder
- **THEN** the client SHALL NOT receive any later event for nodes in that folder

#### Scenario: Event for an unreadable node is withheld
- **WHEN** a file the client cannot read is updated in a drive the client watches
- **THEN** the client SHALL NOT receive that event

#### Scenario: Admin watches quota warnings
- **WHEN** an admin with `drive.admin.quotas` watches the stream without a drive filter and the tenant reaches its limit
- **THEN** the admin SHALL receive the `quota.exceeded` event

#### Scenario: Member does not receive quota events
- **WHEN** a member without `drive.admin.quotas` watches the stream and the tenant reaches its limit
- **THEN** the member SHALL NOT receive the `quota.exceeded` event
