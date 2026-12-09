## ADDED Requirements

### Requirement: Operators move a tenant between shards
An operator SHALL be able to move one tenant from its shard to another active shard. Only an operator with access to the deployment's administration commands SHALL start, inspect or abort a move. A move SHALL be resumable: if the node running it stops, another node SHALL continue it from its last completed step. At most one move per tenant SHALL run at a time.

#### Scenario: Move completes
- **WHEN** an operator moves tenant A from `s0` to `s1`
- **THEN** after the move every request of A SHALL be served from `s1` and the move's status SHALL be `done`

#### Scenario: Mover node dies
- **WHEN** the node running a move is killed during the copy
- **THEN** another worker node SHALL resume the move and finish it

#### Scenario: Tenant admin cannot move a tenant (denied)
- **WHEN** a tenant admin calls any REST, S3, WebDAV or MCP operation to move or inspect a move of their tenant
- **THEN** no such operation SHALL exist for them, and no move SHALL start

#### Scenario: Second move of the same tenant (denied)
- **WHEN** a move of tenant A is running and an operator starts another move of A
- **THEN** the second move SHALL be refused

### Requirement: Writes are fenced while a tenant is copied
During a move, the tenant's data SHALL stay readable. Its writes SHALL be refused with a retryable 503 `tenant_moving` and a `Retry-After` header from the moment the fence is set until cut-over, and no write SHALL be accepted on the source after the fence.

#### Scenario: Read and write during the fence
- **WHEN** tenant A is fenced for a move
- **THEN** listing a folder and downloading a file of A SHALL succeed
- **AND** creating a folder in A SHALL get 503 `tenant_moving` with `Retry-After`
- **AND** other tenants on both shards SHALL be served normally

#### Scenario: Upload across the fence
- **WHEN** a resumable upload of tenant A is in progress when the fence is set
- **THEN** its chunk requests SHALL get a retryable 503 until cut-over
- **AND** resuming after cut-over SHALL complete the upload with the right SHA-256

### Requirement: A move drains background work within a fence budget
Before copying, the tenant's running jobs, pending audit chain entries, pending relationship writes and webhook dispatch SHALL have drained; a drain that does not finish in time SHALL abort the move. The move SHALL refuse to start when its estimated fenced time exceeds the configured budget, unless the operator forces it.

#### Scenario: Drain before copy
- **WHEN** tenant A has a running job and audited events not yet chained when the fence is set
- **THEN** the copy SHALL start only after the job finished and the events were chained on the source

#### Scenario: Drain timeout
- **WHEN** a job of tenant A keeps running past the drain timeout
- **THEN** the move SHALL abort and A SHALL be writable on the source again

#### Scenario: Move longer than the budget (denied)
- **WHEN** the estimated copy time of tenant A exceeds the fenced-time budget and the operator does not force the move
- **THEN** the move SHALL be refused before the fence

### Requirement: A move is verified before cut-over
Before the tenant is switched to the destination, the system SHALL verify that every copied table of the tenant has the same row count and content checksum on both shards, that the tenant's audit chain verifies on the destination with the same head hash as on the source, and that its signed checkpoints and anchors are identical. A failed verification SHALL abort the move.

#### Scenario: Tampered copy
- **WHEN** one copied row of tenant A is altered on the destination before verification
- **THEN** verification SHALL fail naming the table, the move SHALL be aborted and A SHALL stay on the source

#### Scenario: Audit chain after a move
- **WHEN** tenant A has moved to `s1`
- **THEN** `rustdrive admin audit verify --tenant A` SHALL pass, and A's existing Arweave anchors SHALL still verify

### Requirement: Cut-over is atomic for routing and never loses data
Cut-over SHALL make the destination own the tenant, switch the catalog to the destination with a new placement epoch, and stop the source from owning it, so that no request is served by both shards. Events, uploads, jobs and webhook deliveries made before the fence SHALL be present on the destination exactly once; webhook deliveries SHALL not be repeated.

#### Scenario: The move is audited
- **WHEN** tenant A has been cut over from `s0` to `s1`
- **THEN** A's audit log SHALL contain a `tenant.moved` entry naming both shards, chained after every entry made on `s0`

#### Scenario: No lost or duplicated work
- **WHEN** tenant A moves while a load run creates files and webhook subscriptions receive events
- **THEN** every acknowledged upload SHALL download with the same SHA-256 after the move
- **AND** each webhook event SHALL be delivered exactly once per `webhook-id`

### Requirement: A move can be aborted until cut-over
An operator SHALL be able to abort a move before cut-over, and any failure before cut-over SHALL abort it. An aborted move SHALL leave the tenant on the source, writable, with nothing of it left on the destination. After cut-over, a move SHALL only be undone by moving the tenant back.

#### Scenario: Abort during copy
- **WHEN** an operator aborts a move of tenant A during the copy
- **THEN** A SHALL accept writes on `s0` again and `s1` SHALL hold no row of A

#### Scenario: Destination fails during copy
- **WHEN** the destination shard becomes unreachable during the copy
- **THEN** the move SHALL abort and A SHALL be writable on the source again

### Requirement: The source is cleaned up without touching stored objects
After cut-over, the tenant's rows on the source SHALL be kept unused for a configurable retention period and then deleted. Cleanup SHALL never delete an object from the blob store, and audit chain rows SHALL be deletable only for a tenant that departed the shard longer ago than the retention.

#### Scenario: Cleanup after retention
- **WHEN** 24 hours have passed since tenant A was cut over to `s1`
- **THEN** `s0` SHALL hold no row of A and every blob of A SHALL still download from `s1`

#### Scenario: Deleting a live tenant's audit chain (denied)
- **WHEN** the database role of the API tries to delete audit rows of a tenant that is active on the shard
- **THEN** the database SHALL refuse
