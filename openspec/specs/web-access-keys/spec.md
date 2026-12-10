# web-access-keys Specification

## Purpose
The web settings screen where users create and revoke access keys and app passwords, shown once and never kept in browser storage.

## Requirements

### Requirement: Access keys settings screen
The web app SHALL provide a Settings → Access keys screen. It SHALL list the signed-in user's S3 access keys and WebDAV app passwords with label, kind, scope (read-only, root folder), created time, expiry and last-used time. It SHALL never show stored secrets.

#### Scenario: List credentials
- **WHEN** a member opens Settings → Access keys
- **THEN** the screen SHALL list each of their credentials with kind, label, scope, expiry and last-used time

#### Scenario: Guest sees no create action
- **WHEN** a user with the `rustdrive:guest` role opens the screen
- **THEN** the create actions SHALL be hidden
- **AND** a direct create attempt SHALL show the API's `403` error

### Requirement: Create a credential
The screen SHALL let the user create an S3 key or a WebDAV app password, with a label, an optional read-only flag, an optional root folder picked from the drive tree, and an optional expiry. After creation it SHALL show the secret once, with a copy action and a warning that it won't be shown again. For S3 it SHALL show the endpoint URL; for WebDAV, the mount URL.

#### Scenario: Secret shown once
- **WHEN** the user creates an app password and closes the dialog
- **THEN** the password SHALL no longer be retrievable anywhere in the app

#### Scenario: Folder picker limited to readable folders
- **WHEN** the user opens the root-folder picker
- **THEN** it SHALL offer only folders the user can read

### Requirement: Revoke a credential
The screen SHALL let the user revoke a credential after a confirmation. The credential SHALL disappear from the list once the API confirms.

#### Scenario: Revoke
- **WHEN** the user confirms revoking a key
- **THEN** the key SHALL be removed from the list
- **AND** a subsequent S3 request with that key SHALL fail

### Requirement: Secrets stay out of storage
The web app SHALL NOT write a created secret to localStorage, sessionStorage, IndexedDB, URLs or logs.

#### Scenario: No persistence of secrets
- **WHEN** the Playwright test creates a key and inspects browser storage
- **THEN** the secret SHALL NOT appear in any browser storage
