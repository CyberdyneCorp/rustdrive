## ADDED Requirements

### Requirement: Any node serves any request
Every role SHALL keep no request state in local memory or disk that another node needs. A client SHALL be able to send consecutive requests, including the chunks of one resumable upload, to different API nodes.

#### Scenario: Upload continues on another node
- **WHEN** a client uploads the first half of a 5 GB file through node A
- **AND** node A is stopped
- **AND** the client sends `HEAD` and the remaining chunks to node B
- **THEN** node B SHALL report the correct offset and complete the upload
- **AND** the committed file's SHA-256 SHALL match the source

### Requirement: Replica reads with read-your-writes
The system SHALL serve folder listings and metadata reads from read replicas when replicas are configured. Replicas SHALL be optional and off by default. After a client's own write, a read that carries the consistency token returned by the write SHALL reflect that write, waiting for the replica or falling back to the primary. Writes and authorization checks SHALL always use the primary.

#### Scenario: Read after create
- **WHEN** a client creates a file and immediately lists the parent folder with the returned consistency token
- **THEN** the listing SHALL include the new file even when replica lag is 2 seconds

#### Scenario: No replica configured
- **WHEN** no replica is configured
- **THEN** every read SHALL run on the primary and behave as without replica support

### Requirement: Leader election for singleton tasks
Every singleton task, including trash purge, blob GC, periodic audit verification, the audit chain writer (which also signs checkpoints) and the cluster-wide webhook dispatcher, SHALL run on at most one node at a time. If the leader stops or loses its database session, another node SHALL take over within 30 seconds, whatever the task's interval. Leadership SHALL NOT compete with request or job work for database connections.

#### Scenario: Single audit writer
- **WHEN** three nodes run the worker role
- **THEN** exactly one node SHALL append audit entries for a given tenant at any time
- **AND** audit verify SHALL pass after a 30-minute multi-node load run

#### Scenario: Leader failover
- **WHEN** the node holding the blob GC lock is killed
- **THEN** another node SHALL acquire the lock and resume GC within 30 seconds

#### Scenario: Every singleton led with a small work pool
- **WHEN** one worker node leads every singleton task and its request and job connection pool is smaller than the number of singletons
- **THEN** it SHALL still hold every singleton lock and run its job slots

### Requirement: Multi-worker job processing
Workers SHALL claim jobs with leases and heartbeats so that a job runs on one worker at a time. A job whose lease expires SHALL become claimable again. Each job kind SHALL have a configurable cluster-wide concurrency cap, and each node a configurable number of job slots. A job that exhausts its retries SHALL move to a dead-letter state, visible and requeueable by holders of the `drive.admin.jobs` permission (tenant admins by default) and blocked for everyone else.

#### Scenario: Worker dies mid-job
- **WHEN** a worker is killed while running a job
- **THEN** after the lease expires another worker SHALL run the job, and its effects SHALL be applied once

#### Scenario: Dead letter requeue
- **WHEN** a tenant admin requeues a dead-lettered job through `POST /v1/admin/jobs/{id}/requeue`
- **THEN** the job SHALL return to the queue with its attempt count reset

#### Scenario: Non-admin requeue
- **WHEN** a user without tenant admin rights calls the requeue endpoint
- **THEN** the system SHALL respond `403`

### Requirement: Cross-node cache invalidation
Each node's caches SHALL drop entries affected by an event committed on any node within 2 seconds. The authorization cache invalidation introduced in phase 2 SHALL keep the same 2-second bound on the reference deployment under load.

#### Scenario: Permission removed on another node
- **WHEN** a permission is removed through node B
- **THEN** node A SHALL deny the affected user's next request after at most 2 seconds

### Requirement: Graceful shutdown
On termination, a node SHALL stop accepting new requests, let in-flight requests finish for up to a configurable drain period, close SSE streams so clients reconnect elsewhere, and release its leases.

#### Scenario: Rolling restart without failed requests
- **WHEN** API nodes are restarted one at a time under steady load
- **THEN** no client request SHALL fail with a 5xx caused by the restart

### Requirement: Load targets
On a reference deployment of 3 API nodes and 2 worker nodes, the system SHALL meet: p99 folder listing under 150 ms; a 5 GB resumable upload that survives a node restart; and an aggregate download throughput of at least 500 MB/s across the 3 API nodes, counted as plaintext bytes through the decrypting pipeline.

#### Scenario: Load test passes
- **WHEN** the load test suite runs against the reference deployment
- **THEN** every target SHALL be met and the report SHALL be stored as a CI artifact
