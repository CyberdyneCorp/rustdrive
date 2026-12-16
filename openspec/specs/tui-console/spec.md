# tui-console Specification

## Purpose
The terminal console (rustdrive tui): a Termite dashboard with Home, Files, Activity, Admin and Operator sections that shows only what the caller may use, gives tenant admins every /v1/admin/* area and operators the read-only operator API, and keeps the console pure, themeable, keyboard- and mouse-driven and within its frame budget.

## Requirements

### Requirement: Console sections
The TUI SHALL organise its screens in five sections reachable from every screen with keys `1` to `5`: Home, Files, Activity, Admin and Operator. Sections with several screens SHALL show sub-tabs that `[` and `]` cycle. A section SHALL be shown when the caller can use at least one of its screens, offering only those screens. A section the caller can use nothing of SHALL be hidden, and its key SHALL show a notice saying why.

#### Scenario: Switch section
- **WHEN** a signed-in admin presses `4`
- **THEN** the Admin section SHALL open on its first sub-tab and the tab strip SHALL mark Admin as active

#### Scenario: Member without admin rights
- **WHEN** a member without any admin permission or role, signed in with the default scopes, presses `4`
- **THEN** the Admin section SHALL open on Access keys, the one Admin screen that needs only the `rustdrive:read` scope, and SHALL not offer Jobs, Keys, Groups, Audit, Egress, Hooks, Credits, IPFS or Buckets

#### Scenario: Nothing in the section is usable
- **WHEN** a caller who can use none of the Admin screens presses `4`
- **THEN** no Admin screen SHALL open and a notice SHALL say the account has no admin rights

### Requirement: Palette, help and mouse everywhere
`:` SHALL open the command palette on every screen, listing each action the caller may run with its keys. `?` SHALL open a help overlay listing the global keys and the current screen's keys, actions and needs, held or missing. Every action reachable by mouse SHALL also be reachable by keys, and `--no-mouse` SHALL turn mouse input off.

#### Scenario: Help shows a missing need
- **WHEN** a member opens help on the Files screen
- **THEN** the overlay SHALL list the screen's keys and no admin action

#### Scenario: Click a row
- **WHEN** the user clicks the third row of a table
- **THEN** the cursor SHALL move to that row as if `j` had been pressed twice from the top

### Requirement: Home dashboard
Home SHALL be the first screen after sign-in. It SHALL show:
- recently changed readable files;
- this client's transfer throughput over the last 5 minutes;
- change-feed activity per minute since start;
- alerts.

Admins SHALL also see a jobs-health and keys tile; operators an install tile. The jobs-health tile SHALL say it counts this organization's jobs and the install tile that its job counts are the install's. Each tile SHALL load and fail on its own.

#### Scenario: Member's home
- **WHEN** a member signs in
- **THEN** Home SHALL show recent files, throughput, activity and alerts, and no jobs, keys or install tile

#### Scenario: One tile fails
- **WHEN** the jobs request fails with 503 for an admin
- **THEN** the jobs tile SHALL show a warning with a retry key and the other tiles SHALL still show their data

### Requirement: Alerts from real data
Home alerts SHALL be derived only from data the TUI has loaded:
- dead jobs;
- a failed key rotation;
- a failed audit verification;
- an unready shard;
- a move with an abort requested;
- a disabled webhook.

Each alert SHALL name its source and open the related screen on `Enter`.

#### Scenario: Dead jobs alert
- **WHEN** the jobs tile reports dead jobs
- **THEN** an alert SHALL name the number of dead jobs, and `Enter` on it SHALL open Admin → Jobs filtered to dead jobs

### Requirement: Jobs administration
For callers with `drive.admin.jobs` and the `rustdrive:admin` scope, Admin → Jobs SHALL list jobs by state with a kind filter. It SHALL refresh every 5 seconds while visible and SHALL requeue a dead job after confirmation. Callers without the permission SHALL not see the screen.

#### Scenario: Requeue a dead job
- **WHEN** an admin selects a dead job, presses `R` and confirms
- **THEN** the job SHALL show as queued after the server's answer

#### Scenario: Permission withdrawn
- **WHEN** the server answers 403 to a requeue
- **THEN** the screen SHALL show the server's message, stop refreshing and re-read the caller's permissions

### Requirement: Keys administration with typed confirmation
For callers with `drive.admin.keys`, Admin → Keys SHALL show the cipher, the active KEK version and the latest rotation, and SHALL start a rotation after confirmation. A tenant shred SHALL be sent only after the user types the tenant ID shown on screen, and the typed value SHALL be sent as the confirmation. A blob shred SHALL be sent only after the user types the version ID.

#### Scenario: Mistyped confirmation
- **WHEN** an admin starts a tenant shred and types an ID that differs from the tenant's
- **THEN** no request SHALL be sent and the form SHALL say the ID does not match

#### Scenario: Paste refused
- **WHEN** the user pastes into the shred confirmation field
- **THEN** the field SHALL stay empty

### Requirement: Groups administration
For callers with `drive.admin.groups`, Admin → Groups SHALL list groups and a selected group's members. It SHALL create and delete groups and add and remove members. Server validation errors SHALL be shown inline.

#### Scenario: Add a member
- **WHEN** an admin adds subject `bob` to group `finance`
- **THEN** `bob` SHALL appear in the members table after the server's answer

### Requirement: Audit administration
For callers with `drive.admin.audit`, Admin → Audit SHALL:
- page through the audit log by sequence;
- run verification from the start or from a chosen sequence, with a busy indicator and elapsed time, then show the verdict and the first failed sequence;
- show and change anchoring;
- export the log to a local file the user names.

#### Scenario: Verification fails
- **WHEN** verification reports a first failed sequence of 42
- **THEN** the screen SHALL show the failure with sequence 42 and the server's reason, and Home's alerts SHALL include it

### Requirement: Automation and storage administration
Admin SHALL offer screens for the following, each shown only with the permission or role its endpoints require:
- the egress allowlist, edited as a staged table of hosts, with a diff to review before saving;
- webhooks with their deliveries and replay;
- hooks with runs, tests and bindings, a test's payload checked to be JSON before it is sent;
- credits, read-only;
- IPFS remote pinning;
- bucket aliases;
- the caller's access keys;
- sites.

#### Scenario: Webhook deliveries
- **WHEN** an admin opens a webhook's deliveries
- **THEN** the table SHALL list attempts newest first with status, attempt number and response code

#### Scenario: Not a tenant admin
- **WHEN** a member with `drive.webhooks.manage` but without the admin role opens Admin
- **THEN** the Webhooks screen SHALL be offered and the egress, credits, IPFS and bucket screens SHALL not

### Requirement: Secrets shown once
Secrets the server returns once SHALL be shown once, with a copy action, and never stored, logged or shown again. This covers webhook signing secrets, access-key secrets and remote-pinning tokens. Masked fields SHALL never display their stored value.

#### Scenario: Access key created
- **WHEN** a user creates an access key and closes the dialog
- **THEN** the secret SHALL not be shown anywhere in the TUI again

### Requirement: Operator screens
For callers whose `GET /v1/me` lists `drive.operator.read`, the Operator section SHALL show:
- an overview;
- a shard grid with state, weight, tenant count and readiness;
- a paged tenants table with placement and size;
- a moves timeline with each move's step in its sequence;
- usage per shard as a chart;
- the job backlog per shard.

Other callers SHALL not see the section.

#### Scenario: Online move progress
- **WHEN** an operator opens Operator → Moves while an online move is in `catching_up`
- **THEN** the move SHALL show its sequence with `catching_up` highlighted and the steps before it marked done

#### Scenario: Not an operator
- **WHEN** a tenant admin without `drive.operator.read` presses `5`
- **THEN** no operator screen SHALL open and no operator endpoint SHALL be called

### Requirement: Partial operator data
Operator screens SHALL show the shards a report could not reach as failed, with the reason, and never as zero. When an operator request fails, the screen SHALL keep the last answer marked stale with its time.

#### Scenario: Shard did not answer
- **WHEN** the usage report lists `s1` in `shardsFailed`
- **THEN** `s1`'s bar SHALL be drawn as unavailable with the reason, and the total SHALL say it excludes `s1`

### Requirement: Permissions shown in the UI
The TUI SHALL derive what it offers from `GET /v1/me`: roles, permissions, scopes and install permissions. It SHALL hide actions that need a missing permission or role. It SHALL show disabled, with the reason and how to sign in with the admin scope, actions whose only missing need is the `rustdrive:admin` scope. A 503 SHALL never hide anything.

#### Scenario: Admin without the admin scope
- **WHEN** an admin signed in without `rustdrive:admin` opens Admin → Jobs
- **THEN** the screen SHALL be shown disabled, saying it needs the `rustdrive:admin` scope and how to sign in with it

### Requirement: Live activity over SSE
The activity feed and Home SHALL receive changes from the server's event stream, resuming from the stored cursor. When the stream is refused or unreachable, they SHALL fall back to polling with backoff and SHALL retry the stream after 60 seconds. The TUI SHALL hold at most one stream.

#### Scenario: New event arrives
- **WHEN** another user uploads a file the caller can read while Home is visible
- **THEN** the activity sparkline and the feed SHALL show it within 2 seconds, without polling

#### Scenario: Stream refused
- **WHEN** the stream answers 429
- **THEN** the feed SHALL switch to polling and show a warning once

### Requirement: Polite polling
Admin and operator screens SHALL refresh only while visible, with at most one request per screen in flight. They SHALL back off up to 5 minutes on failures and wait at least the server's `Retry-After`. After a 403 a screen SHALL stop refreshing until the user retries. A manual refresh SHALL run at most once per second.

#### Scenario: Hidden screen
- **WHEN** the user leaves Admin → Jobs for Files
- **THEN** no further jobs request SHALL be sent until Jobs is visible again

#### Scenario: Rate limited
- **WHEN** an operator request answers 429 with `Retry-After: 30`
- **THEN** that screen SHALL send no request for 30 seconds

### Requirement: Themes
The TUI SHALL offer dark, light and high-contrast themes, chosen by `--theme`, a saved setting, or by default from the terminal's background hint. `Ctrl+t` SHALL cycle and save the theme. Text and accent colors SHALL meet WCAG AA contrast on each theme's background. With `NO_COLOR` set, the TUI SHALL use no color.

#### Scenario: High contrast
- **WHEN** the user starts `rustdrive tui --theme high-contrast`
- **THEN** every screen SHALL render with the high-contrast palette and show state with glyphs as well as color

### Requirement: Motion with reduced-motion setting
Section switches, gauges, new rows and toasts MAY animate for at most 200 ms each. With `--reduced-motion`, the saved setting, `RUSTDRIVE_REDUCED_MOTION`, or `TERM` set to `dumb` or `linux`, no transition SHALL run and every change SHALL appear at once.

#### Scenario: Reduced motion
- **WHEN** the TUI runs with `--reduced-motion` and the user switches section
- **THEN** the next frame SHALL show the new section fully, with no intermediate frame

### Requirement: Links and toasts
URLs shown by the TUI SHALL be terminal hyperlinks (OSC 8) unless `--no-links` is given or `TERM` is `dumb`. These include share and request links when created, site URLs, webhook targets and Arweave transactions. Successful actions SHALL show a toast that expires after 4 seconds. At most 3 toasts SHALL be visible at once.

#### Scenario: Site link
- **WHEN** the Sites screen lists a published site
- **THEN** its URL SHALL be emitted as an OSC 8 hyperlink

### Requirement: Frame budget
Rendering a frame of Home, or of a table of 500 rows, SHALL take at most 8 ms in a release build at 200×60 cells. An idle console SHALL not redraw when nothing changed. Tables SHALL hold at most 2,000 rows, dropping the oldest page beyond that and saying so.

#### Scenario: Budget test
- **WHEN** the frame-budget test renders Home and a 500-row jobs table in a release build
- **THEN** each frame SHALL take at most 8 ms

### Requirement: Console tests
Every console screen SHALL have replay tests that drive keys, mouse and clock ticks, and compare styled-frame snapshots at 80×24 and 160×48, against the fake remote. An end-to-end test SHALL open Home, Admin and Operator screens against a served node with the operator API on.

#### Scenario: Snapshot regression
- **WHEN** a change alters the operator moves timeline
- **THEN** its snapshot test SHALL fail until the snapshot is reviewed and updated

### Requirement: Usage administration
The Home dashboard SHALL show every user a tile of the tenant's used bytes against its limit and level. The Admin section SHALL offer a Usage screen to principals with `drive.admin.quotas` and the admin scope: plan, plan status, last sync, limit, override, a refresh action and a paged list of users with used and pending bytes and caps, which can be set or cleared. Without the permission it SHALL not be offered or call any admin usage endpoint.

#### Scenario: Set a cap from the console
- **WHEN** an admin selects user U on the Usage screen and sets a 20 GB cap
- **THEN** the list SHALL show U's new cap after the request succeeds

#### Scenario: Member without permission
- **WHEN** a member without `drive.admin.quotas` opens the Admin section
- **THEN** the Usage screen SHALL not be listed

#### Scenario: Home tile at the limit
- **WHEN** the tenant is at 100 % of its limit
- **THEN** the Home usage tile SHALL show the exceeded state
