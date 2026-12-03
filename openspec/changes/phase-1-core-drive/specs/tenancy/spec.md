## ADDED Requirements

### Requirement: Tenant per Pyloros organization
The system SHALL treat each Pyloros organization as exactly one tenant, resolved from the organization claim of the caller's access token. A single-organization install SHALL be one tenant.

#### Scenario: First request from a new organization
- **WHEN** an authenticated user whose token names an organization with no tenant record calls the API
- **THEN** the system SHALL create the tenant with its own key-encryption key and convergence secret
- **AND** SHALL create a personal drive for the user in that tenant

#### Scenario: Token without an organization
- **WHEN** a request carries a valid token with no organization claim
- **THEN** the system SHALL reject it with 403 and a problem+json body naming the missing organization

### Requirement: Tenant isolation
The system SHALL scope every drive, node, version, blob, event, job and audit entry to one tenant. No API call SHALL read or modify data of a tenant other than the caller's.

#### Scenario: Cross-tenant access by ID
- **WHEN** a user of tenant A requests a file ID that belongs to tenant B
- **THEN** the system SHALL respond 404, exactly as for a file that does not exist

#### Scenario: Same content in two tenants
- **WHEN** tenants A and B upload byte-identical files
- **THEN** the system SHALL store two separate encrypted blobs under different object keys

### Requirement: Drives
Each tenant SHALL hold personal drives (one per user, owned by that user) and shared drives. Creating a shared drive SHALL require the `drive.create_shared` permission. Shared-drive members SHALL be managed by the drive's organizers.

#### Scenario: Create a shared drive
- **WHEN** a user with `drive.create_shared` posts a new shared drive
- **THEN** the system SHALL create it with the caller as organizer and return it

#### Scenario: Create a shared drive without permission
- **WHEN** a user without `drive.create_shared` posts a new shared drive
- **THEN** the system SHALL respond 403 and create nothing

#### Scenario: List drives
- **WHEN** a user lists drives
- **THEN** the system SHALL return the user's personal drive and the shared drives the user is a member or organizer of, and no others
