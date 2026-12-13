# annotations Specification

## Purpose
Typed annotations anchored to a place in a file (a page region, a text range, a time span), kept across new versions, readable, editable, resolvable and deletable by those with access, and recorded as events and in the audit log.

## Requirements

### Requirement: Annotations with typed anchors
A user with `comment` on a file SHALL be able to create an annotation through `POST /v1/files/{id}/annotations` with an anchor and a JSON object body. The anchor type SHALL be one of:
- `text_range` with `start` and `end` character offsets
- `bbox` with `page` and normalized `x`, `y`, `w`, `h` between 0 and 1
- `time_range` with `start_ms` and `end_ms`

The system SHALL reject an anchor with an unknown type, missing fields, `end` before `start`, or a box outside the unit square with HTTP 422.

#### Scenario: Box on a PDF page
- **WHEN** a commenter posts an annotation with anchor `{"type":"bbox","page":3,"x":0.12,"y":0.40,"w":0.2,"h":0.05}`
- **THEN** the system SHALL store it with the current version id, the author and the creation time

#### Scenario: Text offsets count code points
- **WHEN** a client selects `party` in a text file whose content is `🎉 party`
- **THEN** the anchor SHALL be `{"type":"text_range","start":2,"end":7}`: offsets count Unicode code points, so the emoji is one character

#### Scenario: Invalid range
- **WHEN** a client posts a `time_range` with `start_ms` 5000 and `end_ms` 1000
- **THEN** the system SHALL respond with HTTP 422

#### Scenario: Viewer cannot annotate
- **WHEN** a user with only `read` on file F posts an annotation
- **THEN** the system SHALL respond with HTTP 403

#### Scenario: Body limits
- **WHEN** a commenter posts an annotation whose body is not a JSON object, or is larger than 32 KiB serialized
- **THEN** the system SHALL respond with HTTP 400 or HTTP 413 respectively

### Requirement: Annotations are kept across versions
Each annotation SHALL record the version it was made on. Uploading a new version SHALL NOT delete or move annotations. Listing annotations SHALL return all of them by default and SHALL accept a `version` filter. Each item SHALL say whether it was made on the current version.

#### Scenario: Annotation after a new version
- **WHEN** an annotation is made on version 1 of file F and version 2 is then uploaded
- **THEN** the annotation SHALL still be listed, with its version id 1 and `on_current_version: false`

### Requirement: Read, update, resolve and delete annotations
Users with `read` on a file SHALL be able to list and read its annotations. The author SHALL be able to edit the body. Any user with `comment` SHALL be able to resolve or reopen an annotation. The author or a user with `manage` SHALL be able to delete it.

#### Scenario: Resolve
- **WHEN** a commenter resolves an annotation
- **THEN** it SHALL show `resolved_at` and the resolver, and be excluded by `?resolved=false`

#### Scenario: Non-author cannot edit
- **WHEN** a commenter who is not the author edits an annotation's body
- **THEN** the system SHALL respond with HTTP 403 and record an audited `authz.denied` event naming the operation `annotation.edit_body`

### Requirement: Annotation changes are evented and audited
Creating, updating, resolving, reopening and deleting an annotation SHALL write `annotation.created`, `annotation.updated`, `annotation.resolved`, `annotation.reopened` or `annotation.deleted` events in the same transaction. Events SHALL carry ids and anchor type, not the body.

#### Scenario: Created event
- **WHEN** an annotation is created on file F
- **THEN** the change feed SHALL contain `annotation.created` for F with the annotation id
