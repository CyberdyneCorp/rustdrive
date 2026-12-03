## ADDED Requirements

### Requirement: One-command local stack
The repository SHALL provide a compose definition that starts PostgreSQL, a 4-node erasure-coded RustFS cluster, Pyloros, Vault in dev mode, a Kubo node and ClamAV, each at a pinned image version (no `latest` tags). One command SHALL bring the stack up and one SHALL tear it down with its volumes.

#### Scenario: Fresh checkout
- **WHEN** a developer on a clean machine with Docker runs the documented start command
- **THEN** every service SHALL report healthy within 5 minutes
- **AND** `rustdrive serve --role api,worker` against the stack SHALL make `/readyz` return 200

#### Scenario: Unpinned image rejected
- **WHEN** a change sets any compose image to a `latest` tag or no tag
- **THEN** CI SHALL fail with a message naming the service

### Requirement: Reproducible Pyloros setup
The repository SHALL provide an idempotent setup script that registers Rustdrive's protected resources, scopes, clients and roles in Pyloros. Running it again SHALL change nothing.

#### Scenario: First run
- **WHEN** an operator runs the setup script against an empty Pyloros tenant
- **THEN** the protected resources `/api` and `/mcp` SHALL exist
- **AND** the scopes `rustdrive:read`, `rustdrive:write`, `rustdrive:share`, `rustdrive:admin` SHALL exist
- **AND** an OIDC web client, a public device-flow client and a confidential service client with `rebac:manage`, `rebac:check`, `rebac:read`, `roles:read` SHALL exist
- **AND** the roles `rustdrive:admin`, `rustdrive:member`, `rustdrive:guest` SHALL exist
- **AND** the script SHALL write the client IDs to a local env file for the stack, with the service client secret only in that file

#### Scenario: Second run
- **WHEN** the operator runs the script again
- **THEN** it SHALL exit with status 0 and report no changes
- **AND** it SHALL NOT rotate the service client secret

#### Scenario: Insufficient admin rights
- **WHEN** the script runs with credentials that cannot manage clients
- **THEN** it SHALL stop before making any change and report the missing permission

### Requirement: Seeded development identities
The local stack SHALL seed one tenant (Pyloros organization) with three users, one per role, whose passwords are generated on first start and printed once. Seeded identities SHALL exist only in the development stack and SHALL NOT be created by any production manifest.

#### Scenario: Get a token for a seeded user
- **WHEN** a developer runs the documented login helper as the seeded member
- **THEN** they SHALL receive an access token whose audience is the Rustdrive API and whose role claim is `rustdrive:member`

### Requirement: Continuous integration gate
Every pull request SHALL run formatting check, lint with warnings as errors, unit tests, migration check against an empty database, the blob-store conformance suite, and `openspec validate --all --strict`. A failure in any step SHALL block the merge.

#### Scenario: Lint warning
- **WHEN** a pull request introduces a lint warning
- **THEN** CI SHALL fail on the lint step

#### Scenario: Invalid spec
- **WHEN** a pull request adds a requirement without a scenario
- **THEN** CI SHALL fail on the OpenSpec validation step
