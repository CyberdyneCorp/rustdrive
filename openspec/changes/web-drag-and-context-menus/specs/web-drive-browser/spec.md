## ADDED Requirements

### Requirement: Drag items into a folder
Users who can write in the drive SHALL move items by dragging them onto a folder in the list, the grid, the folder tree or the breadcrumbs. Dragging a selected item SHALL move the whole selection. A folder SHALL be highlighted only when a drop on it would move or upload something; whether the user may upload there is left to the server, as with the Upload buttons. After the move the app SHALL say what moved and offer to undo it.

#### Scenario: Drag a file into a folder
- **WHEN** a user drags `report.pdf` onto the folder `Reports`
- **THEN** the file SHALL be in `Reports`, no longer in the open folder, and the app SHALL show that it moved, with Undo

#### Scenario: Drag a selection
- **WHEN** three items are selected and the user drags one of them onto a folder
- **THEN** all three SHALL move

#### Scenario: Undo
- **WHEN** the user chooses Undo after a move
- **THEN** the items that moved SHALL be back in the folder they came from

#### Scenario: Name conflict in the target
- **WHEN** one of the dragged items has a name the target already holds
- **THEN** that item SHALL stay where it was and be listed as failed, and the others SHALL move

#### Scenario: Drop that does nothing
- **WHEN** a user drops a folder on itself, or drags selected text over the list
- **THEN** no folder SHALL be highlighted, and nothing SHALL move or upload

### Requirement: Right-click menus
A right-click on an item SHALL open a menu with the item's actions. On one of several selected items it SHALL offer the actions for the selection, and on the empty area of a folder New folder, Upload files and Upload folder. Every action of these menus SHALL also be reachable without them. Shift with a right-click, and a right-click in a text field, SHALL open the browser's own menu.

#### Scenario: Right-click a file
- **WHEN** a user right-clicks `report.pdf` and chooses Rename
- **THEN** the rename form SHALL open for `report.pdf`

#### Scenario: Right-click a selection
- **WHEN** three items are selected and the user right-clicks one of them and chooses Trash
- **THEN** all three SHALL go to the trash

#### Scenario: Right-click an item outside the selection
- **WHEN** two items are selected and the user right-clicks a third
- **THEN** the menu SHALL act on the third only, and the selection SHALL stay

#### Scenario: From the keyboard
- **WHEN** a user focuses an item's name and presses Shift+F10, then Escape
- **THEN** the menu SHALL open at that item, then close, and focus SHALL return to the name

## MODIFIED Requirements

### Requirement: Upload queue
Users SHALL upload files and folders by picker or drag-and-drop. A drop on a folder of the list, the grid, the folder tree or the breadcrumbs SHALL upload into that folder, and any other drop into the open folder. Uploads SHALL be resumable, show per-file progress, support pause, resume and cancel, and resume after a page reload.

#### Scenario: Upload a folder
- **WHEN** a user drops or picks a folder that contains files and subfolders
- **THEN** the app SHALL create the same folders under the open folder, reusing a folder of the same name that already exists there, and upload each file into its folder

#### Scenario: Drop files on a folder
- **WHEN** a user drops two files from the desktop onto the folder `Reports` in the list
- **THEN** both SHALL be uploaded into `Reports`, not into the open folder

#### Scenario: Reload during upload
- **WHEN** a user reloads the page while a large upload is in progress
- **THEN** the queue SHALL list the upload and resume it from the server's offset

### Requirement: File list presentation
The file list SHALL show a file-type icon for each entry (folder, document, PDF, image, audio, video, archive, code, other), the name, labels as colored badges, the modified time and the size. Star, Share and Download SHALL be icon buttons on the row. The other row actions (Rename, Move, Copy, Trash, Labels, Versions, Storage, and the rest) SHALL be items of a "More actions for <name>" menu. Search results SHALL leave out Move, Copy and Trash. Every action SHALL keep its accessible name.

#### Scenario: Row actions in a menu
- **WHEN** a user opens "More actions for report.pdf" and chooses "Rename"
- **THEN** the rename dialog SHALL open for report.pdf

#### Scenario: Move one item from its menu
- **WHEN** a user opens "More actions for report.pdf", chooses "Move" and picks a folder
- **THEN** report.pdf SHALL move there, and the selection SHALL stay
