## ADDED Requirements

### Requirement: Each tenant lives on exactly one shard
The system SHALL store all of a tenant's database rows on exactly one PostgreSQL shard at any time, and a catalog SHALL record which shard that is. Blob storage, the identity and authorization service, IPFS, Arweave and the KMS SHALL remain shared by all shards. An installation configured with a single database SHALL behave as one shard and need no catalog configuration.

#### Scenario: Two tenants on two shards
- **WHEN** an installation has shards `s0` and `s1`, tenant A is placed on `s0` and tenant B on `s1`
- **THEN** every row of tenant A SHALL exist only in `s0`'s database and every row of tenant B only in `s1`'s
- **AND** both tenants' encrypted blobs SHALL be stored in the same blob store under their own tenant prefixes

#### Scenario: Single-database installation
- **WHEN** only `database.url` is configured
- **THEN** the system SHALL run with one shard and keep the catalog in that database
- **AND** every API, S3, WebDAV, MCP and site request SHALL behave as before sharding

### Requirement: Requests reach only their tenant's shard
Every request SHALL run its database work on the shard that owns its tenant. A shard SHALL refuse a transaction for a tenant it does not own, whatever placement the routing node believed, so that a request for tenant A can never read or write tenant B's shard. A refused transaction SHALL be retried once after the routing node re-reads the placement; nothing it did SHALL be visible.

#### Scenario: Stale routing cache
- **WHEN** tenant A has moved from `s0` to `s1` and an API node still caches A on `s0`
- **AND** a member of A lists a folder through that node
- **THEN** `s0` SHALL refuse the transaction, the node SHALL re-read A's placement and serve the listing from `s1`

#### Scenario: Tenant B's caller uses tenant A's identifiers (denied)
- **WHEN** an admin of tenant B on `s1` calls every operation with identifiers of tenant A on `s0`
- **THEN** every answer SHALL be 404, a 400 refusal for inputs bound to A, or a success that contains nothing of A
- **AND** no statement of the request SHALL run on `s0`

#### Scenario: Misconfigured shard URL (denied)
- **WHEN** the configured URL of shard `s1` points at the database of shard `s0`
- **THEN** the node SHALL refuse to route any tenant to `s1` and report `s1` as not ready
- **AND** no request SHALL read or write through that connection

### Requirement: Entry points without a tenant resolve through the catalog
Share-link tokens, file-request tokens, S3 and WebDAV access keys and site slugs SHALL be resolved to their tenant through the catalog, and the owning shard SHALL re-check the token or key before answering. An unknown, revoked or stale key SHALL get the same answer as an unknown key does without sharding. Site slugs and organizations SHALL be unique across all shards.

#### Scenario: Share link on another shard
- **WHEN** an anonymous client opens a share link of a tenant placed on `s1` through any API node
- **THEN** the node SHALL serve the shared content from `s1`

#### Scenario: Unknown or revoked share link (denied)
- **WHEN** an anonymous client opens a share link that was never issued, or was revoked
- **THEN** the answer SHALL be the 404 an unknown link gets, with the same rate limits

#### Scenario: Site slug taken on another shard (denied)
- **WHEN** a tenant on `s0` publishes a site with slug `docs` and a tenant on `s1` publishes another site with slug `docs`
- **THEN** the second publish SHALL be refused with a conflict

### Requirement: New tenants are placed by policy
The first request of a new organization SHALL create its tenant on one shard chosen by the placement policy among shards that accept new tenants, unless an operator pre-placed the organization on a shard. Concurrent first requests SHALL create exactly one tenant. Every tenant's object-key prefix SHALL be unique across shards.

#### Scenario: Weighted placement
- **WHEN** shard `s0` holds 10 tenants with weight 1, shard `s1` holds 10 tenants with weight 2, and a new organization signs in
- **THEN** its tenant SHALL be placed on `s1`

#### Scenario: Pre-placed organization
- **WHEN** an operator pre-places organization `acme` on `s0` and its first user signs in
- **THEN** the tenant SHALL be created on `s0`

#### Scenario: Shard closed to new tenants
- **WHEN** shard `s1` does not accept new tenants
- **THEN** no new tenant SHALL be placed on `s1`

#### Scenario: Concurrent first requests
- **WHEN** ten first requests of one organization arrive at once on different API nodes
- **THEN** exactly one tenant SHALL exist, on one shard, with one personal drive per user

