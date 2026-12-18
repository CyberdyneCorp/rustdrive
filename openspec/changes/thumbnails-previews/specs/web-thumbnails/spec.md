## ADDED Requirements

### Requirement: Thumbnails load without getting in the way
The web app SHALL ask for thumbnails only for tiles that are on or near the screen, with a bounded number of requests at once. It SHALL ask again a few times while a thumbnail is being made, then keep the file-type icon. A failure SHALL show the icon and no error message.

#### Scenario: Large folder
- **WHEN** a user opens a grid of 500 photos and does not scroll
- **THEN** thumbnails SHALL be requested only for the tiles near the visible part

#### Scenario: Leave the folder
- **WHEN** a user opens another folder while thumbnails are loading
- **THEN** the pending requests SHALL stop

### Requirement: Thumbnail in the preview
For a file with a thumbnail, the preview SHALL show it while the original loads. When the original is too large to preview, the preview SHALL keep the thumbnail, say that it is a reduced picture, and offer the download.

#### Scenario: Photo over the preview limit
- **WHEN** a user previews a 40 MiB JPEG
- **THEN** the preview SHALL show the thumbnail with a note and a Download action

### Requirement: Thumbnails on the public link page
The public page of a share link SHALL show thumbnails of the files that have one, and icons otherwise.

#### Scenario: Link with a download cap
- **WHEN** a visitor opens a folder link that has a download cap
- **THEN** the page SHALL show file-type icons only

### Requirement: Accessible thumbnails
A thumbnail next to its file's name SHALL be decorative: it SHALL have no accessible name of its own and SHALL not change the tile's keyboard order or the names of its actions. In the preview its text alternative SHALL be the file's name. A tile SHALL keep its size while its thumbnail loads, and loading SHALL not be announced per tile.

#### Scenario: Screen reader in the grid
- **WHEN** a screen-reader user moves through a grid with thumbnails
- **THEN** each tile SHALL be read as it is without them
