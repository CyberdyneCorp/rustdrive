# webdav-api Specification

## Purpose
The WebDAV gateway for desktop clients: app-password authentication, drive namespace mapping, class 1 operations, dead properties stored as metadata, and class 2 locks that hold across nodes.

## Requirements

### Requirement: WebDAV endpoint and authentication
The system SHALL serve WebDAV at `/dav`, over TLS only. Requests SHALL authenticate with HTTP Basic using the app password's login (its key ID, shown with the password at creation) and the app password. Plain-HTTP requests SHALL be refused, except when the operator explicitly enables a development mode.

#### Scenario: Mount with an app password
- **WHEN** a client sends PROPFIND to `/dav/` with valid app-password Basic credentials
- **THEN** the system SHALL respond `207 Multi-Status` listing the drives the user can read

#### Scenario: Wrong password
- **WHEN** the app password is wrong, revoked or expired
- **THEN** the system SHALL respond `401` with a `WWW-Authenticate: Basic` challenge

#### Scenario: Plain HTTP refused
- **WHEN** a request reaches `/dav` over plain HTTP in production mode
- **THEN** the system SHALL refuse it and SHALL NOT process the credentials

#### Scenario: Development mode is announced
- **WHEN** a node starts the dav role with `dav.allow_insecure_http` set
- **THEN** it SHALL accept Basic authentication over plain HTTP
- **AND** it SHALL log a warning at startup that the setting is for development only

### Requirement: Namespace mapping
`/dav/<drive>/<path>` SHALL map to the drive's folder tree, where `<drive>` is the drive's bucket name (its slug, or `personal` for the caller's own personal drive). A credential scoped to a folder SHALL see that folder as its root. Only nodes the caller can read SHALL appear, and trashed nodes SHALL be hidden.

#### Scenario: Scoped app password sees its folder as root
- **WHEN** an app password scoped to `/Projects` sends PROPFIND to `/dav/`
- **THEN** the response SHALL list the contents of `/Projects`

#### Scenario: Unreadable node
- **WHEN** a client requests a path to a node it cannot read
- **THEN** the system SHALL respond `404`

### Requirement: Class 1 operations
The endpoint SHALL support OPTIONS, PROPFIND (depth 0 and 1; depth infinity refused), GET, HEAD, PUT, DELETE, MKCOL, COPY, MOVE and PROPPATCH. GET SHALL support Range. PUT SHALL go through the shared upload use case: each PUT on an existing file SHALL create a new version. DELETE SHALL move nodes to trash. MOVE SHALL rename or reparent the node, keeping its ID and versions.

#### Scenario: PUT creates a new version
- **WHEN** a client PUTs `/dav/personal/notes.md` over an existing file
- **THEN** the file SHALL keep its ID and gain a new version, and a `version.created` event SHALL be written

#### Scenario: MOVE keeps identity
- **WHEN** a client MOVEs a folder to a new parent
- **THEN** the folder ID, its children and their versions SHALL be unchanged and a `file.moved` event SHALL be written

#### Scenario: Refused MOVE or COPY keeps the destination
- **WHEN** a client MOVEs or COPYs a node onto an existing destination and the request is refused (across drives, into the source's own subtree, the credential's own folder, a lock, an unavailable dependency)
- **THEN** the system SHALL answer the refusal (`403`, `423`, `503`) and the destination SHALL NOT be trashed

#### Scenario: COPY of a confidential folder
- **WHEN** a client COPYs a confidential folder with `Depth: infinity`
- **THEN** the copy SHALL be made in one step with its subtree and SHALL keep the confidential flag; a `Depth: 0` COPY of a confidential folder SHALL be refused with `403`

#### Scenario: Depth infinity refused
- **WHEN** a client sends PROPFIND with `Depth: infinity`
- **THEN** the system SHALL respond `403` with the `propfind-finite-depth` precondition

#### Scenario: Write without permission
- **WHEN** a caller with read-only access PUTs, DELETEs, MOVEs or MKCOLs
- **THEN** the system SHALL respond `403` and nothing SHALL change

### Requirement: Dead properties map to metadata
PROPPATCH on properties outside the DAV: namespace SHALL be stored in the node's `dav.props` metadata namespace and returned by PROPFIND. Live properties SHALL be read-only. Metadata namespaces starting with `dav.` SHALL be writable only through the WebDAV endpoint; the REST API and MCP SHALL refuse writes to them with `403` and SHALL still return them to readers.

#### Scenario: Custom property round-trip
- **WHEN** a client sets property `{urn:example}color` to `blue` via PROPPATCH
- **THEN** a later PROPFIND for that property SHALL return `blue`
- **AND** `GET /v1/files/{id}/metadata/dav.props` SHALL include it

#### Scenario: REST cannot write the WebDAV namespace
- **WHEN** an editor sends `PUT /v1/files/{id}/metadata/dav.props`
- **THEN** the system SHALL respond `403` and the namespace SHALL be unchanged

### Requirement: Class 2 locking across nodes
The endpoint SHALL support LOCK and UNLOCK with exclusive and shared write locks, lock timeouts, lock refresh and `If` header lock tokens. Locks SHALL be stored centrally so a lock taken through one node is enforced on every node. Expired locks SHALL stop being enforced.

#### Scenario: Lock enforced on another node
- **WHEN** client A locks a file through node 1
- **AND** client B PUTs the same file through node 2 without the lock token
- **THEN** node 2 SHALL respond `423 Locked`

#### Scenario: Lock expires
- **WHEN** a lock's timeout passes without a refresh
- **THEN** another client SHALL be able to write the file

#### Scenario: Unlock by a different user
- **WHEN** a user who does not own the lock sends UNLOCK with a guessed token
- **THEN** the system SHALL respond `403` and the lock SHALL stay

#### Scenario: REST writes honor WebDAV locks
- **WHEN** a user other than the lock owner renames, moves, trashes, deletes, uploads a new version of, or restores a version of a file locked through WebDAV, through the REST API
- **THEN** the system SHALL respond `423` with code `locked` and the file SHALL be unchanged
- **AND** the same request by the lock owner SHALL succeed

#### Scenario: A locked folder's members are locked too
- **WHEN** a folder is locked by another user and a request adds a file or folder to it, copies or moves a node into it, or moves, renames, trashes or deletes a node in it
- **THEN** the system SHALL respond `423` with code `locked` and nothing SHALL change

#### Scenario: A lock inside a subtree protects it
- **WHEN** a file is locked by another user and a request renames, moves, trashes or permanently deletes a folder that contains it
- **THEN** the system SHALL respond `423` with code `locked`, and the folder, the file and the lock SHALL be unchanged

### Requirement: Client compatibility
The endpoint SHALL pass the litmus basic, copymove, props and locks suites in CI. It SHALL also mount and support browse, copy-in, rename and delete in macOS Finder, Windows Explorer, davfs2 and rclone. Desktop clients are checked by hand per release.

#### Scenario: litmus in CI
- **WHEN** CI runs litmus against the compose stack
- **THEN** the basic, copymove, props and locks suites SHALL pass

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
