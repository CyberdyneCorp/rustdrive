# upload-hooks Specification

## Purpose
Tenant-supplied WebAssembly hooks that validate or process uploads: component upload and testing, bindings with filters and priority, pre-commit verdicts, post-commit processing, a sandbox with hard limits, and run records.

## Requirements

### Requirement: Hook component upload and validation
The system SHALL let a principal with the `drive.admin.hooks` permission (held by tenant admins) and the `rustdrive:admin` scope upload a WebAssembly component through `POST /v1/hooks`. It SHALL reject a component that does not implement a supported version of the `rustdrive:hooks` upload-hook world. Accepted components SHALL be stored versioned, staged (not bound), with their SHA-256.

#### Scenario: Valid component
- **WHEN** a tenant admin uploads a component that targets `rustdrive:hooks@0.1`
- **THEN** the system SHALL respond `201` with the component ID, version and SHA-256, in the staged state

#### Scenario: Wrong WIT world
- **WHEN** a tenant admin uploads a component that does not export `pre-commit` and `post-commit` with the expected signatures
- **THEN** the system SHALL respond `422` with code `invalid_component` naming the mismatch in `mismatch`, and store nothing

#### Scenario: Non-admin upload
- **WHEN** a user without `drive.admin.hooks` uploads a component
- **THEN** the system SHALL respond `403` and store nothing

### Requirement: Test against a sample file
`POST /v1/hooks/{id}/test` with a sample file SHALL run the component's pre-commit and post-commit functions in the sandbox without committing anything. It SHALL return the verdict, the metadata, labels and annotations the hook would write, its logs, fuel used and duration.

#### Scenario: Dry run of a reject hook
- **WHEN** an admin tests the `reject-executables` example against an ELF binary
- **THEN** the response SHALL show verdict `reject` with the hook's reason
- **AND** no node, version, metadata or event SHALL be created

### Requirement: Bindings with filter and priority
The system SHALL let an admin bind a component version to a trigger (`pre_commit` or `post_commit`) with a filter (folder subtree, mime types, size range), a priority and an enabled flag. Bound hooks SHALL run only for uploads that match the filter, in priority order. Rebinding a previous component version SHALL be the rollback path.

#### Scenario: Filter excludes an upload
- **WHEN** a pre-commit binding has the filter `mime: ["application/pdf"]` and a user uploads a PNG
- **THEN** the hook SHALL NOT run for that upload

#### Scenario: Rollback
- **WHEN** an admin rebinds a binding from component version 3 to version 2
- **THEN** later uploads SHALL run version 2

### Requirement: Pre-commit verdict
Matching pre-commit hooks SHALL run after the upload is staged and before the new version becomes visible, within a 2-second total budget per hook. A `reject(reason)` verdict SHALL abort the commit: no version, node change or event SHALL be written, the staged blob SHALL be discarded, and the uploader SHALL receive `422` with code `hook_rejected` and the reason. A hook that traps, exceeds a limit or times out SHALL fail closed with a generic reason unless its binding is fail-open.

#### Scenario: Hook blocks a commit
- **WHEN** a pre-commit hook returns `reject("executables are not allowed")` for an upload
- **THEN** the uploader SHALL receive `422` with code `hook_rejected` and that reason in `reason`, cut to 1 KiB with control characters removed
- **AND** the folder listing SHALL NOT show the file
- **AND** no `file.created` or `version.created` event SHALL be written
- **AND** a `hook.failed` event and a hook run record with outcome `rejected` SHALL be written

#### Scenario: Hook exceeds its budget
- **WHEN** a pre-commit hook runs longer than 2 seconds on a fail-closed binding
- **THEN** the hook SHALL be interrupted and the upload SHALL be rejected with the reason "the upload was rejected by an upload hook"
- **AND** the run record SHALL show outcome `timeout`

