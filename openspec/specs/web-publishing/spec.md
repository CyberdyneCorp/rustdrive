# web-publishing Specification

## Purpose
The web app's decentralized-storage surface: per-file storage status, pin and archive actions with cost confirmation, the publish dialog and the published-sites list.

## Requirements

### Requirement: Storage status per file
The file details panel SHALL show the file's storage state: IPFS state and CID with a copy action, remote pin state, and Arweave state with the transaction ID. States SHALL update live from `ipfs.pinned` and `arweave.confirmed` events.

#### Scenario: Pin completes while open
- **WHEN** a user has a file's details open and its pin completes
- **THEN** the panel SHALL show `pinned` and the CID without a reload

### Requirement: Pin and archive actions with cost confirmation
Users with `drive.storage.pin_ipfs` SHALL see pin and unpin actions. Users with `drive.storage.arweave_upload` SHALL see an archive action that first shows the cost, size, mode (full or anchor-only) and permanence notice, and sends the archive request only after the user confirms.

#### Scenario: Archive confirmation
- **WHEN** a user starts an Arweave archive
- **THEN** a dialog SHALL show the cost and permanence notice
- **AND** no archive request SHALL be sent until the user confirms

#### Scenario: Actions hidden without permission
- **WHEN** a user without `drive.storage.pin_ipfs` or `drive.storage.arweave_upload` opens a file's details
- **THEN** the pin or archive actions they lack SHALL NOT be shown

### Requirement: Publish dialog
Users with `drive.site.publish` SHALL be able to publish a folder by choosing a target, slug, optional custom domain (IPFS target only) and SPA fallback. The dialog SHALL show the server's preview (file count, public URL, public-content notice, and the permanence notice for Arweave) and SHALL require the user to type the slug before confirming an Arweave publish.

#### Scenario: Confirmation required
- **WHEN** a user publishes a folder
- **THEN** the dialog SHALL show the file count and public-content notice before the publish request is sent

#### Scenario: Arweave typed confirmation
- **WHEN** the target is `arweave`
- **THEN** the confirm action SHALL stay disabled until the user types the slug

### Requirement: Published sites list
Admins and folder owners SHALL see a list of published sites with target, URL, snapshot date and publisher, with republish and unpublish actions. Unpublishing an Arweave site SHALL state that the content stays on the network.

#### Scenario: Unpublish from the list
- **WHEN** an owner unpublishes a Rustdrive site from the list
- **THEN** the site SHALL disappear from the list and its URL SHALL stop serving
