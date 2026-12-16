# tui Specification

## Purpose
The `rustdrive tui` terminal client, built on Termite: browsing, transfers, content, sharing, search, the activity feed and admin screens over the same API session as the CLI, with keyboard-only navigation and replay-snapshot tests.

## Requirements

### Requirement: Launch and authentication
`rustdrive tui` SHALL start the terminal UI using the tokens stored by `rustdrive login`. If no valid token exists, it SHALL offer the device-flow login inside the UI, with or without the `rustdrive:admin` scope. After sign-in it SHALL open the Home dashboard, or the browser with `--start files`. The UI SHALL never show tokens.

#### Scenario: Start with stored login
- **WHEN** a logged-in user runs `rustdrive tui`
- **THEN** the Home dashboard SHALL open

#### Scenario: Start in files
- **WHEN** a logged-in user runs `rustdrive tui --start files`
- **THEN** the browser screen SHALL open on the user's personal drive

#### Scenario: Start without login
- **WHEN** a user with no stored token runs `rustdrive tui`
- **THEN** the UI SHALL show a login screen with the verification URL and user code

#### Scenario: Sign in for administration
- **WHEN** a user on the login screen chooses the admin sign-in
- **THEN** the device flow SHALL ask for the `rustdrive:admin` scope in addition to the default scopes

### Requirement: Two-pane browser
The browser SHALL show a local directory and a remote folder side by side. It SHALL support vim keys (`h j k l`, `gg`, `G`), Tab to switch panes, and Enter to open folders. Remote listings SHALL show only nodes the user can read, with name, size and modified time, and a shared marker once the server's listing reports sharing (design D-4c.7 C13). A selection key SHALL mark rows so that one copy key copies every marked file.

#### Scenario: Navigate with vim keys
- **WHEN** the user presses `j` twice and `l` on a folder in the remote pane
- **THEN** the cursor SHALL move down two rows and the pane SHALL open that folder

#### Scenario: Unreadable nodes are absent
- **WHEN** a remote folder contains a file the user cannot read
- **THEN** that file SHALL NOT be listed

### Requirement: Transfer queue
Copying between panes SHALL add uploads or downloads to a queue screen. The queue SHALL show per-item and total progress and SHALL support pause, resume and cancel. Uploads SHALL be resumable: an interrupted upload SHALL resume from the server offset when the TUI is restarted. A download SHALL read the file version it was queued for and SHALL NOT replace an existing local file.

#### Scenario: Queue an upload
- **WHEN** the user selects three local files and presses the copy key
- **THEN** three uploads SHALL appear in the queue with progress, and the remote pane SHALL show the files when they finish

#### Scenario: Resume after restart
- **WHEN** the TUI is closed during an upload and started again
- **THEN** the queue SHALL show the upload as paused, and resuming SHALL continue from the server offset

#### Scenario: Cancel a paused upload after a restart
- **WHEN** the TUI is restarted with an unfinished upload and the user cancels it
- **THEN** the server's upload and its resume-cache entry SHALL be discarded

#### Scenario: Download onto an existing local file
- **WHEN** the user copies a remote file into a local folder that already has a file of that name
- **THEN** no download SHALL be queued and the local file SHALL be unchanged

#### Scenario: Write denied
- **WHEN** the user copies into a remote folder they can only read
- **THEN** the queue item SHALL fail with the server's permission error and nothing SHALL be uploaded

### Requirement: Preview
Pressing `p` on a remote file SHALL open a preview showing text or rendered Markdown (within a size limit), the file's metadata namespaces as formatted JSON, and its annotations. PNG and JPEG files up to 8 MiB SHALL be shown inline as images, or as cell art where the terminal lacks an image protocol. Other binary files SHALL show metadata and annotations only, without downloading their content.

#### Scenario: Markdown preview
- **WHEN** the user previews a Markdown file
- **THEN** the preview SHALL render headings, lists and code blocks

