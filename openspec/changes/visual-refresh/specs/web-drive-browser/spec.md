## ADDED Requirements

### Requirement: File list presentation
The file list SHALL show a file-type icon for each entry (folder, document, PDF, image, audio, video, archive, code, other), the name, labels as colored badges, the modified time and the size. Star, Share and Download SHALL be icon buttons on the row. The other row actions (Rename, Labels, Versions, Storage, and the rest) SHALL be items of a "More actions for <name>" menu. Every action SHALL keep its accessible name.

#### Scenario: Row actions in a menu
- **WHEN** a user opens "More actions for report.pdf" and chooses "Rename"
- **THEN** the rename dialog SHALL open for report.pdf

### Requirement: Empty and loading states
An empty folder, empty search results and an empty trash SHALL show an empty state with an icon and a one-line explanation. While a listing loads, the list SHALL show a loading indicator with an accessible name.

#### Scenario: Empty folder
- **WHEN** a user opens a folder with no entries
- **THEN** the list SHALL show "This folder is empty" with an upload hint
