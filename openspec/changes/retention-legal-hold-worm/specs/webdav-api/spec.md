## ADDED Requirements

### Requirement: Deleting preserved files
WebDAV `DELETE` on a file or folder under a legal hold or minimum retention SHALL move it to the trash as for any other. A safe save that involves a preserved file SHALL NOT delete any file for good. A WebDAV request refused because content is preserved SHALL get `403` with a generic reason and change nothing.

#### Scenario: Delete a held file in a file manager
- **WHEN** a client deletes a held file
- **THEN** the system SHALL respond `204` and the file SHALL stay in the trash with all its versions

#### Scenario: Safe save of a held file
- **WHEN** an application saves a held file by renaming the original, moving a new file in its place and deleting the original
- **THEN** the original SHALL go to the trash with all its versions and the new file SHALL keep its name
