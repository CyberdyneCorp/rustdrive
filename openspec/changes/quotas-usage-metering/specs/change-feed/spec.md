## MODIFIED Requirements

### Requirement: Read-time authorization of events
The change API SHALL return only events for nodes the caller can read at the time of the request. Quota events, which name no node, SHALL be returned only to callers who hold `drive.admin.quotas` at the time of the request or, for a user-scope event, are the user it names, and only when the request is not narrowed to a drive.

#### Scenario: Events from an inaccessible drive
- **WHEN** a user lists changes while other users change files in drives the user cannot access
- **THEN** none of those events SHALL be returned

#### Scenario: Quota event for a member
- **WHEN** a member without `drive.admin.quotas` lists changes after the tenant crossed 95 %
- **THEN** the tenant-scope `quota.warning` event SHALL NOT be returned
