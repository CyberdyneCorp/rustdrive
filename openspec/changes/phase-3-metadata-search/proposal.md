# Proposal: Phase 3 — Metadata & search

Roadmap phase: **3 · Metadata & search** (2 weeks). See [ROADMAP.md](../../../ROADMAP.md).

## Why

Files are opaque blobs after phase 2: users can store and share them, but cannot describe, discuss or find them. Phase 5 hooks, the phase 4b MCP tools, and the backlog AI pipeline all need a structured place to write facts about a file and a query language to read them back. Phase 3 delivers that before those consumers are built.

## What Changes

- Namespaced JSON metadata per file and folder (`ai.summary`, `legal.contract`, `hook.<name>`, …). It is read and written per namespace and optionally validated against a tenant-registered JSON Schema.
- Metadata belongs to the node, not to a version, so it survives new versions.
- Annotations with typed anchors (text range, bounding box, time range), tied to the version they were made on and kept across later versions.
- Threaded comments on files, optionally anchored, with resolve and reopen.
- Tenant-wide labels with colors, attached to files and folders.
- Search over name, MIME, owner, dates, labels and metadata through a small filter language (e.g. `metadata.legal.contract.status = "signed" AND label:finance`). Results are filtered by ReBAC.
- Events `metadata.updated`, `annotation.*`, `comment.*` and audit entries for these changes.
- Web: file preview (images, PDF, text and Markdown, audio and video), a metadata editor with forms generated from JSON Schemas, annotations drawn on the preview, comments, labels and search.

## Non-goals

- Full-text search inside file content, OCR, embeddings or semantic search (backlog: AI metadata pipeline).
- Thumbnails (backlog).
- Writing metadata from WASM hooks (phase 5 uses the namespaces defined here).
- S3 tags and WebDAV dead properties mapping into `s3.*` and `dav.props` (phase 4a uses the namespaces defined here).
- Comment notifications by email.

## Capabilities

### New Capabilities

- `file-metadata`: namespaced JSON documents per node, schema registration and validation, namespace write rules, concurrency control.
- `annotations`: typed anchors on a specific version, kept across versions, with body, author and resolution.
- `comments`: threaded, optionally anchored discussions on files, with resolve and reopen.
- `labels`: tenant label catalog and attaching labels to nodes.
- `search`: filter language over names, attributes, labels and metadata, compiled to indexed queries, with authz-filtered, paginated results.
- `web-metadata`: preview, metadata editor, annotation tools, comments panel, labels and search UI.

### Modified Capabilities

None. Phase 1–2 capabilities are not archived yet; how they interact with these features is specified here.

## Impact

- Code: new use cases and repositories in `application` and `adapters/postgres`; a filter-language parser and compiler in `domain`; JSON Schema validation in `application`.
- Database: tables `metadata`, `metadata_schemas`, `annotations`, `comments`, `labels`, `node_labels`; GIN indexes on `metadata.doc` and trigram indexes on `nodes.name`.
- APIs: `/v1/files/{id}/metadata/{namespace}`, `/v1/metadata-schemas`, `/v1/files/{id}/annotations`, `/v1/files/{id}/comments`, `/v1/labels`, `/v1/files/{id}/labels`, `q=` on `GET /v1/files`.
- Web: preview components and new view models.
