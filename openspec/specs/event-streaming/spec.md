# event-streaming Specification

## Purpose
Live change events over Server-Sent Events, filtered by the reader's current permissions at delivery time, resumable from a cursor, bounded by keep-alives and connection limits, and served from any API node.

## Requirements

### Requirement: Live event stream over SSE
The system SHALL expose `GET /v1/changes/watch` as a Server-Sent Events stream that delivers the same events, in the same order and with the same payload shape, as `GET /v1/changes`. Each SSE message SHALL carry the event's cursor as its `id` field.

#### Scenario: Event pushed after a change
- **WHEN** an authenticated client is connected to `/v1/changes/watch` for a drive it can read
- **AND** another user renames a file in that drive
- **THEN** the client SHALL receive a `file.renamed` event within 2 seconds of the commit
- **AND** the message `id` SHALL equal the cursor that `GET /v1/changes` would return for that event

#### Scenario: Unauthenticated request rejected
- **WHEN** a client calls `/v1/changes/watch` without a valid access token
- **THEN** the system SHALL respond `401` with a problem+json body and SHALL NOT open a stream

### Requirement: Stream resume from a cursor
The system SHALL resume a stream from the cursor in the `Last-Event-ID` header or the `cursor` query parameter, delivering every event after that cursor before any new event. A cursor older than the event retention window SHALL be rejected with `410 Gone`.

#### Scenario: Reconnect without gaps
- **WHEN** a client disconnects after receiving the event with cursor C
- **AND** three events are committed while it is disconnected
- **AND** the client reconnects with `Last-Event-ID: C`
- **THEN** it SHALL receive exactly those three events, in commit order, before any later event

#### Scenario: Expired cursor
- **WHEN** a client reconnects with a cursor older than the retention window
- **THEN** the system SHALL respond `410 Gone` so the client performs a full resync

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

### Requirement: Stream filters
The stream SHALL accept the same `drive` filter as the change feed and an optional `kinds` filter. Only matching events SHALL be sent.

#### Scenario: Kind filter
- **WHEN** a client connects with `kinds=file.created,file.trashed`
- **AND** a `file.renamed` and a `file.created` event are committed
- **THEN** the client SHALL receive only the `file.created` event

### Requirement: Keep-alive and connection limits
The system SHALL send an SSE comment at least every 25 seconds on an idle stream. It SHALL limit concurrent streams per principal to a configurable number (default 10), rejecting further connections with `429` and a `Retry-After` header.

#### Scenario: Idle stream stays open
- **WHEN** no events match a client's stream for 60 seconds
- **THEN** the client SHALL have received at least two keep-alive comments and the connection SHALL remain open

#### Scenario: Too many streams
- **WHEN** a principal already holds the maximum number of open streams and opens one more
- **THEN** the system SHALL respond `429` with `Retry-After`

### Requirement: Delivery from any API node
A client connected to any API node SHALL receive events committed through any other node.

#### Scenario: Cross-node delivery
- **WHEN** a client is connected to API node A
- **AND** a file is created through API node B
- **THEN** the client SHALL receive the `file.created` event within 2 seconds of the commit
