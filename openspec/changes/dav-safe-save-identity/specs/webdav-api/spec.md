## MODIFIED Requirements

### Requirement: Class 1 operations
The endpoint SHALL support OPTIONS, PROPFIND (depth 0 and 1; depth infinity refused), GET, HEAD, PUT, DELETE, MKCOL, COPY, MOVE and PROPPATCH. GET SHALL support Range. PUT SHALL go through the shared upload use case: each PUT on an existing file SHALL create a new version. DELETE SHALL move nodes to trash, except that a DELETE of the backup of a safe save SHALL merge the saved file into it (requirement "Safe saves keep the file's identity"). MOVE SHALL rename or reparent the node, keeping its ID and versions.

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

## ADDED Requirements

### Requirement: Safe saves keep the file's identity
A WebDAV DELETE of a file that is the backup of a safe save SHALL merge the saved file into it instead of trashing it. It is a safe save when the event log shows, within `dav.safe_save_window_seconds` (default 30; `0` turns the merge off), that the caller renamed the file within its folder away from name `N`, and that a live file then arrived at `N` there, created, moved or renamed in by the caller. File names SHALL play no other part. REST, MCP and S3 deletes SHALL never merge.

#### Scenario: TextEdit save keeps the original
- **WHEN** a user saves `Acme/SomeFile.md` with macOS TextEdit over WebDAV (MKCOL of a temporary folder, PUTs of the new file and its AppleDouble file there, MOVE of both originals to `.sb-` backup names, MOVE of both new files to the original names, DELETE of the temporary folder, DELETE of both backups)
- **THEN** `Acme/SomeFile.md` and `Acme/._SomeFile.md` SHALL keep their original node IDs, with every earlier version and the saved content as the latest version
- **AND** grants, share links and comments on the original SHALL stay attached to it
- **AND** no backup path SHALL resolve, and the trash SHALL hold only the temporary folder

#### Scenario: Steps by another user
- **WHEN** another user renames the original, or moves the new file into place, or deletes the backup
- **THEN** the system SHALL NOT merge, and the DELETE SHALL trash the backup

#### Scenario: Window passed or turned off
- **WHEN** the backup is deleted more than `dav.safe_save_window_seconds` after the rename, or the setting is `0`
- **THEN** the system SHALL NOT merge, and the DELETE SHALL trash the backup

#### Scenario: The file under the original name did not arrive after the rename
- **WHEN** the file now named `N` got there by a restore from the trash
- **THEN** the system SHALL NOT merge

#### Scenario: Folders
- **WHEN** a folder is renamed away, a new folder is created under its old name and the renamed folder is deleted
- **THEN** the system SHALL trash the renamed folder and SHALL NOT merge

### Requirement: Safe-save merge effect and limits
The merge SHALL be one transaction: the saved file's current version SHALL become the backup's next version, sharing its stored content; the saved file SHALL be deleted permanently; the backup SHALL take the name `N` back; the DELETE SHALL answer `204`. The system SHALL record `file.deleted` for the saved file (audited, `reason: dav_safe_save`), then `version.created` and `file.renamed` for the backup. When the merge would lose or bypass anything, the DELETE SHALL trash the backup as before.

#### Scenario: Something attached to the saved file
- **WHEN** the saved file carries its own grant, share link, comment, annotation, label, metadata document, star, IPFS pin, Arweave archive, labelled or kept-forever version, or WebDAV lock
- **THEN** the system SHALL NOT merge, and the saved file SHALL keep what is attached to it

#### Scenario: Lock or missing access
- **WHEN** another user's lock covers the backup or the saved file, or the caller may not write the saved file
- **THEN** the system SHALL NOT merge

#### Scenario: Content outside a confidential folder's rules
- **WHEN** the backup is below a confidential folder and the saved file's content was stored deduplicated
- **THEN** the system SHALL NOT merge

#### Scenario: Reference counts
- **WHEN** a merge completes
- **THEN** the shared content SHALL carry one reference per version that points at it, so it is collected only once no version does
