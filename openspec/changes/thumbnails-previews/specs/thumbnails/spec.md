## ADDED Requirements

### Requirement: Thumbnail of an image file
The system SHALL offer a thumbnail of the current version of JPEG, PNG, WebP and GIF files within the configured size and pixel limits. The format SHALL be decided from the content, not from the file's name or declared type. Files SHALL carry `hasThumbnail`, telling whether a thumbnail can be asked for.

#### Scenario: Wrong name
- **WHEN** a user asks for the thumbnail of a PNG that is named `photo.jpg`
- **THEN** it SHALL be made from the PNG content

#### Scenario: Unsupported file
- **WHEN** a user asks for the thumbnail of a ZIP archive they can read
- **THEN** `hasThumbnail` SHALL be false and the response SHALL be 404 with code `no_thumbnail`

### Requirement: Thumbnail output
A thumbnail SHALL be a JPEG whose longer side is at most 512 pixels, never enlarged, upright according to the original's orientation, and showing the first frame of an animation. It SHALL carry none of the original's embedded metadata.

#### Scenario: Photo taken sideways
- **WHEN** a user asks for the thumbnail of a 4032 × 3024 JPEG whose orientation says it is turned by 90 degrees and which holds a GPS position
- **THEN** the thumbnail SHALL be 384 × 512, upright, and SHALL contain no GPS position

### Requirement: Thumbnail of a PDF
From release 2 the system SHALL offer a thumbnail of the first page of PDF files, under the same limits and rules as images. Encrypted PDFs SHALL have none.

#### Scenario: PDF document
- **WHEN** a user asks for the thumbnail of a PDF they can read
- **THEN** it SHALL show the first page on a white background

### Requirement: Made on first request
A thumbnail SHALL be made by a background job the first time it is requested. Until it is ready the response SHALL be 202 with `Retry-After`. At most one job per content SHALL be queued at a time. Uploads SHALL NOT wait for, or queue, thumbnail work. Files stored before the feature existed SHALL get thumbnails the same way.

#### Scenario: First view
- **WHEN** two users ask for the thumbnail of a new photo at the same time
- **THEN** both SHALL receive 202 and one job SHALL be queued
- **AND** once it finishes, both SHALL receive the thumbnail

#### Scenario: Copy of a file
- **WHEN** a file with a thumbnail is copied and the copy's thumbnail is requested
- **THEN** it SHALL be served at once without another job

### Requirement: Same access as the content
A thumbnail SHALL be served only to callers who may read the file's content, with the same answers for a missing, forbidden, trashed or destroyed file. Browsers SHALL have to revalidate a stored copy on each use, and shared caches SHALL NOT store it.

#### Scenario: No access
- **WHEN** a user asks for the thumbnail of a file they cannot read
- **THEN** the system SHALL respond 404 and record the denial in the audit log

#### Scenario: Access revoked
- **WHEN** a user's access is revoked after their browser stored a thumbnail, and the browser asks again with its `ETag`
- **THEN** the system SHALL respond 404, not 304

### Requirement: Hostile files are contained
Files SHALL be decoded in isolation, without access to the network, the file system, the database, keys or other files. A decode SHALL be stopped when it exceeds its memory or time limit, and files over the size or pixel limit SHALL be refused before their pixels are decoded. A failed decode SHALL NOT affect other requests or jobs.

#### Scenario: Decompression bomb
- **WHEN** a thumbnail is requested for a 1 MB PNG that declares 30,000 × 30,000 pixels
- **THEN** it SHALL be refused without allocating those pixels, and other jobs on the worker SHALL continue

#### Scenario: Endless decode
- **WHEN** a file keeps the decoder busy past the time limit
- **THEN** the decode SHALL be stopped and recorded as a timeout

### Requirement: Failures are remembered
When a file's own content makes a thumbnail impossible, the failure SHALL be recorded and later requests SHALL answer 404 `no_thumbnail` without another decode, until a newer decoder is installed. A timeout, or a failure that is not the file's, MAY be tried again after an hour.

#### Scenario: Damaged picture
- **WHEN** the thumbnail of a damaged JPEG is requested ten times
- **THEN** it SHALL be decoded once

