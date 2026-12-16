# webhooks Specification

## Purpose
Outbound webhook subscriptions: Standard Webhooks-signed, at-least-once deliveries with backoff, an authorization re-check at delivery, SSRF-safe egress, a delivery log with replay, and audited changes.

## Requirements

### Requirement: Webhook subscription management
The system SHALL let a principal with the `drive.webhooks.manage` permission (held by tenant admins; granted to others by the organization) create, list, update, disable and delete webhook subscriptions through `/v1/webhooks`. A subscription SHALL have a `targetUrl` and a filter on drives, folder subtrees, event kinds and mime types. On creation the system SHALL return a signing secret exactly once and store it sealed.

#### Scenario: Create a subscription
- **WHEN** a user with `drive.webhooks.manage` posts `{targetUrl: "https://hooks.example.com/rd", filter: {folderIds: [F], kinds: ["file.created"]}}`
- **THEN** the system SHALL respond `201` with the subscription ID and a signing secret
- **AND** later reads of the subscription SHALL NOT return the secret

#### Scenario: Missing permission
- **WHEN** a user without `drive.webhooks.manage` posts to `/v1/webhooks`
- **THEN** the system SHALL respond `403` with a problem+json body and create nothing

#### Scenario: Filter on a folder the owner cannot read
- **WHEN** a user creates a subscription whose filter names a folder they cannot read
- **THEN** the system SHALL respond `404`, as for any node the caller cannot read, and create nothing

### Requirement: Signed deliveries
The system SHALL deliver each matching event as an HTTP POST signed per the Standard Webhooks specification, with `webhook-id`, `webhook-timestamp` and `webhook-signature` (HMAC-SHA256) headers. The body SHALL contain event IDs and changed fields, never file content.

#### Scenario: Receiver verifies a delivery
- **WHEN** a matching `file.created` event is committed
- **THEN** the target SHALL receive a POST whose `webhook-signature` verifies with the subscription secret over `webhook-id.webhook-timestamp.body`
- **AND** the body SHALL NOT contain file bytes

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

### Requirement: At-least-once delivery with backoff
The system SHALL retry failed deliveries (network error, timeout or non-2xx response) with exponential backoff for up to 24 hours. Each attempt SHALL reuse the same `webhook-id` so receivers can deduplicate. After failures persist for the full 24 hours, the system SHALL auto-disable the subscription and emit an event telling the owner.

#### Scenario: Transient failure then success
- **WHEN** the target returns `503` twice and then `200`
- **THEN** the event SHALL be delivered three times with the same `webhook-id`
- **AND** the delivery log SHALL show two failed attempts and one success

#### Scenario: Sustained failure disables the subscription
- **WHEN** every attempt to a target fails for 24 hours
- **THEN** the subscription SHALL be marked inactive and no further deliveries SHALL be attempted until it is re-enabled

### Requirement: Delivery log and replay
The system SHALL expose each subscription's delivery attempts at `GET /v1/webhooks/{id}/deliveries`: event, attempt number, status, response code and time. `POST /v1/webhooks/{id}/replay?from=<cursor>` SHALL re-deliver every matching event after that cursor that is still within retention. Each delivery-log entry whose event is still within retention SHALL carry a change-feed cursor just before its event, so a client can replay from that entry without knowing a cursor.

#### Scenario: Replay after an outage
- **WHEN** a receiver was down and the owner calls replay from cursor C
- **THEN** every matching event after C SHALL be delivered again, subject to the authorization re-check

#### Scenario: Replay by someone else
- **WHEN** a user who does not own the subscription and is not a tenant admin calls replay
- **THEN** the system SHALL respond `404`

### Requirement: SSRF-safe egress
Webhook requests SHALL use HTTPS only. The system SHALL resolve the target host, refuse to connect if any resolved address is loopback, private, link-local, unique-local or a cloud metadata address, and connect only to the address it checked. When a tenant egress allowlist is set, only listed hosts SHALL be reachable. Each request SHALL time out after 10 seconds, read at most 1 MiB of response, and not follow redirects.

#### Scenario: Private address rejected at creation
- **WHEN** a user creates a subscription with `targetUrl: "http://10.0.0.5/hook"` or `https://169.254.169.254/`
- **THEN** the system SHALL respond `422` with code `egress_blocked` and create nothing

#### Scenario: DNS rebinding blocked at delivery
- **WHEN** a target host resolved to a public address at creation but resolves to `127.0.0.1` at delivery time
- **THEN** the system SHALL NOT connect and SHALL record the attempt as `blocked_egress`

#### Scenario: Host outside the allowlist
- **WHEN** a tenant has an egress allowlist that does not include the target host
- **THEN** the delivery SHALL NOT be attempted and SHALL be recorded as `blocked_egress`

#### Scenario: Redirect not followed
- **WHEN** the target responds `302` to an internal address
- **THEN** the system SHALL NOT follow the redirect and SHALL treat the attempt as failed

### Requirement: Webhook changes are audited
Creating, updating, disabling, deleting and replaying a subscription SHALL each write an audit log entry with the actor and the subscription ID.

#### Scenario: Audit entry on create
- **WHEN** a user creates a subscription
- **THEN** the tenant audit log SHALL contain an entry for that action with the actor and subscription ID
