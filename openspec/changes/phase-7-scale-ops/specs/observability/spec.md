## ADDED Requirements

### Requirement: Health and readiness per role
Every node SHALL expose `/healthz` (process alive) and `/readyz` (every dependency of its configured roles reachable), for every role including those without a public HTTP listener. Readiness SHALL report each failing dependency by name and SHALL turn not-ready during shutdown drain.

#### Scenario: Dependency down
- **WHEN** Pyloros is unreachable from an API node
- **THEN** `/readyz` SHALL return `503` naming Pyloros, and `/healthz` SHALL still return `200`

#### Scenario: Draining
- **WHEN** a node receives a termination signal
- **THEN** `/readyz` SHALL return `503` until the process exits

### Requirement: Distributed tracing
Every request and job SHALL produce an OpenTelemetry trace that spans the API role, the application use case, database queries, blob-store calls, ReBAC checks, hook runs and webhook deliveries, with W3C trace context propagated across roles. Traces SHALL NOT contain file content, tokens, secrets or decrypted metadata values.

#### Scenario: Upload trace
- **WHEN** a file is uploaded and a post-commit hook runs
- **THEN** one trace SHALL link the upload request, the commit transaction, the enqueued job and the hook run

#### Scenario: No secrets in spans
- **WHEN** traces from the end-to-end suite are scanned
- **THEN** no span attribute SHALL contain a bearer token, access-key secret, DEK or file bytes

### Requirement: Trace export and context boundaries
Traces SHALL be exported over OTLP/HTTP only when a collector endpoint is configured, and SHALL NOT be exported otherwise. Incoming trace context SHALL be accepted only from trusted proxies, and outbound webhook deliveries SHALL NOT carry trace context.

#### Scenario: Untrusted trace context
- **WHEN** a request from a peer outside the trusted proxies carries a `traceparent` header
- **THEN** the request SHALL start a new trace instead of joining the caller's

### Requirement: Metrics
Each node SHALL expose Prometheus metrics on a separate port, including: request rate, errors and latency per route; bytes in and out per node and interface through the encryption pipeline; job queue depth, age and outcomes per kind; ReBAC check latency and cache hit rate; SSE connections; webhook delivery outcomes; hook run outcomes and duration; leader lease holder per singleton task; GC counters; and database pool usage.

#### Scenario: Throughput metric
- **WHEN** a client downloads a 1 GB file through node A
- **THEN** node A's outbound bytes counter SHALL increase by at least 1 GB

### Requirement: Structured logs and error reporting
Logs SHALL be JSON with timestamp, level, role, node, tenant ID, trace ID and request ID, and SHALL NOT include tokens, secrets or file content. Unhandled errors and panics SHALL be reported to the configured error tracker with the trace ID and with personal data, request bodies and credentials scrubbed. Without a configured error tracker, nothing SHALL be sent. The tracker's DSN SHALL be treated as a secret.

#### Scenario: Log correlation
- **WHEN** a request fails with a 500
- **THEN** its log line and its error report SHALL carry the same trace ID

#### Scenario: Error reporting off by default
- **WHEN** a node starts without an error-tracker DSN or a trace collector endpoint
- **THEN** it SHALL send no error reports and export no traces

### Requirement: Periodic audit verification
The system SHALL verify every tenant's audit chain periodically on one node at a time, continuing from the last verified entry, which a signed checkpoint SHALL back. It SHALL also verify every chain from its first entry on a new holder's first run and at least once every 24 hours. A failure SHALL increment a failure metric by reason and write an audited event naming the tenant and the failing sequence that never appears in the change feed.

#### Scenario: Tampered chain detected
- **WHEN** an audit entry at or after the last verified entry is altered in the database
- **THEN** the next periodic verification SHALL count a failure and record an `audit.verify_failed` event for the tenant

#### Scenario: Tampering before the last verified entry detected
- **WHEN** an audit entry before the last verified entry is altered in the database
- **THEN** the next full verification, within 24 hours, SHALL count a failure and record an `audit.verify_failed` event for the tenant

#### Scenario: Forged position detected
- **WHEN** the recorded position is moved to an entry no trusted checkpoint signs
- **THEN** the next periodic verification SHALL count a failure

### Requirement: Dashboards and alerts
The project SHALL ship dashboards for the API, workers, storage throughput, ReBAC and job queue, and alert rules for: p99 listing latency above 150 ms, job dead letters, webhook auto-disables, audit verify failures, leader lease loss lasting more than 60 seconds, GC missing objects and readiness failures.

#### Scenario: Alert fires on dead letters
- **WHEN** a job moves to the dead-letter state in the test environment
- **THEN** the dead-letter alert rule SHALL evaluate to firing
