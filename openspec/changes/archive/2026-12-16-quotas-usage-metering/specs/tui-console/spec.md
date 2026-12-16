## ADDED Requirements

### Requirement: Usage administration
The Home dashboard SHALL show every user a tile of the tenant's used bytes against its limit and level. The Admin section SHALL offer a Usage screen to principals with `drive.admin.quotas` and the admin scope: plan, plan status, last sync, limit, override, a refresh action and a paged list of users with used and pending bytes and caps, which can be set or cleared. Without the permission it SHALL not be offered or call any admin usage endpoint.

#### Scenario: Set a cap from the console
- **WHEN** an admin selects user U on the Usage screen and sets a 20 GB cap
- **THEN** the list SHALL show U's new cap after the request succeeds

#### Scenario: Member without permission
- **WHEN** a member without `drive.admin.quotas` opens the Admin section
- **THEN** the Usage screen SHALL not be listed

#### Scenario: Home tile at the limit
- **WHEN** the tenant is at 100 % of its limit
- **THEN** the Home usage tile SHALL show the exceeded state