#### Scenario: No hooks role is reachable
- **WHEN** a fail-closed pre-commit binding matches an upload and no hooks role is configured or reachable
- **THEN** the upload SHALL be rejected with `422` `hook_rejected` and the generic reason
- **AND** with a fail-open binding the upload SHALL be accepted

#### Scenario: Accept with metadata
- **WHEN** a pre-commit hook accepts and sets metadata in its own namespace
- **THEN** the new version and that metadata SHALL be committed in the same transaction

### Requirement: Pre-commit hook point
Pre-commit hooks SHALL run with no database transaction open and before any event of the upload is appended, on every upload path: REST simple and resumable uploads, S3, WebDAV, MCP and anonymous file-request uploads. Each run SHALL see the file's name, path, MIME type and size, and the node and version IDs the commit then uses.

#### Scenario: A slow hook does not hold the change feed
- **WHEN** a pre-commit hook is running for an upload
- **THEN** no event of that upload SHALL exist and no transaction of that upload SHALL be open
- **AND** the change feed of every tenant SHALL keep answering

#### Scenario: Anonymous file-request upload
- **WHEN** an anonymous uploader sends a file to a file request whose folder is covered by a rejecting pre-commit binding
- **THEN** the uploader SHALL receive `422` with code `hook_rejected`
- **AND** nothing SHALL be created in the request's folder

### Requirement: Post-commit processing
Matching post-commit hooks SHALL run as background jobs after the commit. They SHALL be able to write metadata in their own `hook.<name>` namespace, add labels and annotations, and emit `hook.completed` or `hook.failed`. Failures SHALL be retried with the job queue's backoff and SHALL NOT change the committed version.

#### Scenario: EXIF extraction
- **WHEN** a JPEG is uploaded into a folder bound to the `exif-extractor` example
- **THEN** after the job runs, the file SHALL have metadata in the `hook.exif_extractor` namespace (hook names, like metadata namespaces, use `_`, not `-`)
- **AND** a `hook.completed` event SHALL be written

#### Scenario: Write outside its namespace
- **WHEN** a hook calls `set-metadata` for a namespace other than its own (`set-metadata` takes no namespace, so a document whose top-level key names a `system.*` or `hook.*` namespace, such as `{"system.labels": ...}`, is such a call)
- **THEN** the call SHALL return an error and nothing SHALL be written
- **AND** any other key, dotted or not (`exif.make`), SHALL be data of the hook's own `hook.<name>` document

### Requirement: Sandbox isolation and limits
Hooks SHALL run in a process separate from every API role. Each run SHALL have a fuel limit, an epoch deadline, a memory limit (default 64 MiB, over all the run's linear memories together) and a cap on decrypted bytes read. Hooks SHALL have no filesystem access and no network access except the host `http-fetch` call, which SHALL go through the egress proxy with the same SSRF rules and tenant allowlist as webhooks.

#### Scenario: Crash does not affect the API
- **WHEN** a hook triggers a host-process crash
- **THEN** API requests on every node SHALL keep succeeding
- **AND** the run SHALL be recorded as `crashed`

#### Scenario: Memory limit
- **WHEN** a hook tries to grow its memory beyond the limit
- **THEN** the allocation SHALL fail and the run SHALL be recorded as `limit_exceeded`

#### Scenario: Blocked network call
- **WHEN** a hook calls `http-fetch` for `http://169.254.169.254/latest/meta-data`
- **THEN** the call SHALL return an error and no connection SHALL be made

### Requirement: Run records and audit
The system SHALL record every hook run with binding, version, outcome, fuel used, duration and error, readable at `GET /v1/hooks/{id}/runs` by hook admins. Uploading, binding, enabling, disabling and rebinding hooks SHALL each write an audit log entry.

#### Scenario: Run history
- **WHEN** an admin reads the runs of a component
- **THEN** each run SHALL show outcome, fuel used and duration

#### Scenario: Audit on bind
- **WHEN** an admin enables a binding
- **THEN** the audit log SHALL contain an entry with the actor, binding and component version
