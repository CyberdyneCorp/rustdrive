## ADDED Requirements

### Requirement: Nodes in a tree
Each drive SHALL hold a tree of nodes of kind file, folder or shortcut. Every node except a drive root SHALL have exactly one parent folder in the same drive. Names SHALL be unique among the non-trashed children of a folder.

#### Scenario: Create a folder
- **WHEN** a user with write access creates folder "Reports" in a folder
- **THEN** the system SHALL create it, return its ID and ETag, and record a `file.created` event

#### Scenario: Duplicate name
- **WHEN** a user creates a node whose name equals a non-trashed sibling's name
- **THEN** the system SHALL respond 409 with code `name_conflict`

#### Scenario: Create without write access
- **WHEN** a user without access to the drive creates a folder in it
- **THEN** the system SHALL respond 404 and create nothing

### Requirement: Shortcuts
A shortcut SHALL point to another node in the same tenant. Reading a shortcut SHALL return the target's ID; the shortcut SHALL NOT grant access the caller does not otherwise have.

#### Scenario: Shortcut to an inaccessible node
- **WHEN** a user follows a shortcut whose target is in a drive the user cannot access
- **THEN** the system SHALL respond 404 for the target

### Requirement: List children
The system SHALL list the children of a folder, ordered by a requested key (name, modified time, size; folders first by default), excluding trashed nodes unless asked.

#### Scenario: List a folder
- **WHEN** a user lists a folder with `orderBy=name`
- **THEN** the system SHALL return its non-trashed children, folders first, then files, each group sorted by name

### Requirement: Rename and move
The system SHALL rename a node or move it to another folder in the same drive in one operation, keeping its ID and versions. A folder SHALL NOT be moved into itself or its descendants. Moves across drives SHALL be rejected in phase 1.

#### Scenario: Move a folder
- **WHEN** a user moves folder A into folder B
- **THEN** A and all its descendants SHALL appear under B with unchanged IDs, and one `file.moved` event SHALL be recorded

#### Scenario: Move into own descendant
- **WHEN** a user moves folder A into A/child
- **THEN** the system SHALL respond 409 with code `cycle`

### Requirement: Copy
Copying a file SHALL create a new node whose current version references the same blob, without copying bytes. Copying a folder SHALL copy its subtree.

#### Scenario: Copy a large file
- **WHEN** a user copies a 2 GB file
- **THEN** the copy SHALL appear immediately, the blob's reference count SHALL increase by one, and no bytes SHALL be rewritten in blob storage

### Requirement: Star
Each user SHALL be able to star and unstar nodes they can access; stars SHALL be per user.

#### Scenario: Star is private
- **WHEN** user A stars a file in a shared drive
- **THEN** user B SHALL NOT see it as starred

### Requirement: Trash, restore and permanent delete
Trashing a node SHALL hide it and its subtree from listings and record who trashed it and when. Restoring SHALL return it to its original parent, renaming on name conflict. Permanent delete and emptying the trash SHALL require manage access (owner of a personal drive, organizer of a shared drive). Trashed nodes SHALL be purged permanently after a configurable retention period (default 30 days).

#### Scenario: Trash and restore
- **WHEN** a user trashes a folder and later restores it
- **THEN** the folder and its subtree SHALL reappear under the original parent with unchanged IDs

#### Scenario: Restore with a name conflict
- **WHEN** a restored node's name is now taken in its original parent
- **THEN** the system SHALL restore it with a suffixed name such as "Report (1)"

#### Scenario: Permanent delete by a shared-drive member
- **WHEN** a member who is not an organizer permanently deletes a file in a shared drive
- **THEN** the system SHALL respond 403 and keep the file

#### Scenario: Retention purge
- **WHEN** a node has been in the trash longer than the retention period
- **THEN** a background job SHALL delete it permanently and decrement its blobs' reference counts
