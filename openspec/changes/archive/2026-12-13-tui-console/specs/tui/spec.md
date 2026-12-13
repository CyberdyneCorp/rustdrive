## MODIFIED Requirements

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

### Requirement: Activity feed
The UI SHALL show an activity feed of change-feed events for nodes the user can read, including `file_request.upload_received` notifications. It SHALL persist its cursor and resume after a restart. It SHALL receive events from the server's event stream, and fall back to polling with backoff while the stream is unavailable.

#### Scenario: New upload notification
- **WHEN** someone uploads to a file request owned by the user
- **THEN** a notification SHALL appear in the activity feed within 2 seconds while the stream is connected

#### Scenario: Stream unavailable
- **WHEN** the event stream cannot be opened
- **THEN** the feed SHALL poll the change feed and still show the notification within the polling interval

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

## REMOVED Requirements

### Requirement: Feature flag and Termite pinning
**Reason**: The `tui` cargo feature kept Termite out of default builds (phase 4c C11). Since visual-refresh V5, every `rustdrive` build links Termite through the CLI, so the feature only hid the subcommand.
**Migration**: Build `rustdrive` without `--features tui`; the flag no longer exists. Termite pinning moves to "Termite pinning and the TUI in every build".

## ADDED Requirements

### Requirement: Termite pinning and the TUI in every build
Every `rustdrive` build SHALL include the `tui` subcommand, with no cargo feature. Termite SHALL be a git dependency pinned to a tag and commit. The repository SHALL record its license (`MIT OR Apache-2.0`), upstream repository, tag and commit. The server crates and the API client crate SHALL never depend on Termite or on the TUI crate.

#### Scenario: Default release build
- **WHEN** CI runs a release build of `rustdrive` with default features
- **THEN** `rustdrive --help` SHALL list the `tui` subcommand

#### Scenario: Server crates stay free of Termite
- **WHEN** CI resolves the dependency tree of the domain, application, adapter, interface and client crates
- **THEN** no Termite package SHALL appear
