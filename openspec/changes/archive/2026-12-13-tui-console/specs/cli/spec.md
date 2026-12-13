## ADDED Requirements

### Requirement: Admin scope at login
`rustdrive login --admin` SHALL request the `rustdrive:admin` scope in addition to the default scopes. Without `--admin`, login SHALL request the default scopes only. `rustdrive whoami` SHALL print the scopes the issued token carries, which the CLI and the TUI share.

#### Scenario: Admin login
- **WHEN** a user runs `rustdrive login --admin` and the issuer grants the scope
- **THEN** `rustdrive whoami` SHALL list `rustdrive:admin` among the scopes

#### Scenario: Issuer withholds the scope
- **WHEN** a user runs `rustdrive login --admin` and the issuer does not grant `rustdrive:admin`
- **THEN** login SHALL succeed, and `whoami` SHALL list only the granted scopes
