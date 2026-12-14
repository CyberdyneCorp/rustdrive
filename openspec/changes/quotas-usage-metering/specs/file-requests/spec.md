## ADDED Requirements

### Requirement: File-request uploads count against the request's creator
An upload through a file request SHALL count against the tenant's limit and the request creator's cap. When it would exceed either, the system SHALL refuse it with `507` and a generic message that reveals no usage figures, and SHALL store nothing.

#### Scenario: Request creator is at their cap
- **WHEN** an anonymous uploader sends a file through user O's request and O is at their cap
- **THEN** the system SHALL respond `507` with a message that the request cannot accept files now, without any byte counts
- **AND** no file, version or receipt SHALL be created
