## MODIFIED Requirements

### Requirement: Filtered listings
Folder listings and searches SHALL return only nodes the caller can `read`. Pagination SHALL stay stable: a page SHALL never contain an unreadable node, and the next-page cursor SHALL continue after the last node checked. The children of one page SHALL be checked in bulk requests, never with one request per child.

#### Scenario: Mixed-permission folder
- **WHEN** a folder holds 10 children and the caller can read 6 of them through direct grants, without read on the folder
- **THEN** the listing SHALL contain exactly those 6 children

#### Scenario: Listing latency budget
- **WHEN** a folder with 1,000 children is listed page by page in the perf budget test
- **THEN** p99 latency per page SHALL be under 150 ms with the identity provider co-located

## ADDED Requirements

### Requirement: Bounded bulk checks
A request that needs many authorization decisions SHALL split them into bulk requests of at most 25 items. It SHALL send at most 4 of them at a time, and concurrent ratings SHALL share a fixed allowance of additional requests. Each decision SHALL be applied to the object it was asked for.

#### Scenario: Large rating on a slow identity provider
- **WHEN** 200 nodes are checked while the identity provider takes 9 ms per item
- **THEN** every bulk request SHALL finish within the 1 s request timeout, and the 200 decisions SHALL be ready within 500 ms

#### Scenario: Denied items keep their place
- **WHEN** a rating split into several bulk requests holds nodes the caller cannot read among nodes they can
- **THEN** exactly the unreadable nodes SHALL be denied

#### Scenario: Many ratings at once
- **WHEN** 20 ratings of 400 nodes run at the same time
- **THEN** at most 20 bulk requests plus the shared allowance of 8 SHALL be in flight

### Requirement: Bulk checks fail closed
A request that needs several bulk requests SHALL succeed only if every item was decided. A failed, partial or undetermined bulk request SHALL fail the whole request with HTTP 503 and SHALL NOT count as a denial or an allow.

#### Scenario: One bulk request fails
- **WHEN** one of a rating's bulk requests times out, or leaves one item undecided
- **THEN** the request SHALL answer HTTP 503 `unavailable`, whatever the other bulk requests answered
