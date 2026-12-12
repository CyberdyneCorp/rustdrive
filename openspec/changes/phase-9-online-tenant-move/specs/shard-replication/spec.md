## ADDED Requirements

### Requirement: Operators can check replication prerequisites
Operators SHALL be able to check, for a pair of shards, whether an online move between them is possible, without moving anything. The check SHALL report each missing prerequisite: a PostgreSQL version below 16, logical replication not enabled, too few free replication slots, senders or apply workers, unbounded WAL retention for replication slots, a missing replication role or its grants, a missing replication connection, and a destination connection not allowed to create subscriptions.

#### Scenario: Shards ready for online moves
- **WHEN** an operator checks replication from `s0` to `s1` and both meet every prerequisite
- **THEN** the check SHALL succeed and list the settings it found

#### Scenario: Unbounded WAL retention (denied)
- **WHEN** shard `s0` places no limit on the WAL a replication slot may retain
- **THEN** the check SHALL fail naming that setting, and no online move from `s0` SHALL start

### Requirement: Replication between shards uses least privilege and encryption
Replication between shards SHALL connect as a dedicated role that may only replicate and read the tables an online move publishes. The connection SHALL use TLS with server certificate and host name verification; another transport SHALL be refused unless an insecure transport is explicitly allowed for a test environment.

#### Scenario: Replication connection without verified TLS (denied)
- **WHEN** a shard's replication connection string does not require a verified TLS connection and insecure transport is not allowed
- **THEN** an online move from that shard SHALL be refused naming the setting

#### Scenario: Replication role reads tenant tables only
- **WHEN** the replication role's privileges are inspected on a migrated shard
- **THEN** it SHALL hold the replication attribute and read access to the published tables, and no other privilege

#### Scenario: Secrets stay on mover nodes
- **WHEN** the chart is rendered with replication and move-administration secrets for two shards
- **THEN** only worker pods SHALL mount them, as files, and no ConfigMap SHALL contain a connection string

### Requirement: Replication credentials come only from secret files
Replication and move-administration connection strings SHALL be accepted only from the environment or from files named by `*_file` settings, SHALL be available only to the nodes that run tenant moves, and SHALL never appear in logs, command output or the catalog.

#### Scenario: Connection strings never printed
- **WHEN** a worker node starts with replication and move-administration connection files for two shards
- **THEN** no connection string SHALL appear in its logs or its `config` output

### Requirement: Replication never fills a shard's disk
An online move SHALL require a limit on the WAL a replication slot may retain on its source shard, SHALL abort before its slots retain half of that limit, and SHALL abort when its slot is invalidated. An online move SHALL not start when its expected WAL retention exceeds that share, unless the operator forces it.

#### Scenario: Stalled destination
- **WHEN** the destination of an online move stops applying changes while the source keeps writing
- **THEN** the move SHALL abort before its slots retain half of the source's limit, and the slots SHALL be dropped

### Requirement: No replication object outlives its move
Every publication, subscription and replication slot an online move creates, including slots of interrupted table copies, SHALL be removed when the move cuts over or aborts, even if a shard was unreachable then. Each shard SHALL record its move replication objects, and a per-shard cleanup task SHALL remove and report any whose move has ended or is unknown to the catalog for over an hour. A shard SHALL not purge a departed tenant's rows while it holds a replication object for that tenant.

#### Scenario: Subscriber killed during the sync
- **WHEN** the destination's database is killed while an online move copies a tenant and the move then aborts
- **THEN** within one cleanup period neither shard SHALL hold a publication, subscription or slot of the move

#### Scenario: Subscriber restarted during the sync
- **WHEN** the destination's database crashes while an online move copies a tenant and comes back, and a table copy then stops on a slot left from before the crash
- **THEN** the move SHALL remove that slot and continue the copy rather than abort, and SHALL abort only when the copy keeps stopping after a bounded number of restarts or the sync outlasts its time limit

#### Scenario: Slot still held by the stopped copy
- **WHEN** a table copy stopped while the source still holds its slot for the stopped connection
- **THEN** the move SHALL release that slot before continuing, SHALL NOT count the attempt toward its restart limit, and SHALL never remove a slot that belongs to another move

#### Scenario: Copied table whose slot is gone
- **WHEN** a table's copy finished but its slot on the source is gone for several consecutive checks, so the copy can never finish
- **THEN** the move SHALL abort naming the table rather than wait until the sync outlasts its time limit

#### Scenario: Catalog restored without the move
- **WHEN** the catalog is restored from a backup that does not know a running online move
- **THEN** the cleanup task SHALL remove that move's replication objects after an hour, and the tenant SHALL stay writable on its source

#### Scenario: Purge while replicating (denied)
- **WHEN** a departed tenant's retention has passed on `s0` but `s0` still holds a replication object for it
- **THEN** the purge SHALL not delete any row of the tenant until the object is removed

### Requirement: Replication observability
The system SHALL expose, for running online moves and without any per-tenant label: replication lag in bytes and seconds, WAL retained by the move's slots, tables per copy state, replication errors and conflicts, fence attempts by outcome, fenced time by move mode, and replication objects found without a running move.

#### Scenario: Lag metrics during a move
- **WHEN** an online move from `s0` streams a tenant to `s1`
- **THEN** the worker running it SHALL expose the lag and retained-WAL series labelled with shard `s0` and no tenant label

#### Scenario: Orphaned slot alert
- **WHEN** a replication slot of an ended move stays on `s0` for an hour
- **THEN** the orphaned-object alert SHALL fire naming `s0`

### Requirement: Replication alerts
The system SHALL ship alerts for replication lag above the fence threshold for 30 minutes, retained WAL above 80 percent of the move's limit, an orphaned replication object for an hour, an online fence above 2 seconds, and a verification mismatch found after cut-over.

#### Scenario: Retained WAL alert
- **WHEN** the slots of an online move from `s0` retain more than 80 percent of the move's limit
- **THEN** the retained-WAL alert SHALL fire naming `s0`

### Requirement: Test topology with logical replication
Continuous integration and the Kubernetes test environment SHALL run two shards with logical replication enabled, a replication role, TLS between the shard servers and a network path between them. The load and chaos suites SHALL cover an online move under load, the destination's database killed during the copy, a slot exceeding its WAL limit, the mover killed in every online step, and the isolation of the replicated rows.

#### Scenario: Chaos leaves nothing behind
- **WHEN** any of the online-move chaos scenarios has run
- **THEN** every tenant's audit chain SHALL verify, and neither shard SHALL hold a replication object of a move that is not running
