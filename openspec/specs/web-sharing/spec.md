# web-sharing Specification

## Purpose
The web app's sharing screens: the share dialog, share-link and file-request management, Shared with me, and the public pages where an anonymous visitor opens a share link or answers a file request.

## Requirements

### Requirement: Share dialog
The web app SHALL offer a share dialog on any file or folder where the signed-in user has `manage`. It SHALL list current grants, both direct and inherited (each inherited grant with its source folder), and let the user add users, groups or organizations with a role, change roles, revoke direct grants and transfer ownership. For users without `manage`, the dialog SHALL be read-only or hidden.

#### Scenario: Add a collaborator
- **WHEN** an owner opens the share dialog on a folder, picks user U and role editor, and confirms
- **THEN** U SHALL appear in the dialog's grant list as editor without a page reload

#### Scenario: Viewer sees no sharing controls
- **WHEN** a viewer opens a file's context menu
- **THEN** the share action SHALL be absent or open a read-only list

### Requirement: Share link management
The share dialog SHALL let a user with `manage` create a link with role, expiry, password and download cap, copy the URL once after creation, see existing links with their settings and usage, and revoke them.

#### Scenario: Create and copy a link
- **WHEN** an owner creates a view link with a 7-day expiry
- **THEN** the dialog SHALL show the full URL with a copy action
- **AND** after the dialog is closed, the URL SHALL no longer be shown

### Requirement: File request management
The web app SHALL let a user with `write` on a folder create a file request with title, instructions, size and count limits, allowed types, a sign-in requirement and an expiry. It SHALL list the folder's requests with upload counts, and let the user close or delete them.

#### Scenario: Create a file request
- **WHEN** an editor fills the request form on folder A and submits
- **THEN** the request link SHALL be shown with a copy action, and the request SHALL appear in A's request list

### Requirement: Shared with me screen
The web app SHALL show a "Shared with me" screen listing the API's shared-with-me results with name, sharer, role and share date. It SHALL update live when a share is added or removed.

#### Scenario: New share appears live
- **WHEN** another user shares a file with the signed-in user while the screen is open
- **THEN** the file SHALL appear in the list without a reload

### Requirement: Public share-link page
The web app SHALL serve `/s/{token}` without sign-in. It SHALL show the linked file's preview or the linked folder's contents, ask for the password when the link has one, allow downloads when the link's role and download cap permit, and show a clear expired-or-revoked message for HTTP 410.

#### Scenario: Password-protected link
- **WHEN** a visitor opens a password-protected link
- **THEN** the page SHALL ask for the password before showing any file name or content

#### Scenario: Expired link page
- **WHEN** a visitor opens an expired link
- **THEN** the page SHALL say the link is no longer available and show no node data

### Requirement: Public file-request upload page
The web app SHALL serve `/r/{token}` showing the request's title, instructions and limits, and an upload area. Each file SHALL be sent as one upload request with visible progress; a failed upload SHALL be offered for retry and re-sent whole. The page SHALL check size and type limits before uploading. It SHALL show only the uploader's own receipts from the current session, never the folder's contents. When the request requires sign-in, the page SHALL start the sign-in flow first.

#### Scenario: Anonymous upload
- **WHEN** a visitor enters a name and drops two allowed files on an open request
- **THEN** both uploads SHALL complete with a receipt each, and no folder listing SHALL be shown

#### Scenario: Oversized file blocked client-side
- **WHEN** a visitor drops a file larger than the request's limit
- **THEN** the page SHALL reject it before upload and name the limit

### Requirement: Sharing screens follow MVVM
Each sharing screen SHALL have a view model holding its state and commands, tested with fake services and no DOM. Views SHALL contain no fetch calls and no business rules.

#### Scenario: Share dialog view model test
- **WHEN** the share dialog view model's revoke command is run against a fake service that returns HTTP 409
- **THEN** the view model SHALL expose the problem's detail as its error state and keep the grant in its list
