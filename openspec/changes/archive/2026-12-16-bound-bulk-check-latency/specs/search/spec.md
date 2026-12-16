## MODIFIED Requirements

### Requirement: Search latency
For a tenant with 1,000,000 nodes, a metadata-plus-label search returning a first page of 50 results SHALL complete within 500 ms at p95 in the perf test environment, searches with no cached authorization decision included. A search SHALL check first only as many candidates as the page still needs, and further ones only when some of those are unreadable.

#### Scenario: Perf test
- **WHEN** the search perf test runs its query set on the seeded 1,000,000-node tenant
- **THEN** p95 latency for the first page SHALL be under 500 ms

#### Scenario: Caller who reads every match
- **WHEN** a drive's owner asks for a page of 2 results and 130 of their files match
- **THEN** only the 2 candidates of the page SHALL be checked

#### Scenario: Unreadable candidates come first
- **WHEN** the first candidates of a batch are unreadable to the caller and later ones are readable
- **THEN** the page SHALL hold the readable ones and none of the unreadable ones
