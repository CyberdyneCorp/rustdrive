## ADDED Requirements

### Requirement: Styled terminal output
When stdout is a terminal, `--json` is off, `NO_COLOR` is unset and `TERM` is not `dumb`, the CLI SHALL render human output with Termite: listings and share, link and key lists as tables with a header row; single results as key-value panels; status words (granted, revoked, expired, ok, failed) in color. `--color always|never|auto` SHALL override the detection. Without styling, output SHALL be the plain text of the previous release.

#### Scenario: Piped output stays plain
- **WHEN** a user runs `rustdrive ls drive:/ | cat`
- **THEN** stdout SHALL contain no escape sequences and SHALL equal the previous plain listing

#### Scenario: Forced color
- **WHEN** a user runs `rustdrive --color always ls drive:/` with stdout redirected to a file
- **THEN** the file SHALL contain the table rendered with SGR escape sequences

#### Scenario: NO_COLOR
- **WHEN** `NO_COLOR` is set and stdout is a terminal
- **THEN** the CLI SHALL print plain text

### Requirement: Termite progress
Transfers (`cp`, `sync`) SHALL show a Termite progress bar on stderr only when stderr is a terminal and styling is on, redrawn at most 10 times a second and cleared when the transfer ends.

#### Scenario: Progress hidden for scripts
- **WHEN** a user runs `rustdrive cp big.bin drive:/ 2>log`
- **THEN** `log` SHALL contain no progress output

### Requirement: Termite stays out of the server crates
The domain, application, API types, crypto, adapter, interface and client crates SHALL have no Termite crate in their normal or build dependency tree.

#### Scenario: CI check
- **WHEN** the `termite-free` job runs
- **THEN** it SHALL fail if any of those crates depends on a `termite*` package

## REMOVED Requirements

### Requirement: No TUI dependency
**Reason**: The owner reversed decision D10. The CLI renders its output with Termite.
**Migration**: Termite stays out of the server crates. The `termite-free` CI job checks the domain, application, adapter, interface and client crates instead of the CLI.
