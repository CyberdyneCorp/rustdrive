## ADDED Requirements

### Requirement: Operators move a tenant online
An operator SHALL be able to move a tenant between shards in an online mode that copies the tenant's rows and streams its changes to the destination while the tenant keeps reading and writing on the source. The mode SHALL be `online`, `fenced` or `auto` (the default). An online move SHALL keep the fenced move's guarantees: one move per tenant, resumption by another node, operator-only access, verification before cut-over.

#### Scenario: Online move completes while the tenant writes
- **WHEN** an operator moves tenant A from `s0` to `s1` in online mode while members of A create and upload files
- **THEN** A's writes SHALL be accepted on `s0` until the fence
- **AND** after the move every request of A SHALL be served from `s1`, with every acknowledged write present

#### Scenario: Mover node dies during the sync
- **WHEN** the node running an online move is killed while the tenant's rows are being copied
- **THEN** the copy SHALL continue, and another worker node SHALL resume the move and finish it

#### Scenario: Tenant admin cannot start an online move (denied)
- **WHEN** a tenant admin calls any REST, S3, WebDAV or MCP operation to move their tenant
- **THEN** no such operation SHALL exist for them, and no move SHALL start

### Requirement: Only the tenant's rows are replicated
An online move SHALL replicate only rows of the moving tenant, and only inserts, updates and deletes; it SHALL never replicate a table truncation. Before streaming starts, the system SHALL check that what it publishes on the source covers exactly the tenant tables of the move manifest, each restricted to the moving tenant, and SHALL refuse to continue otherwise.

#### Scenario: Other tenants stay on the source
- **WHEN** tenants A and B live on `s0`, tenant C on `s1`, and A is moved online to `s1`
- **THEN** after the move `s1` SHALL hold no row of B in any table
- **AND** C's rows on `s1` SHALL be unchanged

#### Scenario: Publication differs from the manifest (denied)
- **WHEN** the publication created for a move lacks a manifest table, has a table without the tenant restriction, or would publish truncations
- **THEN** the move SHALL abort before any row reaches the destination

### Requirement: The destination accepts no tenant work before cut-over
While an online move copies and streams a tenant, the destination SHALL refuse every request for the tenant, and its background work SHALL not touch the tenant's rows; replication SHALL be the only writer of them. A move SHALL not start when the destination already holds rows of the tenant, and any replication conflict or error SHALL abort the move.

#### Scenario: Stale routing to the destination during the sync
- **WHEN** an API node routes a request of tenant A to `s1` while A is still being streamed there
- **THEN** `s1` SHALL refuse the transaction, and the request SHALL be served from `s0` after the placement is re-read

#### Scenario: Replication conflict
- **WHEN** a row of tenant A is inserted on `s1` outside the move while A is being streamed there
- **THEN** the move SHALL abort, and A SHALL stay writable on `s0`

### Requirement: The fence of an online move is short and bounded
An online move SHALL fence the tenant's writes only once the destination is close to the source and the tenant's running background jobs have finished. During the fence the tenant SHALL stay readable and writes SHALL get the retryable 503 `tenant_moving`. While its mover is alive, the fence SHALL never exceed the configured maximum (5 seconds by default): if it would, the source SHALL be unfenced and retried, up to a configured number of attempts, then the move aborts.

#### Scenario: Fence under load
- **WHEN** 20 tenants are moved online one after another while the mixed load runs
- **THEN** the p99 of their fenced times SHALL be below 2 seconds and none SHALL exceed 5 seconds

#### Scenario: Destination falls behind
- **WHEN** the destination stays further behind than the fence threshold
- **THEN** the tenant SHALL not be fenced and its writes SHALL keep being accepted on the source

#### Scenario: Fence budget exceeded
- **WHEN** catching up after the fence would take longer than the maximum fence time
- **THEN** the source SHALL accept the tenant's writes again within the maximum fence time
- **AND** the move SHALL retry the fence later or abort after the configured attempts

#### Scenario: Long-running job before the fence
- **WHEN** tenant A has a job running for several minutes when its online move is ready to fence
- **THEN** no new job of A SHALL start, A's writes SHALL keep being accepted, and the fence SHALL be set only after the job finished
- **AND** jobs of A queued meanwhile SHALL run once, on `s1`, after cut-over

#### Scenario: Mover dies under the fence
- GIVEN a tenant fenced by an online move
- WHEN the process holding the move dies before cut-over
- THEN the node that claims the move after its lease expires SHALL count the time already fenced
- AND the tenant SHALL be unfenced at once if the maximum has passed, so the fence SHALL NOT exceed the maximum plus the move lease

### Requirement: Write unavailability of online moves meets its objective
On the reference cluster, the fenced time of online moves made under the mixed load SHALL have a p99 below 2 seconds, measured both by the mover and by the clients that write to the moving tenant.

#### Scenario: Client-observed unavailability
- **WHEN** a client writes to tenant A continuously while A is moved online
- **THEN** the longest window in which its writes get `tenant_moving` SHALL not exceed the maximum fence time

