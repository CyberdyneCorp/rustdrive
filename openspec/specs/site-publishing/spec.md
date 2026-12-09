# site-publishing Specification

## Purpose
Publishing a folder as an immutable website snapshot, with permission and explicit plaintext confirmation, to the Rustdrive sites domain, IPFS or Arweave; unpublishing; and auditing of every publish.

## Requirements

### Requirement: Publish requires permission and explicit confirmation
`POST /v1/folders/{id}/site` SHALL require the `drive.site.publish` permission and manage access on the folder. A request without a confirmation token SHALL publish nothing. It SHALL return a preview: the number of files, total size, target, the public URL, a statement that the content becomes public in plaintext (and permanent on Arweave), and a single-use confirmation token valid for 10 minutes.

#### Scenario: Preview before publish
- **WHEN** an authorized user requests a publish without a confirmation token
- **THEN** the response SHALL list the file count, target and public-content notice and contain a confirmation token
- **AND** no snapshot SHALL be created and nothing SHALL be served

#### Scenario: Missing permission
- **WHEN** a user without `drive.site.publish`, or without manage access to the folder, requests a publish
- **THEN** the system SHALL respond `403`

#### Scenario: Arweave permanence notice
- **WHEN** the preview target is `arweave`
- **THEN** the notice SHALL state that the published content cannot be removed

### Requirement: Immutable snapshots
A confirmed publish SHALL freeze an immutable snapshot of the folder's current versions. Later edits to the folder SHALL NOT change the published site until it is published again, which SHALL create a new snapshot. A `site.published` event SHALL be written for each snapshot.

#### Scenario: Edit after publish
- **WHEN** a site is published and a file in the folder is edited afterwards
- **THEN** the site SHALL keep serving the previous version of that file

#### Scenario: Republish
- **WHEN** the owner publishes again with a new confirmation
- **THEN** a new snapshot SHALL be served and a new `site.published` event SHALL be written

### Requirement: Rustdrive target on a separate domain
For target `rustdrive`, the `sites` role SHALL serve the snapshot at `https://<slug>.<sites-domain>`, where the sites domain is a different registrable domain from the app. Responses SHALL set no cookies, send a strict Content-Security-Policy, and return `404` for directories without an index unless listings are enabled for the site. Slugs SHALL be unique per installation. An optional SPA fallback SHALL serve the index for unknown paths.

#### Scenario: Site served without app cookies
- **WHEN** a browser that is signed in to the app requests a published site
- **THEN** the request SHALL NOT carry app cookies, because the domains differ
- **AND** the response SHALL include the configured Content-Security-Policy and no `Set-Cookie`

#### Scenario: Slug already taken
- **WHEN** a user publishes with a slug that another site uses
- **THEN** the system SHALL respond `409`

#### Scenario: Directory listing disabled
- **WHEN** a visitor requests a directory without an index file on a site with listings disabled
- **THEN** the response SHALL be `404`

### Requirement: IPFS target
For target `ipfs`, the system SHALL build a plaintext UnixFS DAG of the snapshot, pin it, point a per-site IPNS key at the root CID and keep republishing that record while the site is published. When a custom domain is set, it SHALL return the DNSLink TXT record to create. Custom domains SHALL be accepted only for this target.

#### Scenario: Published to IPFS
- **WHEN** a confirmed publish to `ipfs` completes
- **THEN** the site record SHALL hold the root CID and IPNS name, and the IPNS name SHALL resolve to that CID

### Requirement: Arweave target
For target `arweave`, the system SHALL upload each file of the snapshot in plaintext with a path manifest that sets the index and the optional fallback, and charge tenant credits. An optional ArNS name SHALL be recorded and shown for the tenant to point at the manifest; the system SHALL NOT register ArNS names itself.

#### Scenario: Published to Arweave
- **WHEN** a confirmed publish to `arweave` is confirmed on the network
- **THEN** the site record SHALL hold the manifest transaction ID, and fetching `<manifest>/index.html` SHALL return the folder's index file

### Requirement: Unpublish
`DELETE /v1/folders/{id}/site` SHALL stop the Rustdrive target from serving the site, and for the IPFS target SHALL point the IPNS name at an empty directory, unpin the site and stop republishing, stating that the old record may resolve until it expires. For Arweave sites it SHALL remove only Rustdrive's record and SHALL report that the content stays on the network.

#### Scenario: Unpublish a Rustdrive site
- **WHEN** the owner unpublishes a `rustdrive` site
- **THEN** requests to its URL SHALL return `404` within 60 seconds

#### Scenario: Unpublish an Arweave site
- **WHEN** the owner unpublishes an `arweave` site
- **THEN** the response SHALL state that the content remains permanently available on Arweave

### Requirement: Publishing is audited
Every preview confirmation, publish, republish and unpublish SHALL write an audit entry with the actor, folder, target, snapshot, file count and public URL.

#### Scenario: Audit on publish
- **WHEN** a site is published
- **THEN** the audit log SHALL contain an entry with the actor, folder, target and file count
