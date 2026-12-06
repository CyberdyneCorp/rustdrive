## ADDED Requirements

### Requirement: Live drive updates from the event stream
The web app SHALL keep the drive browser, upload queue and activity feed current from the `/v1/changes/watch` SSE stream, sending the access token in an `Authorization` header. It SHALL reconnect with the last received cursor and do a full reload on `410 Gone`.

#### Scenario: Rename appears without reload
- **WHEN** a user has a folder open in the web app
- **AND** another user renames a file in that folder
- **THEN** the new name SHALL appear in the listing within 3 seconds without a page reload

#### Scenario: Expired cursor
- **WHEN** the stream reconnect returns `410 Gone`
- **THEN** the web app SHALL reload the current folder and resume from a fresh cursor

### Requirement: Webhook management screen
Settings SHALL list the user's webhook subscriptions and let users with `drive.webhooks.manage` create, edit, disable and delete them. The signing secret SHALL be shown once at creation with a copy action. Each subscription SHALL show its delivery log and a replay action from a chosen point.

#### Scenario: Create and copy secret
- **WHEN** a user creates a webhook in settings
- **THEN** the signing secret SHALL be shown once
- **AND** it SHALL NOT be shown again after the dialog closes

#### Scenario: Hidden without permission
- **WHEN** a user without `drive.webhooks.manage` opens settings
- **THEN** the webhook create action SHALL NOT be shown

### Requirement: Hooks admin screen
Admins with `drive.admin.hooks` SHALL be able to upload a component, test it against a sample file and see the verdict and outputs, create and edit bindings (trigger, filter, priority, enabled), roll back to a previous version, and view run history.

#### Scenario: Test before enabling
- **WHEN** an admin uploads a component and tests it with a sample file
- **THEN** the screen SHALL show the verdict, would-be metadata, logs, fuel used and duration

#### Scenario: Not an admin
- **WHEN** a user without `drive.admin.hooks` navigates to the hooks admin route
- **THEN** the web app SHALL show a not-authorized page and make no hook API calls

### Requirement: Upload rejection shown to the uploader
When a pre-commit hook rejects an upload, the upload queue SHALL mark that item failed and show the hook's reason.

#### Scenario: Rejected upload
- **WHEN** a user uploads a file that a pre-commit hook rejects with reason R
- **THEN** the upload queue item SHALL show failed with R
