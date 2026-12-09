## ADDED Requirements

### Requirement: Retryable shard errors
A write of a tenant whose move is fenced SHALL get 503 `tenant_moving`, and a request of a tenant whose shard is down, not ready or not served SHALL get 503 `shard_unavailable`. Both SHALL be problem documents with a `Retry-After` header, SHALL name no shard and no other tenant, and the refused request SHALL have changed nothing.

#### Scenario: Write during a move
- **WHEN** a member of a tenant whose move is fenced creates a folder
- **THEN** the response SHALL be 503 with `code` `tenant_moving` and `Retry-After`
- **AND** no folder SHALL be created

#### Scenario: Shard down
- **WHEN** the shard holding a tenant cannot be reached and a member lists a folder
- **THEN** the response SHALL be 503 with `code` `shard_unavailable` and `Retry-After`
- **AND** its `detail` SHALL not name the shard

### Requirement: Refusals by a shard are never denials
A shard refusing a transaction for a tenant it does not hold SHALL reach the client as `shard_unavailable`, never as a denial or a not-found. The S3, WebDAV and MCP interfaces SHALL answer `tenant_moving` and `shard_unavailable` as their own retryable "unavailable" errors.

#### Scenario: S3 client during a shard outage
- **WHEN** an S3 client of a tenant on an unreachable shard gets an object
- **THEN** the response SHALL be `503 ServiceUnavailable`, never `AccessDenied`
