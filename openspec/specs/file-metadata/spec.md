# file-metadata Specification

## Purpose
Structured metadata on files: namespaced JSON documents whose access follows the file's permissions, which survive new versions, and which can be validated against JSON Schemas registered by an admin, each document keeping the schema version it was written against.

## Requirements

### Requirement: Namespaced metadata documents
Each file and folder SHALL carry zero or more metadata documents, one per namespace. A namespace SHALL follow the naming rule below. A document SHALL be a JSON object of at most 64 KiB. Documents SHALL be read and written through `GET`, `PUT`, `PATCH` (JSON Merge Patch) and `DELETE` on `/v1/files/{id}/metadata/{namespace}`. `GET /v1/files/{id}?fields=metadata` SHALL return all namespaces the caller can read.

#### Scenario: Write and read a namespace
- **WHEN** an editor of file F sends `PUT /v1/files/{F}/metadata/legal.contract` with `{"status":"draft"}`
- **THEN** a later `GET` on the same path SHALL return `{"status":"draft"}`

#### Scenario: Merge patch
- **WHEN** an editor sends `PATCH` with `{"status":"signed","signed_at":"2026-12-01"}` to a document holding `{"status":"draft","party":"Acme"}`
- **THEN** the document SHALL become `{"status":"signed","party":"Acme","signed_at":"2026-12-01"}`

#### Scenario: Document too large
- **WHEN** a client writes a 70 KiB document
- **THEN** the system SHALL respond with HTTP 413 and keep the previous document

### Requirement: Namespace names
A namespace SHALL be a lowercase name of exactly two dot-separated segments (for example `legal.contract`, `ai.summary`, `hook.exif`), each starting with a letter and made of letters, digits and `_`, of at most 128 characters in total, so that `metadata.<namespace>.<key path>` in a search query is unambiguous. `system.labels` SHALL be reserved for label events and SHALL NOT be stored or returned as a document.

#### Scenario: Three-segment namespace rejected
- **WHEN** an editor sends `PUT /v1/files/{F}/metadata/legal.contract.v2`
- **THEN** the system SHALL respond with HTTP 400 and store nothing

#### Scenario: Reserved label namespace
- **WHEN** an editor sends `PUT /v1/files/{F}/metadata/system.labels`
- **THEN** the system SHALL respond with HTTP 403

### Requirement: Metadata access follows node permissions
Reading metadata SHALL require `read` on the node. Writing or deleting metadata SHALL require `write` on the node. Namespaces starting with `hook.` SHALL be writable only by the upload hook that owns them, and namespaces starting with `system.` only by Rustdrive itself. Both SHALL be readable by anyone with `read`.

#### Scenario: Viewer cannot write metadata
- **WHEN** a viewer of file F sends `PUT /v1/files/{F}/metadata/legal.contract`
- **THEN** the system SHALL respond with HTTP 403 and leave the namespace unchanged

#### Scenario: User cannot write a hook namespace
- **WHEN** an editor sends `PUT /v1/files/{F}/metadata/hook.exif`
- **THEN** the system SHALL respond with HTTP 403

### Requirement: Metadata survives new versions
Metadata SHALL belong to the node, not to a version. Uploading a new version, restoring an older version, renaming or moving a node SHALL keep all its metadata documents unchanged. Copying a node SHALL copy its metadata documents to the new node.

#### Scenario: New version keeps metadata
- **WHEN** file F has `legal.contract = {"status":"signed"}` and a new version of F is uploaded
- **THEN** `GET /v1/files/{F}/metadata/legal.contract` SHALL still return `{"status":"signed"}`

### Requirement: Registered JSON Schemas
A tenant admin SHALL be able to register a JSON Schema (draft 2020-12) for a namespace through `POST /v1/metadata-schemas`; registering again SHALL create a new schema version. Every write to that namespace SHALL be validated against the latest version. An invalid write SHALL be rejected with HTTP 422, listing each violation's JSON Pointer and message.

#### Scenario: Valid document accepted
- **WHEN** a schema for `legal.contract` requires `status` in `["draft","signed"]` and an editor writes `{"status":"signed"}`
- **THEN** the write SHALL succeed and record the schema version

#### Scenario: Invalid document rejected
- **WHEN** an editor writes `{"status":"maybe"}` to `legal.contract`
- **THEN** the system SHALL respond with HTTP 422 naming `/status` as the violating path

#### Scenario: System namespaces take no schema
- **WHEN** a tenant admin posts a schema for `system.audit`
- **THEN** the request SHALL be rejected with HTTP 400 and no schema SHALL be stored, so Rustdrive's own writes cannot be made to fail

#### Scenario: Non-admin cannot register a schema
- **WHEN** a `rustdrive:member` without admin rights posts a schema
- **THEN** the system SHALL respond with HTTP 403

### Requirement: Documents keep their schema version
Each document SHALL record the schema version it was validated against. Registering a new schema version SHALL NOT change or revalidate existing documents.

#### Scenario: New schema version leaves old documents alone
- **WHEN** a document was written under schema version 1 and the admin registers version 2
- **THEN** the document SHALL still report schema version 1 until it is next written

### Requirement: Optimistic concurrency on metadata
Each metadata document SHALL have an ETag. `PUT`, `PATCH` and `DELETE` with `If-Match` SHALL fail with HTTP 412 when the ETag does not match the current document.

#### Scenario: Concurrent edit
- **WHEN** two clients read the same document and both send `PATCH` with the read ETag
- **THEN** the first SHALL succeed and the second SHALL receive HTTP 412

### Requirement: Metadata changes are evented
Every metadata write or delete SHALL write a `metadata.updated` event naming the node, the namespace and the changed top-level keys, but not their values, in the same transaction.

#### Scenario: Event on write
- **WHEN** an editor patches `legal.contract.status`
- **THEN** the change feed SHALL contain `metadata.updated` for that node with namespace `legal.contract` and changed key `status`
