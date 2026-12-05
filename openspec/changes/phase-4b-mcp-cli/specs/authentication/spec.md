## ADDED Requirements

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

