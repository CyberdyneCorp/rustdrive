## ADDED Requirements

### Requirement: Quota and metering in operator answers
The tenant list, the tenant answer and the usage report SHALL give each tenant's logical used bytes, effective limit, plan, plan status and level next to the physical bytes and blobs, so an operator sees the deduplication saving. `GET /v1/operator/usage/snapshots?org&from&to` SHALL page through daily snapshots of one or every tenant, with physical bytes, under the partial-results rule; it SHALL be read-only and need the operator permission.

#### Scenario: Tenant with a plan
- **WHEN** an operator reads a tenant on plan `pro` with 400 GB logical and 250 GB physical bytes
- **THEN** the answer SHALL show logical 400 GB, physical 250 GB, plan `pro` and the plan's limit

#### Scenario: Snapshots with a failed shard
- **WHEN** an operator lists snapshots of every tenant and shard `s1` does not answer within 5 seconds
- **THEN** the answer SHALL hold the other shards' rows and name `s1` in `shardsFailed`

#### Scenario: Tenant admin calls the operator snapshots
- **WHEN** a tenant admin without the install-wide operator permission calls `GET /v1/operator/usage/snapshots`
- **THEN** the system SHALL refuse it and return no snapshot
