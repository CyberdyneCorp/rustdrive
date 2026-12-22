## ADDED Requirements

### Requirement: Search by meaning
From release 3 the system SHALL find files whose text is close in meaning to a query, returning at most 50, the closest first, each with an excerpt. The query SHALL be sent in the request body.

#### Scenario: Different words
- **WHEN** a user searches by meaning for "how much did we pay for electricity" and a readable, indexed invoice says "energy bill, total 214.90"
- **THEN** the results SHALL contain that invoice

### Requirement: Results respect authorization
Results SHALL contain only files the caller can read at that moment, in the caller's tenant. Ranking SHALL be computed only over files in the caller's scope. The response SHALL NOT contain a total, a score, or any sign that other files matched. When access cannot be decided the system SHALL respond 503.

#### Scenario: Unreadable match
- **WHEN** the best match for a query is a file the caller cannot read
- **THEN** the response SHALL be the same as if that file did not exist

#### Scenario: Share revoked a moment ago
- **WHEN** a file's share with the caller was just revoked and the caller searches for its content
- **THEN** the results SHALL NOT contain it

#### Scenario: Nothing in scope
- **WHEN** a caller who can read no indexed file searches
- **THEN** the results SHALL be empty and the query SHALL NOT be sent to the gateway

### Requirement: Separate consent and scope
Indexing SHALL need a consent of its own, which states that vectors are not encrypted and that database backups keep them after a shred. Before consenting, the admin SHALL see how many files and bytes would be sent. Only shared drives chosen by the admin, and personal drives whose owner turned it on, SHALL be indexed. Confidential, quarantined and trashed files SHALL NOT be.

#### Scenario: Insights only
- **WHEN** an organization consented to insights but not to search
- **THEN** no vector SHALL be stored for its files

#### Scenario: Someone else's personal drive
- **WHEN** an admin tries to turn on indexing for another user's personal drive
- **THEN** the system SHALL refuse with 403

### Requirement: Vectors end with the content
Vectors SHALL be deleted in the same transaction that shreds the content's key or the tenant's keys, and when no eligible file has the content any more. The text SHALL NOT be stored beside its vectors.

#### Scenario: Tenant shred
- **WHEN** a tenant's keys are shredded
- **THEN** the database SHALL contain no vector of that tenant once the operation answers

### Requirement: Works without pgvector
On a database without the vector extension, migrations and every other feature SHALL work, and search by meaning SHALL be reported as unavailable. A tenant with vectors SHALL be movable to a shard without the extension, with a warning beforehand.

#### Scenario: Upgrade on plain PostgreSQL
- **WHEN** an operator upgrades an installation whose PostgreSQL lacks the extension
- **THEN** the migration SHALL succeed, and a search by meaning SHALL answer 404 with code `search_unavailable`

### Requirement: Model changes
Vectors of different models or sizes SHALL never be compared. A new model SHALL be indexed in the background while searches use the old vectors, then replace them. When the model behind a configured name changes without notice, search and indexing SHALL stop and an alert SHALL fire.

#### Scenario: Model replaced silently
- **WHEN** the daily check finds that a fixed sentence no longer gets the same vector
- **THEN** search by meaning SHALL answer 503 and no vector SHALL be added until an operator starts a new index

### Requirement: Indexing existing files
After consent, existing files SHALL be indexed in the background within a daily budget, taking tenants in turn, and requested insights SHALL go first. An admin SHALL see the progress and be able to pause it.

#### Scenario: Request during indexing
- **WHEN** an editor asks to describe a file while 50,000 files wait to be indexed
- **THEN** the request SHALL be processed before the waiting files
