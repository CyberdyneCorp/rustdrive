## ADDED Requirements

### Requirement: Caller description
The system SHALL provide `GET /v1/me`, requiring `rustdrive:read`, that answers the authenticated caller's subject, the tenant the request runs in, and the caller's product roles, effective product permissions and token scopes, exactly as the request's authorization sees them. It SHALL reveal nothing about other users.

#### Scenario: Describe the caller
- **WHEN** a member whose token carries `rustdrive:read` and `rustdrive:write` calls `GET /v1/me`
- **THEN** the system SHALL respond 200 with the caller's subject, tenant ID, the role `member`, the permission `drive.create_shared` and both scopes

#### Scenario: Without a token
- **WHEN** a request to `GET /v1/me` carries no valid token
- **THEN** the system SHALL respond 401 with a `WWW-Authenticate: Bearer` header
