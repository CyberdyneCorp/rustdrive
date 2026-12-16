# web-usage Specification

## Purpose
Show storage usage in the web app: a person's own usage and limits, warnings near a limit, refused uploads explained, and the administrator's view of usage and user caps.

## Requirements

### Requirement: Usage bar in the app shell
The web app SHALL show a usage bar in the app shell for every signed-in user: the caller's used bytes against their cap when one is set, and the tenant's used bytes against its limit, with distinct styling at 80 %, 95 % and 100 %. Without a limit it SHALL show used bytes only. It SHALL refresh after each finished upload or delete and at least every 60 seconds.

#### Scenario: Tenant near its limit
- **WHEN** a member signs in to a tenant using 96 % of its limit
- **THEN** the bar SHALL show the tenant's figure in the 95 % style with the used and total sizes

#### Scenario: Unlimited tenant
- **WHEN** the tenant has no limit
- **THEN** the bar SHALL show the used size without a percentage

### Requirement: Storage warning banner
At 80 % or more of the tenant limit or of the caller's cap the web app SHALL show a warning banner naming the scope and the free space, dismissible for the session; at 100 % it SHALL show a banner that cannot be dismissed and says new uploads are refused while deletes work.

#### Scenario: Warning dismissed
- **WHEN** a user at 85 % of their cap dismisses the banner
- **THEN** it SHALL stay hidden until the next sign-in or until the level rises to 95 %

#### Scenario: Over the limit
- **WHEN** the tenant is at 100 %
- **THEN** the banner SHALL be shown on every screen and offer no dismiss action

### Requirement: Quota refusals in the upload queue
When an upload is refused with `quota_exceeded`, the upload queue SHALL mark it failed with a message naming the scope (organization limit or the user's cap) and the free space, and SHALL NOT retry it automatically.

#### Scenario: Upload refused
- **WHEN** a user uploads a file the tenant has no room for
- **THEN** the queue entry SHALL read that the organization's storage is full, with the free space, and offer no automatic retry

### Requirement: Admin usage screen
The web app SHALL offer Admin → Usage to principals with `drive.admin.quotas`: the tenant's plan, plan status, last sync, limit and override (read-only), a refresh action, the daily usage of the last 30 days, and a paged table of users with used and pending bytes and caps, where a cap can be set, changed or cleared. The screen's view model SHALL be tested without a browser.

#### Scenario: Set a cap
- **WHEN** an admin enters 20 GB as user U's cap and saves
- **THEN** the table SHALL show U's new cap and the next `GET /v1/admin/usage/users` SHALL include it

#### Scenario: Member opens the screen
- **WHEN** a member without `drive.admin.quotas` navigates to `/admin/usage`
- **THEN** the app SHALL show the not-authorized state and request no admin endpoint
