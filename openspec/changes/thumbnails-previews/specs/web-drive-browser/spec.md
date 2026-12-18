## MODIFIED Requirements

### Requirement: File list presentation
The file list SHALL show a file-type icon for each entry (folder, document, PDF, image, audio, video, archive, code, other), the name, labels as colored badges, the modified time and the size. In the grid, a file that has a thumbnail SHALL show it in place of the icon once it has loaded; the list SHALL keep the icons. Star, Share and Download SHALL be icon buttons on the row. The other row actions (Rename, Labels, Versions, Storage, and the rest) SHALL be items of a "More actions for <name>" menu. Every action SHALL keep its accessible name.

#### Scenario: Row actions in a menu
- **WHEN** a user opens "More actions for report.pdf" and chooses "Rename"
- **THEN** the rename dialog SHALL open for report.pdf

#### Scenario: Photo in the grid
- **WHEN** a user opens the grid of a folder with a photo and a ZIP archive
- **THEN** the photo's tile SHALL show its thumbnail and the archive's tile its icon
