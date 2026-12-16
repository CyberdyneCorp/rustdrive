# change-feed Specification

## Purpose
Record every state change in a transactional event log and expose it through a cursor-based change API that clients use to sync.

## Requirements

### Requirement: Transactional event per state change
Every use case that changes state SHALL write exactly one event row in the same database transaction as the change. Events SHALL carry tenant, drive, node, actor, kind, changed fields and time, and SHALL NOT carry file content. Phase 1 event kinds SHALL include `file.created`, `file.updated`, `file.moved`, `file.renamed`, `file.trashed`, `file.restored`, `file.deleted` and `version.created`.

#### Scenario: Rolled-back change
- **WHEN** a rename fails and its transaction rolls back
- **THEN** no `file.renamed` event SHALL exist

#### Scenario: Committed change
- **WHEN** a rename commits
- **THEN** exactly one `file.renamed` event SHALL exist with the old and new name

### Requirement: Cursor-based change API
The system SHALL provide a start cursor and a change list that returns events after a cursor in commit order, with the next cursor. Clients SHALL be able to filter by drive. Repeating a request with the same cursor SHALL return the same events.

#### Scenario: Resume after disconnect
- **WHEN** a client fetches a start cursor, five changes happen, and the client lists changes from that cursor
- **THEN** it SHALL receive the five events in commit order and a cursor after the fifth

### Requirement: Read-time authorization of events
The change API SHALL return only events for nodes the caller can read at the time of the request. Quota events, which name no node, SHALL be returned only to callers who hold `drive.admin.quotas` at the time of the request or, for a user-scope event, are the user it names, and only when the request is not narrowed to a drive.

#### Scenario: Events from an inaccessible drive
- **WHEN** a user lists changes while other users change files in drives the user cannot access
- **THEN** none of those events SHALL be returned

#### Scenario: Quota event for a member
- **WHEN** a member without `drive.admin.quotas` lists changes after the tenant crossed 95 %
- **THEN** the tenant-scope `quota.warning` event SHALL NOT be returned

### Requirement: Event retention
Events SHALL be retained for a configurable number of days (default 30). A cursor older than the retention window SHALL be rejected with 410 so the client performs a full resync.

#### Scenario: Expired cursor
- **WHEN** a client presents a cursor older than the retention window
- **THEN** the system SHALL respond 410 with code `cursor_expired`