### Requirement: No thumbnail before the virus scan
A file waiting for its virus scan SHALL have no thumbnail and SHALL NOT be decoded.

#### Scenario: File-request upload
- **WHEN** a photo uploaded through a file request is quarantined
- **THEN** a request for its thumbnail SHALL answer 404 and no job SHALL be queued
- **AND** once the scan passes, the thumbnail SHALL be available like any other

### Requirement: Encrypted like the content
Thumbnails SHALL be encrypted before they reach blob storage, each with its own random key wrapped by the tenant's key, and SHALL be covered by key rotation. Thumbnails of content in confidential folders SHALL NOT be shared with any other content, and nothing the system returns or stores outside the database SHALL reveal that two files have the same content.

#### Scenario: Identical files
- **WHEN** a user compares the `ETag` values of the thumbnails of two files with identical content
- **THEN** they SHALL differ

### Requirement: Destroyed and deleted with the content
Destroying the key of a content or of a tenant SHALL make its thumbnails unreadable at the same moment, including one being made at that time. When a content's stored data is deleted, its thumbnails SHALL become unreadable then and be deleted by blob garbage collection.

#### Scenario: Shred while a thumbnail is being made
- **WHEN** an admin shreds a version's content, or the tenant's keys, after its thumbnail was decoded and before it was stored
- **THEN** no readable thumbnail SHALL remain, and a request SHALL answer 410 `content_destroyed`

#### Scenario: File deleted for good
- **WHEN** the last version using a content is deleted and garbage collection removes the content
- **THEN** its thumbnail SHALL be unreadable and its object SHALL be collected after the grace period

### Requirement: Thumbnails and legal holds
Thumbnails SHALL be treated as derived data. A legal hold SHALL keep the content, and a refused deletion or shred SHALL leave its thumbnails unchanged. Removing only thumbnails SHALL be allowed for held content.

#### Scenario: Purge under a hold
- **WHEN** an operator purges the thumbnails of a tenant with held files
- **THEN** the thumbnails SHALL be removed, every held version SHALL stay readable, and a later view SHALL make the thumbnail again

### Requirement: Thumbnails are not charged
Thumbnails SHALL NOT count toward a tenant's or a user's quota. Operators' physical storage figures SHALL include them.

#### Scenario: Tenant at its limit
- **WHEN** a user of a tenant at its storage limit views a photo for the first time
- **THEN** the thumbnail SHALL be made and the tenant's and the user's usage SHALL not change

### Requirement: Thumbnails through share links
A share link without a download cap SHALL give thumbnails of the files it reaches, under the link's own checks, and caches SHALL NOT store them. A link with a download cap SHALL give none.

#### Scenario: Capped link
- **WHEN** a visitor opens a link with a cap of 3 downloads and asks for a thumbnail
- **THEN** `hasThumbnail` SHALL be false and the response SHALL be 404 `no_thumbnail`

#### Scenario: Outside the link
- **WHEN** a visitor asks through a link for the thumbnail of a file outside its subtree
- **THEN** the system SHALL respond 404

#### Scenario: Password missing
- **WHEN** a visitor asks for a thumbnail through a password-protected link without the password
- **THEN** the system SHALL respond 401 with code `password_required`

### Requirement: Thumbnails stay out of other interfaces
Thumbnails SHALL NOT appear in S3 or WebDAV listings, IPFS or Arweave copies, published sites, the change feed or webhooks.

#### Scenario: List a bucket
- **WHEN** a client lists a drive over S3 after thumbnails were made
- **THEN** the listing SHALL be the same as before

### Requirement: Turn off and purge
An operator SHALL be able to turn thumbnails off, after which none is offered, made or served. An operator command SHALL delete the thumbnails of one tenant or of all, recorded in the audit log.

#### Scenario: Turned off
- **WHEN** thumbnails are turned off and a user opens a folder of photos
- **THEN** `hasThumbnail` SHALL be false for every file and no job SHALL be queued

### Requirement: Thumbnails move with the tenant
A tenant move SHALL keep the tenant's thumbnails, and the guarantees on access, shredding and deletion SHALL hold on the destination.

#### Scenario: View after a move
- **WHEN** a tenant with thumbnails was moved to another shard
- **THEN** they SHALL be served there without being made again
