# mcp-server Specification

## Purpose
The Model Context Protocol endpoint that gives AI agents OAuth-authorized, scope-gated tools and resources over a user's drive, with bounded reads and annotated destructive tools.

## Requirements

### Requirement: MCP endpoint and authorization
The system SHALL serve MCP over streamable HTTP at `/mcp`. It SHALL publish OAuth protected-resource metadata naming Pyloros as the authorization server. It SHALL accept only access tokens whose audience is the `/mcp` resource. Requests without a valid token SHALL receive `401` with a `WWW-Authenticate` header pointing to that metadata.

#### Scenario: Unauthenticated client discovers the authorization server
- **WHEN** an MCP client calls `/mcp` without a token
- **THEN** the system SHALL respond `401` with `WWW-Authenticate` naming the protected-resource metadata URL
- **AND** that metadata SHALL list Pyloros as the authorization server

#### Scenario: Token for another resource is refused
- **WHEN** a client presents a valid Pyloros token whose audience is `/api`, not `/mcp`
- **THEN** the system SHALL respond `401`

#### Scenario: Valid token
- **WHEN** a client presents a token with audience `/mcp`
- **THEN** the session SHALL act as the token's user, limited to the token's scopes

### Requirement: Scope-gated tool catalog
The tool list SHALL depend on the token's scopes: `rustdrive:read` exposes read tools, `rustdrive:write` adds write tools, and `rustdrive:share` adds sharing tools. A call to a tool outside the token's scopes SHALL fail with a tool error and SHALL be audited. Every tool SHALL also pass the per-node ReBAC check for the user.

#### Scenario: Read-only token sees read tools only
- **WHEN** a client with only `rustdrive:read` lists tools
- **THEN** the list SHALL contain `search_files`, `list_folder`, `read_file`, `get_metadata`, `get_changes`
- **AND** SHALL NOT contain `upload_file`, `move`, `set_metadata`, `annotate`, `share`, `create_share_link` or `create_file_request`

#### Scenario: Out-of-scope tool call
- **WHEN** a read-only client calls `upload_file` anyway
- **THEN** the call SHALL fail with an insufficient-scope error, nothing SHALL be written, and an audit entry SHALL record the denial

#### Scenario: Scope allows but ReBAC denies
- **WHEN** a client with `rustdrive:write` calls `move` on a file the user can only read
- **THEN** the call SHALL fail with a permission error and nothing SHALL change

### Requirement: Read tools
`search_files` SHALL accept a query and the phase-3 filter language and return matching readable nodes. `list_folder` SHALL return a page of a folder's readable children with a cursor. `get_metadata` SHALL return a node's metadata namespaces. `get_changes` SHALL return events after a cursor (polling), filtered by read permission.

#### Scenario: Search respects authz
- **WHEN** an agent searches for a term present in a file the user cannot read
- **THEN** that file SHALL NOT appear in the results

#### Scenario: Paged folder listing
- **WHEN** an agent lists a folder with 500 children
- **THEN** the first result SHALL contain at most the page size and a cursor for the next page

### Requirement: Bounded file reading
`read_file` SHALL return text content only, in chunks with an offset and a maximum length set by the server. For binary MIME types it SHALL return an error with the file's metadata instead of bytes. It SHALL refuse files above a configured size unless a chunk range is given.

#### Scenario: Chunked read
- **WHEN** an agent reads a 5 MB text file with no range
- **THEN** the result SHALL hold the first chunk, up to the server maximum, plus the next offset

#### Scenario: Binary file
- **WHEN** an agent calls `read_file` on an image
- **THEN** the tool SHALL return an error saying the content is binary, and no bytes

### Requirement: Write and share tools
`upload_file`, `move`, `set_metadata`, `annotate`, `share`, `create_share_link` and `create_file_request` SHALL call the same use cases as the REST API. They write the same versions, events and audit entries, and each SHALL return the affected node's ID. `set_metadata` SHALL refuse reserved namespaces owned by protocols or hooks (`s3.*`, `dav.*`, `hook.*`).

#### Scenario: Upload creates a version and an event
- **WHEN** an agent calls `upload_file` with a name, parent and text content
- **THEN** a file and version SHALL be created and a `file.created` event SHALL be written with the agent's user as actor

#### Scenario: Reserved namespace
- **WHEN** an agent calls `set_metadata` on namespace `hook.exif`
- **THEN** the tool SHALL fail and the namespace SHALL be unchanged

### Requirement: Destructive tool annotations
Tools that make content public or share it outside the caller (`share`, `create_share_link`, `create_file_request`) SHALL carry `destructiveHint: true`. Read tools SHALL carry `readOnlyHint: true`. `move` SHALL carry `idempotentHint: false`.

#### Scenario: Annotations in the tool list
- **WHEN** a client lists tools with a token that has `rustdrive:share`
- **THEN** `create_share_link` SHALL have `destructiveHint: true` and `list_folder` SHALL have `readOnlyHint: true`

### Requirement: Resources
The server SHALL expose `rustdrive://file/{id}` (metadata plus text content within the read limit) and `rustdrive://folder/{id}` (a page of children). Reading a resource the user cannot read SHALL fail with a not-found error.

#### Scenario: Unreadable resource
- **WHEN** an agent reads `rustdrive://file/{id}` for a file it has no read permission on
- **THEN** the server SHALL return a not-found error and SHALL NOT reveal the file's name

### Requirement: Storage quota errors in tools
A write tool whose operation is refused with `quota_exceeded` SHALL return a tool error (`isError: true`) whose text names the scope (tenant limit or the caller's cap) and the free bytes, with the code `quota_exceeded` in its structured content. Read tools SHALL never fail for storage reasons.

#### Scenario: Agent writes into a full tenant
- **WHEN** an agent calls the file-writing tool for a 10 MB file in a tenant with 1 MB free
- **THEN** the tool result SHALL be an error naming the tenant limit and the free bytes, and no file SHALL be created

#### Scenario: Reading in a full tenant
- **WHEN** an agent reads a file in a tenant that is over its limit
- **THEN** the read tool SHALL succeed
