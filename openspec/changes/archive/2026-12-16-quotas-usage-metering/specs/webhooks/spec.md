## MODIFIED Requirements

### Requirement: Authorization re-check at delivery
Before each delivery attempt the system SHALL check that the subscription owner can still read the event's node. If not, it SHALL skip the delivery and record it as `skipped_unauthorized`. For quota events, which name no node, the check SHALL be that the owner holds `drive.admin.quotas` or, for a user-scope event, is the user it names; they SHALL match only subscriptions filtering on no drive, folder or mime type.

#### Scenario: Owner lost access
- **WHEN** a subscription owner's access to folder F is removed
- **AND** a file is later created in F
- **THEN** no POST SHALL be sent for that event
- **AND** the delivery log SHALL show the event as `skipped_unauthorized`

#### Scenario: Owner lost the quota permission
- **WHEN** a subscription owner subscribed to `quota.exceeded` loses `drive.admin.quotas`
- **AND** the tenant later reaches its limit
- **THEN** no POST SHALL be sent for that event
- **AND** the delivery log SHALL show it as `skipped_unauthorized`

#### Scenario: Folder-filtered subscription
- **WHEN** an admin's subscription filters on folder F and the tenant crosses 80 %
- **THEN** the `quota.warning` event SHALL not be delivered to it
