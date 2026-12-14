## MODIFIED Requirements

### Requirement: Scriptable output and exit codes
Every command SHALL support `--json`, which prints machine-readable output on stdout, and errors as problem+json on stderr. Exit codes SHALL be stable and documented: 0 success, 1 generic error, 2 usage error, 3 not authenticated, 4 permission denied, 5 resync required, 6 verification failed, 7 storage quota exceeded (HTTP 507).

#### Scenario: JSON listing
- **WHEN** a user runs `rustdrive ls drive:/ --json`
- **THEN** stdout SHALL be a valid JSON array of nodes with ID, name, kind, size and modified time

#### Scenario: Upload into a full tenant
- **WHEN** a user runs `rustdrive cp ./big.iso drive:/` and the server refuses it with `507 quota_exceeded`
- **THEN** the command SHALL exit 7 and print a message naming the scope and the free space

## ADDED Requirements

### Requirement: Usage command
`rustdrive usage` SHALL print the caller's and the tenant's used and pending bytes, limits and levels from `GET /v1/usage`, as a Termite panel on a terminal and as JSON with `--json`.

#### Scenario: Show usage
- **WHEN** a user with a 10 GB cap who has used 4 GB runs `rustdrive usage`
- **THEN** the output SHALL show 4 GB of 10 GB for the user and the tenant's used bytes against its limit

#### Scenario: Not signed in
- **WHEN** a user without a stored session runs `rustdrive usage`
- **THEN** the command SHALL exit 3
