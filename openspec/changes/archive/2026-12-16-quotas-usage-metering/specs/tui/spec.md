## ADDED Requirements

### Requirement: Storage usage and quota refusals
The browser screen's status line SHALL show the caller's used bytes against their tighter limit (their cap or the tenant limit), refreshed after transfers. A transfer refused with `quota_exceeded` SHALL be marked failed in the transfer queue with the scope and the free space, and SHALL NOT be retried automatically.

#### Scenario: Upload refused in the queue
- **WHEN** a user uploads a file into a tenant without room
- **THEN** the transfer SHALL show as failed with "quota exceeded" and the scope, and no retry SHALL start

#### Scenario: Status line
- **WHEN** a user with no cap browses a tenant using 30 GB of 100 GB
- **THEN** the status line SHALL show 30 GB of 100 GB