### Requirement: Background work runs per shard
Every job, singleton task, audit chain writer and webhook dispatcher SHALL run per shard: on each shard, each singleton SHALL run on at most one node and fail over within 30 seconds, and job claims SHALL take only jobs of tenants that shard owns. Background work SHALL never change rows of a tenant the shard does not own or that is being moved, except to drain the audit chain, webhook dispatch and relationship outbox of a tenant whose writes are fenced.

#### Scenario: Singletons led independently per shard
- **WHEN** two worker nodes serve shards `s0` and `s1`
- **THEN** each singleton task SHALL have exactly one holder on `s0` and exactly one holder on `s1`
- **AND** killing the holder of `trash.purge` on `s0` SHALL move only `s0`'s lock

#### Scenario: Work skips a tenant that is not owned
- **WHEN** tenant A is being imported into `s1` or has departed from `s0`
- **THEN** no job, purge, expiry, retention or garbage-collection task on that shard SHALL change any row of A or delete any of A's stored objects

### Requirement: Change cursors stay valid across shards and moves
Change-feed cursors, SSE `Last-Event-ID` values and webhook dispatch positions SHALL be per tenant and SHALL keep working after the tenant moves to another shard: no event SHALL be skipped or repeated. Consistency tokens SHALL identify the tenant's placement, and a token from an earlier placement SHALL be served from the primary.

#### Scenario: Cursor resumes after a move
- **WHEN** a client holds a change cursor of tenant A, A moves from `s0` to `s1`, and new changes happen on `s1`
- **THEN** listing changes with the cursor SHALL return the events after the cursor that were made on `s0` and then those made on `s1`, in order, each once

#### Scenario: SSE stream across a move
- **WHEN** a client watches tenant A's changes and A is cut over to `s1`
- **THEN** the stream SHALL end, and reconnecting with the last event ID SHALL continue without a gap or duplicate

#### Scenario: Consistency token from the old shard
- **WHEN** a client sends a consistency token issued before tenant A moved
- **THEN** the read SHALL be served from `s1`'s primary

### Requirement: Schema and readiness across shards
A migration run SHALL apply the catalog's migrations and then every shard's, report the result per shard and apply nothing on a second run. A node SHALL be ready while the catalog and at least one shard are usable. A shard that is unreachable or behind the binary's schema SHALL be marked unavailable, and only its tenants SHALL get a retryable 503 `shard_unavailable`.

#### Scenario: One shard behind
- **WHEN** shard `s1` lacks a migration the binary embeds
- **THEN** `/readyz` SHALL stay 200 and name `s1` as not ready
- **AND** requests of `s1`'s tenants SHALL get 503 `shard_unavailable` with `Retry-After`, while `s0`'s tenants are served

#### Scenario: Catalog down
- **WHEN** the catalog database is unreachable and placements are cached
- **THEN** cached tenants SHALL keep being served and `/readyz` SHALL answer 503 naming `catalog`

### Requirement: One shard's failure is isolated
The loss of one shard's database SHALL affect only the tenants placed on it. Other tenants' requests, jobs, events and singleton tasks SHALL continue, and the affected tenants SHALL recover without operator action when the shard returns.

#### Scenario: Shard down under load
- **WHEN** shard `s1`'s primary is stopped during a mixed load run
- **THEN** requests of `s0`'s tenants SHALL see no 5xx beyond the retry budget
- **AND** requests of `s1`'s tenants SHALL get 503 `shard_unavailable` within 3.5 seconds (the shard pool's 3-second acquire timeout plus request overhead) rather than hang
- **AND** within 30 seconds of `s1`'s return its tenants SHALL be served and its singletons led again

### Requirement: Shard configuration from files
The system SHALL accept a catalog connection and a set of named shards, each with its primary, audit-writer and optional replica connections. Every connection string SHALL be accepted only from the environment or from a file named by the matching `*_file` setting, never logged. Configuring both the single-database form and the shard form SHALL be a configuration error.

#### Scenario: Two shards from files
- **WHEN** `database.catalog.url_file`, `database.shards.s0.url_file` and `database.shards.s1.url_file` name readable files
- **THEN** the node SHALL start with two shards and print no connection string in its logs or `config` output

#### Scenario: Both forms set (denied)
- **WHEN** `database.url` and `database.shards.s0.url_file` are both set
- **THEN** the node SHALL refuse to start and name both settings
