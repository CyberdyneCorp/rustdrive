# cli Specification

## Purpose
The `rustdrive` command-line client: device-flow login, file, sharing, metadata, change-feed, sync and audit commands with scriptable output and stable exit codes, built without the TUI dependency.

## Requirements

### Requirement: Device-flow login and token storage
`rustdrive login` SHALL sign in with the OAuth device authorization grant (RFC 8628) against Pyloros, showing the verification URL and user code. Tokens SHALL be stored in the OS keychain, with a file fallback readable only by the user (mode 0600) when no keychain exists. `rustdrive logout` SHALL delete them and revoke the refresh token. Expired access tokens SHALL be refreshed silently.

#### Scenario: Login
- **WHEN** a user runs `rustdrive login --server https://drive.example`
- **THEN** the CLI SHALL print a verification URL and user code and wait until the user approves
- **AND** `rustdrive whoami` SHALL then print the user and tenant

#### Scenario: Denied or expired device code
- **WHEN** the user denies the request or the device code expires
- **THEN** `login` SHALL exit non-zero and store no token

#### Scenario: Not logged in
- **WHEN** a user runs `rustdrive ls` with no stored token
- **THEN** the CLI SHALL exit with code 3 and tell the user to run `rustdrive login`

### Requirement: File operations
The CLI SHALL provide `ls`, `cp`, `mv` and `rm`. Remote paths use the form `drive:/path`. `cp` SHALL upload local → remote with resumable uploads, download remote → local, and copy remote → remote server-side. `rm` SHALL move nodes to trash, or delete permanently with `--permanent` after a confirmation, skippable with `--yes`.

#### Scenario: Resumable upload survives interruption
- **WHEN** a 2 GB upload is interrupted and the same `cp` command is run again
- **THEN** the upload SHALL resume from the server's offset instead of starting over

#### Scenario: Permanent delete needs confirmation
- **WHEN** a user runs `rustdrive rm --permanent drive:/a.txt` without `--yes` in a non-interactive shell
- **THEN** the CLI SHALL exit non-zero and delete nothing

#### Scenario: Permission denied
- **WHEN** a user runs `mv` on a file they can only read
- **THEN** the CLI SHALL print the server's problem+json title and detail and exit with code 4

### Requirement: Sharing commands
`share` SHALL add, list and remove user, group and org permissions. `link` SHALL create, list and revoke share links, with role, expiry, password and download cap. `request` SHALL create, list and close upload-only file requests. Each SHALL print the resulting link or permission.

#### Scenario: Create a share link
- **WHEN** a user runs `rustdrive link create drive:/report.pdf --role view --expires 7d`
- **THEN** the CLI SHALL print the share-link URL and its expiry

#### Scenario: Sharing without manage permission
- **WHEN** a user without share rights runs `rustdrive share add`
- **THEN** the CLI SHALL exit with code 4 and print the server's error

### Requirement: Metadata command
`meta get|set|patch|rm <path> <namespace>` SHALL read and write a node's metadata namespace as JSON from an argument, a file or stdin.

#### Scenario: Set metadata from stdin
- **WHEN** a user pipes `{"status":"signed"}` into `rustdrive meta set drive:/c.pdf legal.contract`
- **THEN** `rustdrive meta get drive:/c.pdf legal.contract` SHALL print that JSON

### Requirement: Change feed command
`changes` SHALL print events after a cursor. With `--follow` it SHALL keep polling and print new events as they arrive, persisting the cursor so a restart resumes where it stopped. A `410 Gone` cursor SHALL produce a clear message and a non-zero exit, unless `--resync` is given.

#### Scenario: Follow resumes after restart
- **WHEN** a user stops `rustdrive changes --follow` and starts it again
- **THEN** it SHALL continue after the last printed event with no gaps or duplicates

#### Scenario: Expired cursor
- **WHEN** the stored cursor is older than the retention window
- **THEN** the CLI SHALL report that a full resync is needed and exit with code 5

### Requirement: Sync command
`sync <local> <remote>` SHALL make the remote folder match the local folder by uploading new and changed files (compared by SHA-256) and trashing remote files missing locally only with `--delete`. `--dry-run` SHALL print the plan without changing anything.

#### Scenario: Dry run changes nothing
- **WHEN** a user runs `rustdrive sync ./docs drive:/docs --dry-run`
- **THEN** the CLI SHALL list planned uploads and deletions and the remote SHALL be unchanged

#### Scenario: Unchanged files are skipped
- **WHEN** sync runs twice with no local changes
- **THEN** the second run SHALL upload nothing

### Requirement: Audit verify command
`audit verify [--from SEQ]` SHALL ask the server to verify the tenant's audit chain and print the result. It SHALL exit non-zero if verification fails, naming the first bad sequence number. It SHALL require the `drive.admin.audit` permission.

#### Scenario: Tampered chain
- **WHEN** the chain has been altered at seq 1042
- **THEN** `rustdrive audit verify` SHALL print that verification failed at 1042 and exit with code 6

#### Scenario: Non-admin
- **WHEN** a member without `drive.admin.audit` runs `audit verify`
- **THEN** the CLI SHALL exit with code 4

### Requirement: Scriptable output and exit codes
Every command SHALL support `--json`, which prints machine-readable output on stdout, and errors as problem+json on stderr. Exit codes SHALL be stable and documented: 0 success, 1 generic error, 2 usage error, 3 not authenticated, 4 permission denied, 5 resync required, 6 verification failed.

#### Scenario: JSON listing
- **WHEN** a user runs `rustdrive ls drive:/ --json`
- **THEN** stdout SHALL be a valid JSON array of nodes with ID, name, kind, size and modified time

### Requirement: No TUI dependency
The CLI SHALL build and run without the TUI or any of its dependencies.

#### Scenario: Build without TUI
- **WHEN** the CLI is built with the TUI feature disabled
- **THEN** every CLI command in this spec SHALL work
