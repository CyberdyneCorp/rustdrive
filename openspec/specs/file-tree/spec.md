# file-tree Specification

## Purpose
Organize content as drives, folders, files and shortcuts, and let callers create, rename, move, copy, star, trash, restore and permanently delete nodes with name, cycle and depth rules enforced.

## Requirements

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

### Requirement: Nesting depth limit
A node SHALL sit at most 14 folder levels below its drive root (configurable). Any operation that would place a node deeper SHALL be refused with 422 and a problem+json type naming the limit, through every interface (REST, S3, WebDAV, MCP, CLI, sync).

#### Scenario: Create beyond the limit
- **WHEN** a user creates a folder inside a folder that is already 14 levels below the drive root
- **THEN** the system SHALL respond 422 and create nothing

#### Scenario: Move a subtree beyond the limit
- **WHEN** a user moves a folder whose subtree is 5 levels deep into a folder 10 levels below the root
- **THEN** the system SHALL respond 422 and the subtree SHALL stay where it was

#### Scenario: Path creation beyond the limit
- **WHEN** the shared path-creation step, which path-based interfaces use from phase 4a on, is asked for a path that would create folders deeper than the limit
- **THEN** it SHALL fail with the depth-limit error and create no folder or file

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
Copying a file SHALL create a new node whose current version references the same blob, without copying bytes. Copying a folder SHALL copy its subtree. Copies into or out of a confidential folder SHALL also share the source's blob (the confidential flag applies to new uploads only), and a copied folder SHALL keep the source's confidential flag.

#### Scenario: Copy a large file
- **WHEN** a user copies a 2 GB file
- **THEN** the copy SHALL appear immediately, the blob's reference count SHALL increase by one, and no bytes SHALL be rewritten in blob storage

#### Scenario: Copy next to the source
- **WHEN** a user copies a file into its own folder without naming the copy
- **THEN** the copy SHALL get the first free suffixed name such as "Report (1).pdf"; a copy whose explicitly requested name is taken SHALL be refused with 409 `name_conflict`

### Requirement: Star
Each user SHALL be able to star and unstar nodes they can access; stars SHALL be per user.

#### Scenario: Star is private
- **WHEN** user A stars a file in a shared drive
- **THEN** user B SHALL NOT see it as starred

### Requirement: Trash, restore and permanent delete
Trashing a node SHALL hide it and its subtree from listings and record who trashed it and when. Restoring SHALL return it to its original parent, or to the drive root when that parent was deleted or is itself in the trash, renaming on name conflict. Permanent delete and emptying the trash SHALL require manage access (owner of a personal drive, organizer of a shared drive). Trashed nodes SHALL be purged permanently after a configurable retention period (default 30 days).

#### Scenario: Trash and restore
- **WHEN** a user trashes a folder and later restores it
- **THEN** the folder and its subtree SHALL reappear under the original parent with unchanged IDs

#### Scenario: Restore with a name conflict
- **WHEN** a restored node's name is now taken in its original parent
- **THEN** the system SHALL restore it with a suffixed name such as "Report (1)"

#### Scenario: Restore when the original parent is gone
- **WHEN** a user restores a file whose original parent folder was permanently deleted or is itself in the trash
- **THEN** the system SHALL restore the file to the drive root, with a suffixed name if its name is taken there

#### Scenario: Permanently delete a folder holding an item trashed on its own
- **WHEN** a user trashes a file, then permanently deletes its folder (directly, by emptying the trash, or through the retention purge)
- **THEN** the file SHALL stay in the trash, now under the drive root, and restoring it SHALL bring it back at the drive root

#### Scenario: Empty a trash holding an item trashed before its folder
- **WHEN** a user trashes a file, then its folder, then empties the trash
- **THEN** both items SHALL be deleted permanently and the trash SHALL be empty

#### Scenario: Restore an item trashed with its folder
- **WHEN** a user restores a node that was trashed as part of a folder's subtree
- **THEN** the system SHALL respond 409 with code `conflict` and restore nothing; restoring the folder brings the node back

#### Scenario: Permanent delete by a shared-drive member
- **WHEN** a member who is not an organizer permanently deletes a file in a shared drive
- **THEN** the system SHALL respond 403 and keep the file

#### Scenario: Retention purge
- **WHEN** a node has been in the trash longer than the retention period
- **THEN** a background job SHALL delete it permanently and decrement its blobs' reference counts
