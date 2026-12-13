# labels Specification

## Purpose
A tenant-wide catalog of labels that users attach to and detach from files and folders, usable in search, with every change published as an event.

## Requirements

### Requirement: Tenant label catalog
Each tenant SHALL have a catalog of labels, each with a unique name (case-insensitive, at most 64 characters, letters, digits, `-` and `_`) and a color. Any tenant member SHALL be able to list labels. Users holding `rustdrive:admin` or `rustdrive:member` SHALL be able to create labels. Only `rustdrive:admin` SHALL be able to rename, recolor or delete labels, and only with a token carrying the `rustdrive:admin` scope. Deleting a label SHALL detach it from every node.

#### Scenario: Create a label
- **WHEN** a member creates label `finance` with color `#2e7d32`
- **THEN** it SHALL appear in the tenant's label list

#### Scenario: Duplicate name
- **WHEN** a member creates `Finance` while `finance` exists
- **THEN** the system SHALL respond with HTTP 409

#### Scenario: Guest cannot create labels
- **WHEN** a `rustdrive:guest` creates a label
- **THEN** the system SHALL respond with HTTP 403

#### Scenario: Members do not change the catalog
- **WHEN** a `rustdrive:member` renames, recolors or deletes a label
- **THEN** the system SHALL respond with HTTP 403

### Requirement: Attach and detach labels
A user with `write` on a node SHALL be able to attach or detach labels from the tenant catalog through `PUT` and `DELETE` on `/v1/files/{id}/labels/{labelId}`, naming the label by its catalog ID. Labels SHALL be returned with the node when `fields` includes `labels`. Labels SHALL survive new versions, renames and moves, and SHALL be copied with the node.

#### Scenario: Attach a label
- **WHEN** an editor attaches `finance` to file F
- **THEN** `GET /v1/files/{F}?fields=labels` SHALL include `finance`

#### Scenario: Viewer cannot label
- **WHEN** a viewer attaches a label to file F
- **THEN** the system SHALL respond with HTTP 403

#### Scenario: Unknown label
- **WHEN** an editor attaches a label ID not in the tenant's catalog
- **THEN** the system SHALL respond with HTTP 404

### Requirement: Label changes are evented
Attaching or detaching a label SHALL write a `metadata.updated` event for the node with namespace `system.labels` in the same transaction.

#### Scenario: Attach event
- **WHEN** a label is attached to file F
- **THEN** the change feed SHALL contain `metadata.updated` for F with namespace `system.labels`
