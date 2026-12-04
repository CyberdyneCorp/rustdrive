# tenancy Specification

## Purpose
Map each Pyloros organization to a Rustdrive tenant, provision it and the caller's personal drive on first use, and keep every tenant's data, keys and drives isolated from every other tenant.

## Requirements

### Requirement: Tenant per Pyloros organization
The system SHALL treat each Pyloros organization as exactly one tenant. A single-organization install SHALL be one tenant.

#### Scenario: First request from a new organization
- **WHEN** an authenticated user whose token names an organization with no tenant record calls the API
- **THEN** the system SHALL create the tenant with its own key-encryption key and convergence secret
- **AND** SHALL create a personal drive for the user in that tenant, unless the user's only product role is guest

#### Scenario: First request from a guest
- **WHEN** a user whose only role is `rustdrive:guest` calls the API for the first time
- **THEN** the system SHALL resolve or create the tenant and SHALL NOT create a personal drive

#### Scenario: Token without an organization
- **WHEN** a request carries a valid token with no primary organization (`org`) and no tenant selection
- **THEN** the system SHALL reject it with 403 and a problem+json body naming the missing organization

### Requirement: Tenant selection
The system SHALL resolve the request's tenant from the primary organization claim (`org.id`) by default. A caller SHALL be able to select another organization with the `X-Rustdrive-Tenant` header, which SHALL be accepted only when it names an organization listed in the token's `orgs` claim.

#### Scenario: User in two organizations selects the second
- **WHEN** a token's `org` is A, its `orgs` lists A and B, and the request sends `X-Rustdrive-Tenant: B`
- **THEN** the request SHALL run in tenant B

#### Scenario: Selecting an organization the user does not belong to
- **WHEN** the request sends `X-Rustdrive-Tenant: C` and `orgs` does not list C
- **THEN** the system SHALL respond 403 and SHALL NOT reveal whether tenant C exists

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
