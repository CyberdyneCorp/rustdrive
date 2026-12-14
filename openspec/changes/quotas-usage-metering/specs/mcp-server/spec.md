## ADDED Requirements

### Requirement: Storage quota errors in tools
A write tool whose operation is refused with `quota_exceeded` SHALL return a tool error (`isError: true`) whose text names the scope (tenant limit or the caller's cap) and the free bytes, with the code `quota_exceeded` in its structured content. Read tools SHALL never fail for storage reasons.

#### Scenario: Agent writes into a full tenant
- **WHEN** an agent calls the file-writing tool for a 10 MB file in a tenant with 1 MB free
- **THEN** the tool result SHALL be an error naming the tenant limit and the free bytes, and no file SHALL be created

#### Scenario: Reading in a full tenant
- **WHEN** an agent reads a file in a tenant that is over its limit
- **THEN** the read tool SHALL succeed