### Requirement: Online moves are verified before and after cut-over
Before the fence, an online move SHALL compare row counts and content checksums of every manifest table on both shards. Under the fence it SHALL compare row counts, every row changed since, the audit chain head and the events added since; a mismatch SHALL abort the move. After cut-over it SHALL compare the destination's full content as of cut-over with the source; a mismatch SHALL raise an alert, name the table, and keep the source rows until an operator clears it.

#### Scenario: Altered destination row before cut-over
- **WHEN** a replicated row of tenant A is altered on `s1` before the fence
- **THEN** verification SHALL fail naming the table, the move SHALL abort and A SHALL stay on `s0`

#### Scenario: Mismatch found after cut-over
- **WHEN** the comparison after cut-over finds a table of tenant A that differs from the source
- **THEN** an alert SHALL fire, the move's record SHALL name the table, and A's rows on `s0` SHALL be kept past the retention period
- **AND** a new move of tenant A SHALL be refused (409) until an operator releases the source rows with `rustdrive admin tenant move-release-source`, after which the move finishes and the source rows are purged after the retention

#### Scenario: Comparison after cut-over that cannot finish
- **WHEN** the comparison after cut-over runs past `move.online.post_verify_timeout_seconds` or the process holding the destination's snapshot stops
- **THEN** the move's record SHALL say `incomplete` with the reason, and the move SHALL go on to its cleanup

#### Scenario: Audit chain after an online move
- **WHEN** tenant A has moved online to `s1`
- **THEN** `rustdrive admin audit verify --tenant A` SHALL pass, and A's existing Arweave anchors SHALL still verify

### Requirement: Operators can require full verification under the fence
An operator SHALL be able to require the full content comparison under the fence instead of the comparison of changed rows, and the move SHALL use it automatically when it is expected to take under one second.

#### Scenario: Small tenant verified in full
- **WHEN** a tenant whose full comparison is expected to take under one second is moved online
- **THEN** the full comparison SHALL run under the fence before cut-over

### Requirement: Events, sequences and cursors survive an online move
An online move SHALL preserve the tenant's event numbers, SHALL mark the replicated events so that the destination never dispatches or chains them again, and SHALL advance the destination's event and identity sequences past the replicated values at cut-over. Change cursors, SSE positions and webhook positions SHALL keep working across the move with no event skipped or repeated, and each webhook event SHALL be delivered once per `webhook-id`.

#### Scenario: Cursor across an online move
- **WHEN** a client holds a change cursor of tenant A, A moves online from `s0` to `s1`, and A keeps changing during the move
- **THEN** listing changes with the cursor SHALL return every event after the cursor, those made on `s0` and then on `s1`, in order, each once

#### Scenario: Webhooks not repeated
- **WHEN** tenant A has a webhook subscription and moves online while it writes
- **THEN** each event SHALL be delivered once per `webhook-id`, and no event made before cut-over SHALL be delivered again from `s1`

### Requirement: An online move can be aborted until cut-over
An operator SHALL be able to abort an online move before cut-over, and any failure before cut-over SHALL abort it. An aborted online move SHALL leave the tenant on the source and writable, nothing of the tenant on the destination, and no replication object of the move on either shard.

#### Scenario: Abort during the sync
- **WHEN** an operator aborts an online move of tenant A while its rows are being copied
- **THEN** A SHALL keep accepting writes on `s0`, `s1` SHALL hold no row of A, and neither shard SHALL hold the move's publication, subscription or replication slots

#### Scenario: Destination down during the sync
- **WHEN** `s1` stays unreachable longer than the move allows during the sync
- **THEN** the move SHALL abort, A SHALL be writable on `s0`, and the move's replication objects SHALL be removed from both shards once each is reachable

### Requirement: Schema changes never run during an online move
A migration run SHALL refuse to change the schema of a shard that takes part in an online move, naming the move, unless the operator asks it to abort those moves first. An online move SHALL not start while a migration runs on either shard, and SHALL require both shards to have the same migrations applied.

#### Scenario: Migration during an online move (denied)
- **WHEN** an operator runs the migration command while tenant A is being moved online from `s0` to `s1` and `s1` has a migration pending
- **THEN** the command SHALL refuse without changing either shard and name A's move

#### Scenario: Migration with nothing to apply during an online move
- **WHEN** the migration command runs while tenant A is being moved online from `s0` to `s1` and `s0` has no migration pending
- **THEN** the command SHALL report `s0` as current without changing it

#### Scenario: Migration that aborts the moves first
- **WHEN** an operator runs the migration command with the option to abort online moves
- **THEN** A's move SHALL be aborted with A writable on `s0`, and the migrations SHALL then apply

### Requirement: Falling back to the fenced move
When either shard lacks a prerequisite of online moves, the `auto` mode SHALL run the fenced move if its estimated fenced time fits the fenced-move budget and SHALL otherwise refuse; the `online` mode SHALL refuse. Every refusal SHALL name each missing prerequisite.

#### Scenario: Logical replication not enabled
- **WHEN** shard `s0` does not have logical replication enabled and an operator moves a small tenant from `s0` in `auto` mode
- **THEN** the tenant SHALL be moved with the fenced move

#### Scenario: Online mode without prerequisites (denied)
- **WHEN** an operator moves a tenant from `s0` in `online` mode and `s0` does not have logical replication enabled
- **THEN** the move SHALL be refused before any fence, naming the missing setting
