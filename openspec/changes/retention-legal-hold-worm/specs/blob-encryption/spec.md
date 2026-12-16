## MODIFIED Requirements

### Requirement: Crypto-shredding
An admin SHALL be able to destroy a single blob's DEK or a whole tenant's KEK. After destruction the affected content SHALL be unreadable through every interface, and the operation SHALL be recorded in the audit log. Destroying a blob's DEK SHALL be refused with 409 `retained` while any version referencing that blob is under a legal hold or unexpired minimum retention, and destroying a tenant's KEK while any content of the tenant is. Key rotation SHALL NOT be affected.

#### Scenario: Shred a blob
- **WHEN** an admin destroys a blob's DEK
- **THEN** every download of a version referencing that blob SHALL fail with 410 and code `content_destroyed`

#### Scenario: Shred without permission
- **WHEN** a non-admin attempts to destroy a key
- **THEN** the system SHALL respond 403 and record the denial

#### Scenario: Blob shared with a held version
- **WHEN** an admin shreds the blob of a version that is not held, and a held version of another file shares it
- **THEN** the system SHALL respond 409 `retained` and both files SHALL stay readable

#### Scenario: Tenant shred under a hold
- **WHEN** an admin or the operator command destroys the keys of a tenant with one active hold
- **THEN** it SHALL be refused and every key SHALL be unchanged
