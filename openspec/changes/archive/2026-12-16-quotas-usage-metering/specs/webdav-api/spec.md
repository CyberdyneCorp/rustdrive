## ADDED Requirements

### Requirement: Insufficient storage
A WebDAV `PUT` or `COPY` that would exceed the tenant's storage limit or the caller's storage cap SHALL fail with `507 Insufficient Storage` and a plain-text reason naming the scope, and SHALL change nothing. A `PUT` with a `Content-Length` or `X-Expected-Entity-Length` SHALL be refused before its body is stored. `GET`, `PROPFIND`, `DELETE`, `MOVE`, `MKCOL`, `LOCK`, `UNLOCK` and the safe-save merge SHALL never fail for storage reasons.

#### Scenario: Finder copies into a full tenant
- **WHEN** a client PUTs a 500 MB file with `Content-Length` into a tenant with 100 MB free
- **THEN** the system SHALL respond `507` and create no file

#### Scenario: Move in a full tenant
- **WHEN** a client MOVEs a file within a tenant that is over its limit
- **THEN** the move SHALL succeed

### Requirement: Quota properties
`PROPFIND` on a collection SHALL answer the RFC 4331 live properties `DAV:quota-used-bytes` and `DAV:quota-available-bytes` from the caller's tighter scope: the caller's cap when it leaves less room than the tenant limit, else the tenant limit. Without any limit, `DAV:quota-available-bytes` SHALL be omitted.

#### Scenario: Free space in the file manager
- **WHEN** a user with a 10 GB cap who has used 4 GB in a tenant with ample room asks for the quota properties of their drive root
- **THEN** `DAV:quota-used-bytes` SHALL be the user's 4 GB and `DAV:quota-available-bytes` SHALL be 6 GB
