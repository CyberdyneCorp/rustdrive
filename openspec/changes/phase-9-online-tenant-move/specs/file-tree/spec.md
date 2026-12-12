## MODIFIED Requirements

### Requirement: Trash, restore and permanent delete
Trashing a node SHALL hide it and its subtree from listings and record who trashed it and when. Restoring SHALL return it to its original parent, or to the drive root when that parent was deleted or is itself in the trash, renaming on name conflict. Permanent delete and emptying the trash SHALL require manage access (owner of a personal drive, organizer of a shared drive). Trashed nodes SHALL be purged permanently after a configurable retention period (default 30 days).

A permanent delete, emptying the trash and the retention purge SHALL delete at most a bounded number of nodes per transaction (500), one trashed item at a time, nodes without a child first, so that after every committed part no node is left without its parent and every blob's reference count matches the versions that use it. Each committed part SHALL be audited with its own `file.deleted` naming the deleted item and the nodes the part removed, marked partial until the part that deletes the item itself. An item whose deletion did not finish in one part SHALL stay in the trash until its last part, SHALL NOT be restorable, and SHALL be finished by the retention purge whatever its age if the deletion stops between two parts. A trashed item holding such a node, trashed with it and deleted on its own, SHALL NOT be restorable until that node's deletion has finished.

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

#### Scenario: A large folder is deleted in parts
- **WHEN** a user permanently deletes a folder of 5,000 nodes
- **THEN** the system SHALL respond 204 once every node is gone
- **AND** it SHALL have committed the deletion in parts of at most 500 nodes, each with an audited `file.deleted`, so an online move's fence got the tenant's gate between two parts

#### Scenario: Emptying the trash deletes item by item
- **WHEN** a user empties a trash holding several items
- **THEN** each item SHALL be deleted in its own transactions with an audited `file.deleted` (`reason: trash_emptied`), followed by one audited `trash.emptied` with the number of items and nodes

#### Scenario: A partly deleted item cannot be restored (denied)
- **WHEN** a deletion stops between two parts of a folder and a user then restores that folder
- **THEN** the system SHALL respond 409 with code `conflict` and restore nothing
- **AND** the folder SHALL stay in the trash until the retention purge's next run deletes the rest of it

#### Scenario: A folder cannot be restored while a node trashed with it is partly deleted (denied)
- **WHEN** a user trashes a folder, permanently deletes a large subfolder of it, the deletion stops between two parts, and the user then restores the folder
- **THEN** the system SHALL respond 409 with code `conflict` and restore nothing
- **AND** once the retention purge's next run has deleted the rest of the subfolder, restoring the folder SHALL succeed without the subfolder
