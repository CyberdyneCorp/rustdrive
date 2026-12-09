# authentication Specification

## Purpose
Verify Pyloros bearer tokens, resolve the caller's tenant, roles and product permissions from the token, and enforce scopes and role-based permissions on every API request.

## Requirements

### Requirement: Bearer token verification
The system SHALL accept only Pyloros-issued access tokens on the REST API, verified locally against Pyloros' published signing keys for signature, issuer, audience, expiry and not-before. Signing keys SHALL be cached and refreshed when an unknown key ID appears. When local verification is not possible the system SHALL fall back to token introspection.

#### Scenario: Valid token
- **WHEN** a request carries a valid, unexpired token for the Rustdrive audience
- **THEN** the system SHALL process the request as the token's subject within the token's organization

#### Scenario: Missing, expired or foreign token
- **WHEN** a request has no token, an expired token, a bad signature or a different audience
- **THEN** the system SHALL respond 401 with a `WWW-Authenticate: Bearer` header and SHALL NOT reveal whether the target resource exists

#### Scenario: Key rotation at the issuer
- **WHEN** a token is signed with a key ID not yet in the cache
- **THEN** the system SHALL refresh the key set once and verify against it before rejecting

### Requirement: Scopes
The system SHALL require the scope `rustdrive:read` for read operations, `rustdrive:write` for state-changing operations and `rustdrive:admin` for admin endpoints.

#### Scenario: Write with a read-only token
- **WHEN** a token with only `rustdrive:read` calls a state-changing endpoint
- **THEN** the system SHALL respond 403 with `insufficient_scope`

### Requirement: Role claim mapping
Pyloros emits each role as `<roles client id>:<name>`. The system SHALL accept only roles whose prefix is its configured roles client ID and SHALL map them to the product roles `rustdrive:<name>`.

#### Scenario: Role from the roles client
- **WHEN** a token's `org_roles` for the tenant contains `<roles client id>:member`
- **THEN** the caller SHALL have the product role `rustdrive:member`

#### Scenario: Role from another client
- **WHEN** a token's `org_roles` contains `<other client id>:admin` and no role from the roles client
- **THEN** the caller SHALL NOT have `rustdrive:admin`

### Requirement: Product roles
The system SHALL read the product roles `rustdrive:admin`, `rustdrive:member` and `rustdrive:guest` for the request's tenant from the token's per-organization role claim (`org_roles`), and product permissions from `org_permissions`, falling back to the global `roles` and `permissions` claims for the primary organization. In phase 1, guests SHALL have no personal drive and SHALL access only shared drives they are members of.

#### Scenario: Admin-only endpoint
- **WHEN** a member without `drive.admin.audit` calls the audit endpoints
- **THEN** the system SHALL respond 403

#### Scenario: Role claims absent
- **WHEN** a valid token carries none of the role claims, which Pyloros does when its role lookup failed at issuance
- **THEN** the system SHALL NOT treat the caller as having no roles
- **AND** every request SHALL be refused with 503, a `Retry-After` header and a problem+json type telling the client to refresh its token

#### Scenario: Guest has no personal drive
- **WHEN** a guest lists drives
- **THEN** the response SHALL contain no personal drive

### Requirement: Phase-1 access rule
Until ReBAC lands in phase 2, the system SHALL allow access to a node only when the caller owns the personal drive that holds it, or is a member (read and write) or organizer (read, write and manage) of the shared drive that holds it. A caller who cannot read a node or drive SHALL get 404, exactly as if it did not exist; a caller who can read it but lacks the access the operation needs SHALL get 403. Every authorization denial SHALL be recorded in the audit log.

#### Scenario: Another user's personal drive
- **WHEN** a member reads a file in another user's personal drive
- **THEN** the system SHALL respond 404 and record the denial in the audit log

#### Scenario: Readable but not permitted
- **WHEN** a shared-drive member who is not an organizer empties the drive's trash
- **THEN** the system SHALL respond 403 and record the denial in the audit log

### Requirement: Caller description
The system SHALL provide `GET /v1/me`, requiring `rustdrive:read`, that answers the authenticated caller's subject, the tenant the request runs in, and the caller's product roles, effective product permissions and token scopes, exactly as the request's authorization sees them. It SHALL reveal nothing about other users.

#### Scenario: Describe the caller
- **WHEN** a member whose token carries `rustdrive:read` and `rustdrive:write` calls `GET /v1/me`
- **THEN** the system SHALL respond 200 with the caller's subject, tenant ID, the role `member`, the permission `drive.create_shared` and both scopes

#### Scenario: Without a token
- **WHEN** a request to `GET /v1/me` carries no valid token
- **THEN** the system SHALL respond 401 with a `WWW-Authenticate: Bearer` header

### Requirement: Sign-in discovery document
When the api role is configured with its public URL, it SHALL serve OAuth protected-resource metadata (RFC 9728) at `/.well-known/oauth-protected-resource` without authentication, naming that URL as the `resource`, Pyloros as the only authorization server, the REST scopes, and the public client the CLI and TUI sign in as (`rustdrive_cli_client_id`).

#### Scenario: The CLI discovers how to sign in
- **WHEN** `rustdrive login --server https://drive.example` reads `https://drive.example/.well-known/oauth-protected-resource`
- **THEN** the document SHALL name `https://drive.example` as its resource, the configured issuer as its authorization server, and the configured CLI client ID
