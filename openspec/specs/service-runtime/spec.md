# service-runtime Specification

## Purpose
Defines how the single `rustdrive` binary is configured, migrated, started in selectable roles, probed for liveness and readiness, logged, and shut down gracefully.

## Requirements

### Requirement: Single binary with selectable roles
The system SHALL ship as one executable whose `serve` command takes a comma-separated list of roles from the set `api`, `s3`, `dav`, `mcp`, `sites`, `worker`, `hooks`. The process SHALL start only the listed roles. It SHALL refuse to start when the list contains an unknown role or is empty.

#### Scenario: Start a subset of roles
- **WHEN** an operator runs `rustdrive serve --role api,worker`
- **THEN** the process SHALL serve the api role and run the worker role
- **AND** it SHALL NOT bind the listeners of the s3, dav, mcp or sites roles

#### Scenario: Unknown role
- **WHEN** an operator runs `rustdrive serve --role api,ftp`
- **THEN** the process SHALL exit with a non-zero status before binding any port
- **AND** the error message SHALL name `ftp` and list the valid roles

#### Scenario: Roles not yet implemented
- **WHEN** an operator selects a role whose interface ships in a later phase
- **THEN** the process SHALL exit with a non-zero status and a message naming the role as unavailable in this build

### Requirement: Layered configuration
The system SHALL read configuration from built-in defaults, then an optional TOML file, then environment variables prefixed `RUSTDRIVE_`, with later sources overriding earlier ones. Secrets SHALL be accepted only from environment variables or files referenced by path, never from command-line arguments. The process SHALL refuse to start when a required setting for a selected role is missing.

#### Scenario: Environment overrides file
- **WHEN** the config file sets the api listen port to 8080 and `RUSTDRIVE_API__LISTEN` sets it to 9090
- **THEN** the api role SHALL listen on port 9090

#### Scenario: Missing required setting
- **WHEN** the api role is selected and no database URL is configured
- **THEN** the process SHALL exit with a non-zero status and a message naming the missing setting
- **AND** the message SHALL NOT print any secret value

### Requirement: Health and readiness endpoints
Every running role that listens on HTTP SHALL expose `GET /healthz` and `GET /readyz` without authentication. `/healthz` SHALL return 200 while the process is alive. `/readyz` SHALL return 200 only when every dependency the selected roles need (database, blob store, identity provider metadata) is reachable, and 503 otherwise with a JSON body naming each failing dependency. Neither endpoint SHALL reveal versions of dependencies, hostnames or credentials.

#### Scenario: Dependencies up
- **WHEN** PostgreSQL and the blob store are reachable and a client calls `GET /readyz`
- **THEN** the response SHALL be 200

#### Scenario: Database down
- **WHEN** PostgreSQL is unreachable and a client calls `GET /readyz`
- **THEN** the response SHALL be 503
- **AND** the body SHALL list `database` as failing
- **AND** `GET /healthz` SHALL still return 200

### Requirement: Graceful shutdown
On SIGTERM or SIGINT the process SHALL stop accepting new connections, let in-flight requests finish for up to a configurable drain period (default 30 s), and then exit with status 0. `/readyz` SHALL return 503 as soon as draining starts.

#### Scenario: Drain in-flight request
- **WHEN** the process receives SIGTERM while a request is in progress
- **THEN** `/readyz` SHALL return 503
- **AND** the in-flight request SHALL complete
- **AND** the process SHALL exit with status 0 once it has completed

### Requirement: Database migrations
The binary SHALL provide a `migrate` command that applies pending schema migrations in order and records them. `serve` SHALL refuse to start when the database schema is behind the binary's migrations, unless the operator passes an explicit flag to migrate on start.

#### Scenario: Schema behind
- **WHEN** the database lacks a migration bundled in the binary and an operator runs `rustdrive serve --role api`
- **THEN** the process SHALL exit with a non-zero status and a message telling the operator to run `rustdrive migrate`

#### Scenario: Migrate is idempotent
- **WHEN** an operator runs `rustdrive migrate` twice in a row
- **THEN** the second run SHALL apply nothing and exit with status 0

### Requirement: Structured logs
The process SHALL write logs as one JSON object per line by default, with timestamp, level, role, message and a request ID for request-scoped entries. Logs SHALL NOT contain access tokens, secrets, passwords or file content.

#### Scenario: Request log carries a request ID
- **WHEN** a client calls any HTTP endpoint
- **THEN** the response SHALL carry an `x-request-id` header
- **AND** every log line written for that request SHALL include the same ID

#### Scenario: Authorization header is not logged
- **WHEN** a request carries an `Authorization` header and debug logging is on
- **THEN** no log line SHALL contain the header's value
