# search Specification

## Purpose
Finding files with a small filter language over names, metadata, labels and dates: precise query errors, values never interpolated into SQL, results limited to what the caller may read, and a latency budget.

## Requirements

### Requirement: Filter language
`GET /v1/files?q=` SHALL accept a filter expression combining terms with `AND`, `OR`, `NOT` and parentheses. Terms SHALL cover `name`, `mime`, `owner`, `parent`, `under` (subtree), `created`, `modified`, `size`, `label:<name>`, `starred`, `trashed` and `metadata.<namespace>.<key path>`. Trashed nodes SHALL be excluded unless `trashed` is given.

#### Scenario: Name, type and date terms
- **WHEN** a user searches `name ~ "q4" AND mime = "application/pdf" AND modified >= "2026-10-01T00:00:00Z" AND size < 1048576`
- **THEN** results SHALL contain only PDFs under 1 MiB whose name contains `q4` case-insensitively and that were modified on or after that time

#### Scenario: Metadata operators
- **WHEN** a user searches `metadata.legal.contract.value > 10000 AND metadata.legal.contract.party exists AND metadata.legal.contract.status in ["signed","archived"]`
- **THEN** results SHALL contain only nodes whose document satisfies all three conditions

#### Scenario: Trashed excluded by default
- **WHEN** a matching file is in the trash and the query does not mention `trashed`
- **THEN** the file SHALL NOT be in the results

#### Scenario: Metadata and label query
- **WHEN** a user searches `metadata.legal.contract.status = "signed" AND label:finance`
- **THEN** results SHALL contain only nodes whose `legal.contract` document has `status` `"signed"` and that carry label `finance`

#### Scenario: Subtree and type
- **WHEN** a user searches `under = "<folder A>" AND mime ~ "image/"`
- **THEN** results SHALL contain only images inside A or its descendants

### Requirement: Query errors are reported precisely
An expression that does not parse, uses an unknown field or operator, or compares incompatible types SHALL be rejected with HTTP 400 and a problem+json body giving the character offset and a message. Expressions longer than 2,000 characters or with more than 20 terms SHALL be rejected with HTTP 400.

#### Scenario: Syntax error
- **WHEN** a user searches `label:finance AND (name ~ "q4"`
- **THEN** the system SHALL respond with HTTP 400 and an offset pointing at the unclosed parenthesis

### Requirement: Values are never interpolated into queries
User-supplied values and key paths SHALL be passed to the database only as bound parameters. A query value containing SQL or JSON path syntax SHALL be treated as a literal string.

#### Scenario: Injection attempt
- **WHEN** a user searches `name = "x' OR 1=1 --"`
- **THEN** results SHALL contain only nodes named exactly `x' OR 1=1 --`, which is none

### Requirement: Search results respect authorization
Search SHALL return only nodes the caller can `read`, and only within the caller's tenant. The result count SHALL NOT reveal unreadable nodes. Results SHALL be paginated with a signed page token (50 results per page by default, at most 100) and ordered by `orderBy` (`modifiedTime`, `name`, `createdTime`, `size`) with `descending`, as listings are; the default SHALL be `modifiedTime` descending.

#### Scenario: Unreadable match is hidden
- **WHEN** a file named `salaries.xlsx` exists in a folder the caller cannot read and the caller searches `name ~ "salaries"`
- **THEN** the results SHALL be empty

#### Scenario: Readable match through a share
- **WHEN** the same file is shared with the caller as viewer and the caller searches again
- **THEN** the results SHALL contain it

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
