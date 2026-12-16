## ADDED Requirements

### Requirement: Automatic version pruning
Where a retention policy limits versions, a background job SHALL delete versions that exceed every limit the policy sets: the number of newest versions and the days since the version stopped being current. It SHALL NOT delete the current version, a keep-forever version, a preserved version or a version of a trashed file. Each deletion SHALL release the version's storage and quota and be audited as `version.deleted` with its reason.

#### Scenario: Keep the newest ten
- **WHEN** a policy keeps ten versions and a file has fifteen, of which version 1 is keep-forever
- **THEN** the job SHALL delete versions 2 to 5 and keep version 1

#### Scenario: Both limits set
- **WHEN** a policy keeps ten versions and 30 days, and the eleventh newest stopped being current 5 days ago
- **THEN** the job SHALL keep it

#### Scenario: Held version
- **WHEN** a due version is under a legal hold
- **THEN** the job SHALL keep it and continue with the others
