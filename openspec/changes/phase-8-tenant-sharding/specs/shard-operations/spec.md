## ADDED Requirements

### Requirement: Operators manage shards and placements
Operators SHALL be able to list shards with their state and tenant counts, add a shard, close a shard to new tenants, drain it, list tenants with their shard, show one tenant's placement and moves, and pre-place an organization. These commands SHALL be available only through the deployment's administration command, not through tenant-facing APIs. Adding a shard SHALL record its identity in its database, so the shard refuses to be used under another name or by another installation.

#### Scenario: Add a shard
- **WHEN** an operator adds shard `s1` with a reachable empty database
- **THEN** `s1` SHALL be migrated, listed as active and available for placement once nodes are configured with it

#### Scenario: Reuse of another shard's database (denied)
- **WHEN** an operator adds shard `s2` with the database of shard `s1`
- **THEN** the command SHALL refuse and name the shard the database belongs to

#### Scenario: Tenant admin lists shards (denied)
- **WHEN** a tenant admin calls any REST, S3, WebDAV or MCP operation
- **THEN** no answer SHALL name a shard or another tenant

### Requirement: Cross-shard reports return partial results
Reports that span tenants (usage, job backlog, audit verification) SHALL query every shard, SHALL return each shard's result as soon as it is available, and SHALL name the shards that failed instead of failing as a whole.

#### Scenario: Report with a shard down
- **WHEN** shard `s1` is unreachable and an operator runs the usage report
- **THEN** the report SHALL include every tenant of `s0` and list `s1` under failed shards

### Requirement: Backups, restore and catalog rebuild
Each shard and the catalog SHALL be backed up and restored independently. The catalog's placements and routing keys SHALL be rebuildable from the shards, and a rebuild SHALL report every tenant whose ownership the shards disagree on instead of guessing.

#### Scenario: Catalog rebuild
- **WHEN** the catalog is restored from an older backup that predates tenant A's move to `s1`
- **AND** an operator runs the catalog rebuild
- **THEN** A's placement SHALL point at `s1` again and every share link of A SHALL open

#### Scenario: Two shards claim one tenant
- **WHEN** both `s0` and `s1` report tenant A as active
- **THEN** the rebuild SHALL leave A's placement unchanged, mark A unavailable and report the conflict

### Requirement: Per-shard observability
Metrics, logs and traces SHALL name the shard of every database-backed series and every request span, without any per-tenant metric label. The system SHALL expose shard readiness, catalog readiness, move states and step durations, and the time each tenant spent fenced, and SHALL ship alerts for a shard that is not ready, a move stuck in a step and a fence over budget.

#### Scenario: Shard label on pool metrics
- **WHEN** a node serves shards `s0` and `s1`
- **THEN** its connection-pool and job-queue metrics SHALL have one series per shard

#### Scenario: Shard down alert
- **WHEN** shard `s1` stays not ready for 2 minutes
- **THEN** the shard-down alert SHALL fire naming `s1`

### Requirement: Two-shard deployment and test topology
The Kubernetes chart SHALL configure a catalog and any number of shards with connection strings only from secrets, and its migration job SHALL migrate the catalog and every shard before new pods start. The test environment SHALL run two shards, and the load and chaos suites SHALL cover tenants on both shards, a shard outage and a tenant move under load.

#### Scenario: Install with two shards
- **WHEN** the chart is installed with a catalog and shards `s0` and `s1`
- **THEN** every pod SHALL become ready and the smoke test SHALL pass for one tenant on each shard

#### Scenario: Shard secrets never in ConfigMaps (denied)
- **WHEN** the chart is rendered with shard connection secrets
- **THEN** no ConfigMap SHALL contain a connection string, and every shard secret SHALL be mounted as a `*_FILE` file
