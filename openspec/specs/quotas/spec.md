# quotas Specification

## Purpose
Limit how much an organization and each of its users may store. Defines where a limit comes from (the organization's plan, an operator override, a per-user cap), what counts towards it, how uploads reserve and charge space atomically, how every interface refuses an upload past a limit, and how holders are warned before they reach it.

## Requirements

### Requirement: Plans map to storage limits
The system SHALL read a plan table from configuration that maps each plan name to a storage limit in bytes, and SHALL name one configured plan as the fallback plan. It SHALL refuse to start when plans are configured and the fallback plan is not one of them. When no plan is configured, the system SHALL enforce no storage limit and SHALL keep metering usage.

#### Scenario: Fallback plan missing
- **WHEN** the configuration defines plans `free` and `pro` and names `basic` as the fallback plan
- **THEN** the process SHALL refuse to start, naming the fallback plan setting

#### Scenario: No plans configured
- **WHEN** no plan is configured and a tenant uploads any amount
- **THEN** no upload SHALL be refused for storage reasons
- **AND** `GET /v1/usage` SHALL report the tenant's used bytes with a null limit

### Requirement: Tenant plan from the organization's entitlement
A tenant's plan SHALL be the plan of its Pyloros organization's current entitlement for the configured product key (`rustdrive` by default): active, not revoked, and not expired when last read. Only entitlements of the organization SHALL count, not those of its users. Among several, the configured plan with the largest limit SHALL apply; with none current or none configured, the fallback plan. The tenant's limit SHALL be the operator override when set, else its plan's limit.

#### Scenario: Organization holds a plan
- **WHEN** organization O holds an active `rustdrive` entitlement with plan `pro` and `pro` is configured with 1 TB
- **THEN** after the next plan sync the tenant's limit SHALL be 1 TB and `GET /v1/admin/usage` SHALL show plan `pro`

#### Scenario: Entitlement revoked
- **WHEN** O's `pro` entitlement is revoked in Pyloros
- **THEN** after the next successful plan sync the tenant SHALL be on the fallback plan
- **AND** a `quota.plan_changed` audit entry SHALL record the old and new plan

#### Scenario: Entitlement expired
- **WHEN** O's only `rustdrive` entitlement has an `expires_at` in the past at the time of a successful sync
- **THEN** the tenant SHALL be on the fallback plan

#### Scenario: A member's personal entitlement
- **WHEN** a member of O holds a personal `rustdrive` entitlement with plan `pro` and O holds none
- **THEN** the tenant SHALL stay on the fallback plan

#### Scenario: Plan missing from the table
- **WHEN** O's only current entitlement names plan `enterprise`, which is not configured
- **THEN** the tenant SHALL be on the fallback plan
- **AND** the tenant's plan status SHALL be `unknown_plan` and the operator metric of tenants with an unknown plan SHALL count it

### Requirement: Plan sync never blocks requests
No request SHALL wait on Pyloros to decide a limit: the system SHALL re-read each resident tenant's entitlements in the background, at a configurable interval (default 15 minutes) and on a refresh request. When Pyloros cannot be reached, errs or refuses the credential, the system SHALL keep the tenant's last plan and limit, record the failure and keep serving every request. A tenant never synced SHALL be on the fallback plan.

#### Scenario: Pyloros down
- **WHEN** Pyloros answers 503 to every sync for an hour while tenant T is on plan `pro`
- **THEN** T SHALL stay on `pro` with its limit unchanged
- **AND** downloads, listings and uploads within the limit SHALL succeed
- **AND** the plan-sync failure counter and staleness metric SHALL report the failures

#### Scenario: Refresh after an upgrade
- **WHEN** a tenant admin with `drive.admin.quotas` calls `POST /v1/admin/usage/refresh-plan`
- **THEN** the system SHALL respond 202 and sync that tenant's plan within a minute

#### Scenario: Refresh without permission
- **WHEN** a member without `drive.admin.quotas` calls `POST /v1/admin/usage/refresh-plan`
- **THEN** the system SHALL respond 403 and enqueue nothing

### Requirement: Operator-recorded plans
In `operator` plan-source mode the system SHALL NOT call Pyloros; a tenant's plan SHALL be the one an operator recorded with `rustdrive admin quota plan --tenant <org> --plan <name> [--expires <time>]`, resolved and enforced by the same rules as an entitlement. Recording a plan SHALL be audited.

#### Scenario: Operator records a plan
- **WHEN** plan source is `operator` and an operator runs `rustdrive admin quota plan --tenant O --plan pro`
- **THEN** the tenant SHALL be on `pro` and the change SHALL be audited with actor `operator:cli`

#### Scenario: Recorded plan expires
- **WHEN** the recorded plan's expiry passes
- **THEN** the next plan sync SHALL put the tenant on the fallback plan

### Requirement: Operator limit override
An operator SHALL be able to set or clear a tenant's limit override with `rustdrive admin quota override --tenant <org> (--bytes <n> | --clear) --reason <text>`. The override SHALL replace the plan's limit while set. Setting and clearing SHALL be audited with the reason. No REST endpoint SHALL change an override, and tenant admins SHALL NOT be able to set one.

#### Scenario: Raise a tenant's limit
- **WHEN** an operator sets a 5 TB override with a reason on a tenant whose plan allows 1 TB
- **THEN** uploads SHALL be allowed up to 5 TB
- **AND** the audit log SHALL record the override, its reason and actor `operator:cli`

#### Scenario: Tenant admin tries to override
- **WHEN** a tenant admin sends any request to change the tenant limit through the REST API
- **THEN** no endpoint SHALL accept it (404 or 405) and the limit SHALL not change

### Requirement: Per-user storage caps
A tenant admin holding `drive.admin.quotas` with the `rustdrive:admin` scope SHALL be able to set, change and clear a storage cap for any user of the tenant through `PUT` and `DELETE /v1/admin/usage/users/{subject}/cap`, and list users with their usage and caps through `GET /v1/admin/usage/users`. A cap SHALL apply in addition to the tenant limit. Setting a cap below the user's current usage SHALL be allowed. Every cap change SHALL be audited.

#### Scenario: Cap a user
- **WHEN** an admin with `drive.admin.quotas` sets a 10 GB cap for user U
- **THEN** U's uploads that would take U's usage above 10 GB SHALL be refused while other users are unaffected
- **AND** a `quota.cap_set` audit entry SHALL record the admin, U and the cap

#### Scenario: Cap without permission
- **WHEN** a member without `drive.admin.quotas` sets a cap for user U
- **THEN** the system SHALL respond 403 and change nothing

#### Scenario: Cap without the admin scope
- **WHEN** an admin whose token lacks `rustdrive:admin` lists users' usage
- **THEN** the system SHALL respond 403 with `insufficient_scope`

#### Scenario: Cap for a stranger
- **WHEN** an admin sets a cap for a subject that is not a user of the tenant
- **THEN** the system SHALL respond 422 `invalid_subject` and store nothing

### Requirement: Byte-adding operations are checked
An operation that adds logical bytes SHALL be refused with `quota_exceeded`, changing nothing, when the tenant's used plus reserved plus added bytes would exceed its limit, or the acting user's would exceed their cap: a simple upload, a resumable upload's creation (by its declared length), a new version, a copy (the current versions copied), a version restore and a file-request upload.

#### Scenario: Upload past the tenant limit
- **WHEN** a tenant with a 100 GB limit has 99.5 GB stored and a user uploads a 1 GB file
- **THEN** the system SHALL respond 507 with `code` `quota_exceeded`, `scope` `tenant`, the limit, the used bytes and the required bytes
- **AND** no node, version or `file.created` event SHALL be created

#### Scenario: Resumable upload refused at creation
- **WHEN** a client creates a tus upload whose `Upload-Length` exceeds the free bytes
- **THEN** `POST /v1/uploads` SHALL respond 507 and create no upload

#### Scenario: Copy past the limit
- **WHEN** a user copies a folder whose files' current versions total more than the free bytes
- **THEN** the system SHALL respond 507 and create no copy

#### Scenario: Restore past the limit
- **WHEN** restoring a 2 GB version would exceed the tenant limit
- **THEN** the system SHALL respond 507 and the file SHALL keep its current version

### Requirement: Operations without new bytes are never refused
Operations that add no logical bytes SHALL never be refused for storage reasons, whatever the usage: downloads, listings, deletes, permanent deletes, emptying the trash, moves, renames, sharing and links, trash restores, metadata writes and the WebDAV safe-save merge.

#### Scenario: Deleting at the limit
- **WHEN** a tenant is over its limit and a user deletes files, empties the trash, moves, renames or shares files
- **THEN** each request SHALL succeed

#### Scenario: Restore from trash at the limit
- **WHEN** a tenant is at its limit and a user restores a trashed folder
- **THEN** the restore SHALL succeed, since trashed versions are already counted

### Requirement: Reservations and no overshoot under concurrency
A resumable upload, including the internal sessions of large protocol uploads and S3 multipart completion, SHALL reserve its declared length at creation until it commits, is terminated or expires. A reserved upload's commit SHALL NOT be refused for storage reasons, even under a lowered limit. Concurrent operations SHALL never together take stored plus reserved bytes above the tenant limit or a user's cap.

#### Scenario: Two uploads race for the last bytes
- **WHEN** a tenant has 10 GB free and two users each start a 6 GB upload at the same moment
- **THEN** exactly one SHALL be accepted and the other SHALL be refused with 507
- **AND** the tenant's stored plus reserved bytes SHALL never exceed its limit

#### Scenario: Expired upload frees its reservation
- **WHEN** a 4 GB resumable upload expires unfinished
- **THEN** its 4 GB SHALL be released and become available to other uploads

#### Scenario: Reserved upload completes after a downgrade
- **WHEN** a 3 GB upload was created within the limit and the tenant is downgraded before its last chunk
- **THEN** the upload SHALL commit
- **AND** later uploads SHALL be refused while the tenant is over its new limit

### Requirement: Storage warnings as events
The system SHALL keep a level (below 80 %, 80 %, 95 %, 100 %) of committed bytes against the limit for the tenant and each capped user. A rise SHALL write `quota.warning` (80, 95) or `quota.exceeded` (100) in the transaction that caused it; falling below 80 % by the hysteresis margin (default 2 points) SHALL write `quota.cleared`. A level SHALL rise again only after falling that margin below its threshold. Plan, override and cap changes SHALL re-evaluate it.

#### Scenario: Crossing 80 percent
- **WHEN** a commit takes a tenant from 79 % to 81 % of its limit
- **THEN** one `quota.warning` event SHALL be written in the commit's transaction
- **AND** it SHALL carry `scope` `tenant`, `level` 80, `previousLevel` 0, the used bytes and the limit

#### Scenario: Hovering at the threshold
- **WHEN** usage moves between 79.5 % and 80.5 % several times with a 2-point hysteresis
- **THEN** only the first crossing SHALL write `quota.warning`

#### Scenario: Downgrade puts the tenant over
- **WHEN** a plan sync lowers a tenant's limit below its used bytes
- **THEN** a `quota.exceeded` event SHALL be written by the sync

#### Scenario: Usage drops back
- **WHEN** an admin empties the trash and the tenant falls from 96 % to 60 %
- **THEN** a `quota.cleared` event SHALL be written

### Requirement: Quota events reach admins and the affected user only
Quota level events SHALL be visible, in the change feed, the event stream and webhooks, only to principals of the tenant holding `drive.admin.quotas` and, for a user-scope event, to the user it names. They SHALL carry no file names or content.

#### Scenario: Admin webhook receives a warning
- **WHEN** a tenant admin with `drive.admin.quotas` has a webhook subscribed to `quota.warning` with no drive or folder filter and the tenant crosses 95 %
- **THEN** the subscription SHALL receive a signed delivery of the event

#### Scenario: Member does not see tenant warnings
- **WHEN** a member without `drive.admin.quotas` reads the change feed after the tenant crossed 80 %
- **THEN** the feed SHALL NOT contain the `quota.warning` event

#### Scenario: User sees their own cap warning
- **WHEN** user U, without `drive.admin.quotas`, crosses 95 % of their cap
- **THEN** U's change feed SHALL contain the user-scope `quota.warning` naming U
- **AND** another member's feed SHALL NOT

### Requirement: Usage endpoint
`GET /v1/usage`, requiring `rustdrive:read`, SHALL answer the tenant's used and pending bytes, limit, level and plan, the caller's used and pending bytes, cap and level, and whether limits are enforced, and nothing about other users or the deduplicated size. `GET /v1/admin/usage` SHALL add plan status, entitlement expiry, last sync and its error, the override and the last reconcile, for `drive.admin.quotas` with the admin scope.

#### Scenario: Member reads usage
- **WHEN** a member calls `GET /v1/usage`
- **THEN** the response SHALL hold the tenant's and the member's own figures and no other user's

#### Scenario: Without a token
- **WHEN** a request to `GET /v1/usage` carries no valid token
- **THEN** the system SHALL respond 401

#### Scenario: Admin detail without permission
- **WHEN** a member without `drive.admin.quotas` calls `GET /v1/admin/usage`
- **THEN** the system SHALL respond 403
