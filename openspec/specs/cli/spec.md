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
Every command SHALL support `--json`, which prints machine-readable output on stdout, and errors as problem+json on stderr. Exit codes SHALL be stable and documented: 0 success, 1 generic error, 2 usage error, 3 not authenticated, 4 permission denied, 5 resync required, 6 verification failed, 7 storage quota exceeded (HTTP 507).

#### Scenario: JSON listing
- **WHEN** a user runs `rustdrive ls drive:/ --json`
- **THEN** stdout SHALL be a valid JSON array of nodes with ID, name, kind, size and modified time

#### Scenario: Upload into a full tenant
- **WHEN** a user runs `rustdrive cp ./big.iso drive:/` and the server refuses it with `507 quota_exceeded`
- **THEN** the command SHALL exit 7 and print a message naming the scope and the free space

### Requirement: Styled terminal output
When stdout is a terminal, `--json` is off, `NO_COLOR` is unset and `TERM` is not `dumb`, the client commands SHALL render human output with Termite: `ls -l` and the share, link and file-request lists as tables with a header row; `ls` without `-l` as colored names; single results as key-value panels; status words in color. `--color always|never|auto` SHALL override the detection. Without styling, output SHALL be the plain text of the previous release.

#### Scenario: Piped output stays plain
- **WHEN** a user runs `rustdrive ls drive:/ | cat`
- **THEN** stdout SHALL contain no escape sequences and SHALL equal the previous plain listing

#### Scenario: Forced color
- **WHEN** a user runs `rustdrive --color always ls -l drive:/` with stdout redirected to a file
- **THEN** the file SHALL contain the table rendered with SGR escape sequences

#### Scenario: NO_COLOR
- **WHEN** `NO_COLOR` is set and stdout is a terminal
- **THEN** the CLI SHALL print plain text

### Requirement: Operator commands stay plain
The server and operator commands (`serve`, `migrate`, `admin ...`) SHALL print plain text whatever `--color` says.

#### Scenario: Admin report on a terminal
- **WHEN** an operator runs `rustdrive --color always admin keys status --tenant acme` on a terminal
- **THEN** stdout SHALL be the plain report documented in `docs/keys.md`

### Requirement: Termite progress
Transfers (`cp`, `sync`) SHALL show a Termite progress bar on stderr only when stderr is a terminal and styling is on, narrowed to the terminal's width, redrawn at most 10 times a second and cleared when the transfer ends.

#### Scenario: Progress hidden for scripts
- **WHEN** a user runs `rustdrive cp big.bin drive:/ 2>log`
- **THEN** `log` SHALL contain no progress output

### Requirement: Termite stays out of the server crates
The domain, application, API types, crypto, adapter, interface and client crates SHALL have no Termite crate in their normal or build dependency tree.

#### Scenario: CI check
- **WHEN** the `termite-free` job runs
- **THEN** it SHALL fail if any of those crates depends on a `termite*` package

### Requirement: Admin scope at login
`rustdrive login --admin` SHALL request the `rustdrive:admin` scope in addition to the default scopes. Without `--admin`, login SHALL request the default scopes only. `rustdrive whoami` SHALL print the scopes the issued token carries, which the CLI and the TUI share.

#### Scenario: Admin login
- **WHEN** a user runs `rustdrive login --admin` and the issuer grants the scope
- **THEN** `rustdrive whoami` SHALL list `rustdrive:admin` among the scopes

#### Scenario: Issuer withholds the scope
- **WHEN** a user runs `rustdrive login --admin` and the issuer does not grant `rustdrive:admin`
- **THEN** login SHALL succeed, and `whoami` SHALL list only the granted scopes

### Requirement: Usage command
`rustdrive usage` SHALL print the caller's and the tenant's used and pending bytes, limits and levels from `GET /v1/usage`, as a Termite panel on a terminal and as JSON with `--json`.

#### Scenario: Show usage
- **WHEN** a user with a 10 GB cap who has used 4 GB runs `rustdrive usage`
- **THEN** the output SHALL show 4 GB of 10 GB for the user and the tenant's used bytes against its limit

#### Scenario: Not signed in
- **WHEN** a user without a stored session runs `rustdrive usage`
- **THEN** the command SHALL exit 3
