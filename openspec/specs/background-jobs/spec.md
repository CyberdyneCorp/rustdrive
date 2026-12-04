# background-jobs Specification

## Purpose
Run durable background work through a Postgres job queue with leases, retries, per-kind concurrency limits, singletons and dead-lettering.

## Requirements

### Requirement: Durable job queue
Background work SHALL be enqueued as durable jobs, optionally in the same transaction as the state change that causes it, so a committed change never loses its follow-up work.

#### Scenario: Enqueue with a commit
- **WHEN** an upload commits and enqueues a follow-up job
- **THEN** the job SHALL exist if and only if the upload committed

### Requirement: Leased claims
Each job SHALL be claimed by at most one worker at a time under a lease that the worker renews by heartbeat. A job whose lease expires SHALL become claimable again.

#### Scenario: Worker dies mid-job
- **WHEN** a worker claims a job and stops heartbeating
- **THEN** another worker SHALL claim the job after the lease expires

#### Scenario: Two workers race
- **WHEN** two workers poll at the same instant for one available job
- **THEN** exactly one SHALL claim it

### Requirement: Retries and dead-lettering
Failed jobs SHALL be retried with exponential backoff up to a per-kind maximum number of attempts, then moved to a dead-letter state with the last error. Admins SHALL be able to list and requeue dead-lettered jobs.

#### Scenario: Persistent failure
- **WHEN** a job fails on every attempt
- **THEN** after the maximum attempts it SHALL be in the dead-letter state with its last error recorded

### Requirement: Per-kind concurrency
The system SHALL enforce a configurable maximum number of concurrently running jobs per job kind across all workers.

#### Scenario: Limit of two
- **WHEN** ten jobs of a kind limited to 2 are queued and four workers run
- **THEN** no more than two of them SHALL run at once

### Requirement: Singleton tasks
Periodic singleton tasks (trash purge, upload expiry, audit chain writing, checkpoints) SHALL run on exactly one node at a time.

#### Scenario: Two worker nodes
- **WHEN** two worker nodes are running
- **THEN** each singleton task SHALL be active on only one of them
