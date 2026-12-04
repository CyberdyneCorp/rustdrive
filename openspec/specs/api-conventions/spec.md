# api-conventions Specification

## Purpose
Define the conventions every Rustdrive API endpoint follows: cursor pagination, partial responses, ETags and conditional requests, idempotency keys, problem+json errors, and a published, diff-checked OpenAPI document.

## Requirements

### Requirement: Cursor pagination
Every list endpoint SHALL return results in pages with an opaque `nextPageToken`, accept `pageSize` up to a documented maximum, and return no `nextPageToken` on the last page.

#### Scenario: Walk a folder of 250 items with pageSize 100
- **WHEN** a client lists the folder and follows `nextPageToken`
- **THEN** it SHALL receive 100, 100 and 50 items, each item exactly once, and no token after the third page

#### Scenario: Tampered page token
- **WHEN** a client sends a page token that was not issued by the server
- **THEN** the system SHALL respond 400 with a problem+json body

### Requirement: Partial responses
Resource endpoints SHALL accept a `fields` parameter and return only the requested fields.

#### Scenario: Request two fields
- **WHEN** a client gets a file with `fields=id,name`
- **THEN** the response body SHALL contain only `id` and `name`

### Requirement: ETags and optimistic concurrency
Every file and folder SHALL carry an ETag that changes on every state change. Updates SHALL honor `If-Match` and reads SHALL honor `If-None-Match`.

#### Scenario: Stale update
- **WHEN** a client renames a file with an `If-Match` that no longer matches
- **THEN** the system SHALL respond 412 and SHALL NOT apply the change

#### Scenario: Unchanged read
- **WHEN** a client gets a file with an `If-None-Match` equal to the current ETag
- **THEN** the system SHALL respond 304 with no body

### Requirement: Idempotent creates
POST endpoints that create a resource from a JSON body SHALL accept an `Idempotency-Key` header. A repeated request with the same key and caller within 24 hours SHALL return the original response without repeating the effect. Only JSON responses of at most 64 KiB SHALL be stored; upload and streaming endpoints SHALL ignore the header. The same key with a different body SHALL be rejected.

#### Scenario: Retried create
- **WHEN** a client sends the same create-folder request twice with one `Idempotency-Key`
- **THEN** exactly one folder SHALL exist and both responses SHALL be identical

#### Scenario: Upload with an Idempotency-Key
- **WHEN** a client sends a simple upload or a tus request with an `Idempotency-Key` header
- **THEN** the system SHALL process it as if the header were absent and store no response

#### Scenario: Key reused with a different body
- **WHEN** a client reuses an `Idempotency-Key` with a different request body
- **THEN** the system SHALL respond 422

### Requirement: Problem details errors
Every error response SHALL be `application/problem+json` per RFC 9457 with `type`, `title`, `status` and a stable machine-readable `code`, and SHALL NOT include stack traces or internal identifiers of other tenants.

#### Scenario: Not found
- **WHEN** a client gets an unknown file ID
- **THEN** the response SHALL be 404 with `Content-Type: application/problem+json` and `code` `not_found`

### Requirement: Published OpenAPI document
The system SHALL serve an OpenAPI 3.1 document describing every public endpoint, generated from the code. CI SHALL fail when the committed document differs from the generated one.

#### Scenario: Endpoint added without regenerating
- **WHEN** a change adds an endpoint and the committed OpenAPI document is not updated
- **THEN** the CI OpenAPI check SHALL fail
