# web-drive-browser Specification

## Purpose
Let users browse drives, manage files and folders, upload with a resumable queue, and view and restore versions in the web app.

## Requirements

### Requirement: Drive browser
The web app SHALL show the user's drives, a folder tree, breadcrumbs, and the current folder's contents as a list or grid, with sorting and pagination.

#### Scenario: Open a folder
- **WHEN** a user clicks a folder
- **THEN** the app SHALL show its contents and update the breadcrumbs and URL

#### Scenario: Folder the user cannot access
- **WHEN** a user opens a link to a folder they cannot access
- **THEN** the app SHALL show a not-found page

### Requirement: File operations
The browser SHALL let users create folders, rename, move, copy, star, trash and restore items, including multi-select move, copy and trash, and SHALL show the trash with restore and (for drive managers) permanent delete.

#### Scenario: Multi-select move
- **WHEN** a user selects three files and moves them to another folder
- **THEN** all three SHALL appear in the target folder and disappear from the source

#### Scenario: Name conflict
- **WHEN** a rename hits an existing name
- **THEN** the app SHALL show the conflict and keep the old name

### Requirement: Upload queue
Users SHALL upload files and folders by picker or drag-and-drop. Uploads SHALL be resumable, show per-file progress, support pause, resume and cancel, and resume after a page reload.

#### Scenario: Upload a folder
- **WHEN** a user drops or picks a folder that contains files and subfolders
- **THEN** the app SHALL create the same folders under the open folder, reusing a folder of the same name that already exists there, and upload each file into its folder

#### Scenario: Reload during upload
- **WHEN** a user reloads the page while a large upload is in progress
- **THEN** the queue SHALL list the upload and resume it from the server's offset

### Requirement: Download
Users SHALL download files through the streamed content endpoint.

#### Scenario: Download a file
- **WHEN** a user chooses Download on a file
- **THEN** the browser SHALL save the file with its name and original bytes

### Requirement: Version history
Users SHALL view a file's versions, download any version, label it, mark it keep-forever and restore it.

#### Scenario: Restore from the history panel
- **WHEN** a user restores an older version
- **THEN** the history SHALL show a new current version and the list view SHALL show the updated size

### Requirement: Refresh from the change feed
The browser SHALL poll the change feed and update open folders when other sessions change them. Live push over SSE arrives in phase 5.

#### Scenario: Change in another tab
- **WHEN** a file is renamed in another session
- **THEN** the open folder SHALL show the new name within the polling interval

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