#### Scenario: Image preview in a terminal without graphics
- **WHEN** the user previews a PNG under tmux
- **THEN** the image SHALL be drawn with half-block cells and its name as alternative text

#### Scenario: Large binary
- **WHEN** the user previews a 20 MiB PNG or a ZIP archive
- **THEN** the preview SHALL show metadata and annotations only and download no content

### Requirement: Sharing forms
The UI SHALL provide modal forms to add or remove user, group and org permissions, create or revoke share links (role, expiry, password, download cap), and create or close file requests. Each form SHALL show the server's validation errors inline.

#### Scenario: Create a share link
- **WHEN** the user submits the link form with role `view` and expiry 7 days
- **THEN** the modal SHALL show the link URL with a copy action

#### Scenario: Sharing denied
- **WHEN** a user without share rights submits the share form
- **THEN** the form SHALL show the permission error and no permission SHALL be added

### Requirement: Search and command palette
`/` SHALL open a search prompt that queries the server and shows readable results in a table. `:` SHALL open a command palette listing every action with its key binding.

#### Scenario: Command palette
- **WHEN** the user types `:` then `share`
- **THEN** the palette SHALL list the share actions and Enter SHALL open the share form for the selected node

### Requirement: Activity feed
The UI SHALL show an activity feed of change-feed events for nodes the user can read, including `file_request.upload_received` notifications. It SHALL persist its cursor and resume after a restart. It SHALL receive events from the server's event stream, and fall back to polling with backoff while the stream is unavailable.

#### Scenario: New upload notification
- **WHEN** someone uploads to a file request owned by the user
- **THEN** a notification SHALL appear in the activity feed within 2 seconds while the stream is connected

#### Scenario: Stream unavailable
- **WHEN** the event stream cannot be opened
- **THEN** the feed SHALL poll the change feed and still show the notification within the polling interval

### Requirement: Admin audit verify
For users with `drive.admin.audit`, the UI SHALL offer an audit-verify action that runs server-side verification and shows the result in a modal, naming the first bad sequence number on failure. Other users SHALL not see the action.

#### Scenario: Non-admin
- **WHEN** a member without `drive.admin.audit` opens the command palette
- **THEN** the audit-verify action SHALL NOT be listed

### Requirement: Deterministic UI tests
Every screen SHALL have replay tests that drive key input and compare styled-frame snapshots, run in CI without a real terminal.

#### Scenario: Snapshot regression
- **WHEN** a change alters the browser screen's rendering
- **THEN** the snapshot test SHALL fail until the snapshot is reviewed and updated

### Requirement: Termite pinning and the TUI in every build
Every `rustdrive` build SHALL include the `tui` subcommand, with no cargo feature. Termite SHALL be a git dependency pinned to a tag and commit. The repository SHALL record its license (`MIT OR Apache-2.0`), upstream repository, tag and commit. The server crates and the API client crate SHALL never depend on Termite or on the TUI crate.

#### Scenario: Default release build
- **WHEN** CI runs a release build of `rustdrive` with default features
- **THEN** `rustdrive --help` SHALL list the `tui` subcommand

#### Scenario: Server crates stay free of Termite
- **WHEN** CI resolves the dependency tree of the domain, application, adapter, interface and client crates
- **THEN** no Termite package SHALL appear

### Requirement: Storage usage and quota refusals
The browser screen's status line SHALL show the caller's used bytes against their tighter limit (their cap or the tenant limit), refreshed after transfers. A transfer refused with `quota_exceeded` SHALL be marked failed in the transfer queue with the scope and the free space, and SHALL NOT be retried automatically.

#### Scenario: Upload refused in the queue
- **WHEN** a user uploads a file into a tenant without room
- **THEN** the transfer SHALL show as failed with "quota exceeded" and the scope, and no retry SHALL start

#### Scenario: Status line
- **WHEN** a user with no cap browses a tenant using 30 GB of 100 GB
- **THEN** the status line SHALL show 30 GB of 100 GB
