# Terminal UI (`rustdrive tui`)

`rustdrive tui` is an interactive terminal client built on [Termite](https://github.com/vanedaltro/termite) (decision D10). It lives in `crates/tui` and talks to the server only through the REST API, like the CLI. The plain CLI never depends on Termite.

## Building and running

Every `rustdrive` build has the `tui` subcommand (the `tui` cargo feature is gone, task B.10): the CLI already links Termite for its styled output, so the full-screen client adds little.

```sh
cargo build --release -p rustdrive
target/release/rustdrive --server https://drive.example.com tui
target/release/rustdrive tui --demo
```

Options: `--start home|files` (the first section), `--theme auto|dark|light|high-contrast`, `--reduced-motion`, `--no-mouse`, `--no-links`, `--images off|cells|auto` and `--admin` (sign in asking for the `rustdrive:admin` scope when there is no stored session or its token lacks the scope).

Like every client command, the TUI takes the server from `--server` (or `RUSTDRIVE_SERVER`) and the organization from `--org` (or `RUSTDRIVE_ORG`, sent as `X-Rustdrive-Tenant` when the token names several); without a server it exits with an explanation before touching the terminal. `rustdrive tui --demo` opens it on a built-in sample drive served by the in-memory fake remote. It reads no server configuration (`--config`, `RUSTDRIVE_DATABASE__*` and the like).

## Signing in

The TUI uses the session `rustdrive login` stores (the OS keychain, or `~/.config/rustdrive/tokens.json`), refreshing and rotating its tokens there, so the CLI and the TUI share one sign-in. With a stored session it opens the Home section (the browser on the personal drive with `rustdrive tui --start files`) and asks `GET /v1/me` for the caller's permissions, which decide the actions offered (C8). Without one it opens the sign-in page and starts the OAuth device flow at once (`Shift+L` there, or `rustdrive tui --admin`, which also replaces a stored session whose token lacks the scope, starts it asking for the `rustdrive:admin` scope as well, like `rustdrive login --admin`; `rustdrive whoami` prints the scopes a session was issued): the page shows the verification URL and user code (and the URL with the code filled in, when the issuer offers it) until the code is approved in a browser, then saves the session where `rustdrive login` would and opens the same section. `Enter` asks for a fresh code, or tries again after a failure. A session that ends while the TUI runs (a 401) returns to the sign-in page. No screen ever shows a token or the device code.

## Browser and transfers

The browser has two panes: a local directory (the current directory at start) on the left and a folder of the personal drive on the right, each with name, size and modification date; `*` marks a shared node (the listing does not report sharing yet, so the marker stays off for server listings; design D-4c.7 C13). The remote pane shows what the server lists, which is only what the caller can read. `j`/`k`, `g g`/`G`, `l`/`Enter` and `h`/`Backspace` act on the focused pane, whose cursor is `>` (the other pane's is `-`); `Tab` switches panes; `r` lists the pane again (and asks `GET /v1/me` again, so permissions a failed first lookup missed arrive without a restart).

`Space` (or `v`) marks or unmarks the row under the cursor (`+`) and moves down. `c` copies the marked files of the focused pane, or the file under the cursor when none is marked, to the other pane's open folder: uploads from the local pane, downloads from the remote pane; folders are skipped and the marks clear. A download onto a name the local folder already has is refused. Transfers go to the queue, the Files section's Transfers sub-tab (`2` then `]`, or `:transfers` in the palette), which runs them one at a time, one chunk per request, and shows each item's direction, progress bar, percentage, size and state (queued, running, paused, failed with the server's error, done, cancelled) above the total progress. `Space` pauses or resumes the selected item and `x` cancels it, discarding the server's upload (found through the resume cache when the item came from a restart or failed) or the partial download. Cancelling while a chunk runs waits for that chunk before discarding; if that chunk finished the transfer, the item is done instead. A finished transfer refreshes the pane showing its destination.

Below the panes a status line shows your stored bytes against the limit that binds you first: your cap, or the organization's limit (`Storage: 30.0 GiB of 100.0 GiB (30 %)`), from `GET /v1/usage`. Without either it shows your used bytes only. It says when the limit is nearly full (from 80 %) or full, and is read again after each finished upload, a refresh and a change in the open folder; a failed read keeps the last figures. An upload the limit has no room for is refused when it starts: the item fails with `quota exceeded (tenant)` or `(your cap)` and the free space, and is not retried. Free some space ([storage quotas](quotas.md)), then `Space` tries it again.

- **Uploads** are tus uploads in the server's chunk multiple. They resume through the resume cache `rustdrive cp` uses (`~/.cache/rustdrive/uploads.json`, keyed by the file's path, size, modification time, SHA-256 and destination): starting or resuming an upload asks the server's offset and continues from there. When the CLI and the TUI race on one upload, the loser's chunk fails with 409 `offset_mismatch`, and resuming the failed item asks the offset again.
- **Downloads** read the version the listing showed (pinned by its version ID, so a new version written meanwhile, even across a restart, never mixes in) with ranged requests into `<name>.<version>.rdpart` beside the destination, and move it into place once complete; resuming continues from the partial file's length. Only a partial file named after that version is resumed, so no other file is ever taken for one. A download never replaces a local file: an existing destination fails the item, and the partial file is kept.
- **Restarts**: the unfinished transfers are saved in `~/.cache/rustdrive/tui-queue.json` (per server, mode 0600) whenever the set changes, one save at a time so an older set never replaces a newer one. A restarted TUI lists them as paused; resuming an upload continues from the server's offset.

## Architecture

Elm-style (decision D-4c.1), so screens are plain Rust that tests can drive without a terminal:

| Part | File | Role |
| --- | --- | --- |
| State | `src/state.rs` | The sign-in page or the route (a section and sub-tab, and an optional modal: preview, share, search, palette, audit), the route a sign-in lands on, an unfinished key chord, the notice line, the caller's capabilities, and one sub-state per screen |
| Navigation | `src/nav.rs` | The sections (Home, Files, Activity, Admin, Operator), their sub-tabs with what each needs, and the route |
| Capabilities | `src/caps.rs` | The `Need` of a binding or sub-tab (a permission, role, scope or installation permission, all of several or any of them) and the caller's `Capabilities` from `GET /v1/me` |
| Messages | `src/msg.rs` | Key presses, root actions, command failures, and one variant per screen wrapping its own messages |
| Update | `src/update.rs` | Resolves keys against the binding table, routes between sections, sub-tabs and modals, shows failures, and hands everything else to the active screen. No I/O, no clock |
| View | `src/view.rs` | A pure function of the state: header, the active screen, the notice line and key hints |
| Commands | `src/cmd.rs` | The remote work `update` asks for, one variant per screen |
| Runtime | `src/runtime.rs` | The Termite adapter: terminal input to messages, commands on Termite workers, re-rendering |
| Keys | `src/keys.rs` | The key-binding table: action, keys, screens, need. The shell's bindings, then those the admin and operator screen modules export |
| Remote | `src/remote/` | The `Remote` trait the commands call: the union of `DriveRemote` (`drive/`), `FeedRemote` (`feed/`), `AdminRemote` (`admin/`) and `OperatorRemote` (`operator/`). Each area has its view-model types, an in-memory fake and a REST implementation: `fake.rs`, `fake/<area>.rs` and `http/<area>.rs` for the drive and feed, `admin/` and `operator/` for the others. Plus the error classification |
| Screens | `src/screens/<name>.rs`, `src/screens/admin/`, `src/screens/operator/` | Each screen's `State`, `Msg`, `Cmd`, `update`, `run` and `view`. The admin and operator modules route to their screens and list their sub-tabs and bindings |

Termite types appear only in `runtime.rs` and the `view` functions, so a Termite upgrade stays in those files.

### Commands and workers

`update` returns `Cmd`s. The runtime runs each on a Termite worker owned by the root node: the worker blocks on the command's future on a small tokio runtime (the HTTP client needs one) and posts the resulting message to an in-process queue, which the input loop drains between polls. A worker that ends without posting (Termite cancelled it, or the command panicked) posts an `Unreachable` failure of its screen instead, so no spinner waits forever. A screen that needs a root action (open a modal, switch pages) returns `Cmd::Action`, which `update` applies at once.

Workers answer in any order. A screen whose replies replace what it shows numbers its requests and applies only the reply to the latest one: the browser drops a late listing (or failure) for a folder the user has already left. A failure the screen accepts returns `Cmd::Fail`, which `update` shows like any other failure.

### Errors

Remote calls fail with a `RemoteError`, classified by how the UI reacts:

| Error | Server answer | The UI |
| --- | --- | --- |
| `Unauthenticated` | 401 | Returns to the login page with a warning and drops the session's state (permissions, listings, open forms), so the next sign-in starts clean |
| `Forbidden` | 403 (`forbidden`, `insufficient_scope`) | Shows the server's message as an error; the screen keeps its state |
| `NotFound` | 404 (missing, or not readable) | Shows an error |
| `Unavailable` | 503 (`unavailable`, `role_claims_missing`, any 503) | A warning to retry, with `Retry-After` when sent. Never treated as a denial: nothing is hidden or refused because the server could not decide |
| `RateLimited` | 429 (`rate_limited`) | A warning to retry, with `Retry-After` when sent |
| `Rejected` | Any other error answer | Shows the server's message (forms show it inline) |
| `Unreachable`, `Protocol` | No answer, or an unusable one | A warning or an error |
| `Local` | None: the local disk failed | Shows an error |

The server decides authorization; the TUI never filters or grants anything itself. Listings show what the server returns, which is only what the caller can read. Actions gated by a permission (audit verify needs `drive.admin.audit`) are offered only when `GET /v1/me` lists it, and the server still enforces it.

### Keys

The console has five sections on the number keys: `1` Home, `2` Files (Browser and Transfers), `3` Activity, `4` Admin and `5` Operator. A section key opens the section's first sub-tab; `]` and `[` step through its sub-tabs, wrapping around, and the palette opens a sub-tab by name (`:transfers`). A sub-tab is offered only when the caller holds what it needs; a section without such a sub-tab stays closed and its key says so. `Esc` closes the modal, else returns to Home.

Keys resolve against the active screen's bindings first, then the global ones. Two-key chords such as `g g` wait for their second key; a broken chord falls back to the last key. On screens with a prompt or form (search, palette, share), plain characters are text, so `q` types a `q` there; `Esc` closes the modal and `Ctrl+c` quits from anywhere. Their key hints leave out the keys that type text there (the palette shows `Down Move down`, not `j, Down`).

## Console shell

The console is a top bar (the product, an `admin` badge when the session holds the `rustdrive:admin` scope, the theme and `? help`), the section tabs with an animated track, and from 100 columns a sidebar listing the sections and the open section's sub-tabs (`Ctrl+b` hides or shows it). Below the page are the notice line and up to seven key hints; `?` opens an overlay with every key of the page and, apart, the actions the caller cannot use and what each needs. Any key closes it.

- **Capabilities.** `GET /v1/me` gives the roles, permissions, issued scopes and, when the server reports them, the install-level permissions. An action whose permission, role or install permission is missing is hidden; one that misses only the `rustdrive:admin` scope is shown disabled with the hint to sign in with `Shift+L`. Every Admin sub-tab that the server serves behind the admin scope (Jobs, Keys, Groups, Audit, Hooks, Usage, Retention and the tenant-admin ones) declares it, so an admin signed in without it sees them disabled rather than failing with a 403. A member sees Admin only for what needs no admin grant: Access keys (the read scope), and Webhooks or Sites with their permissions. An undetermined answer (a 503) hides nothing and is retried; it never counts as a denial.
- **Mouse.** Clicks on the section tabs, sidebar entries, sub-tabs and Home's alerts act like their keys; the wheel moves the cursor. `--no-mouse` leaves the mouse to the terminal (selection, scrollback).
- **Toasts.** Confirmations and warnings show in the bottom-right corner, at most three at a time; an information toast stays 4 s. Errors stay on the notice line until the next key.
- **Themes.** Dark and light use the web app's color tokens; high contrast uses pure black, white and saturated accents with no dimmed text. Every theme's text pairs pass WCAG AA (4.5:1, checked by a unit test). `--theme auto` (the default) picks the saved theme, else light or dark from `COLORFGBG`, else dark. `Ctrl+t` cycles the themes and saves the choice as `theme = "<name>"` in `$XDG_CONFIG_HOME/rustdrive/tui.toml` (else `~/.config/rustdrive/tui.toml`), keeping the file's other lines. `NO_COLOR` (any value) drops the colors.
- **Motion.** A section or sub-tab switch slides the page in (120 ms) and the tab track moves under the new tab. Reduced motion (`--reduced-motion`, `reduced_motion = true` in `tui.toml`, `RUSTDRIVE_REDUCED_MOTION=1`, or `TERM=dumb`/`linux`) shows the end state at once with no intermediate frame.
- **Clock and refresh.** A Termite timer ticks every 250 ms, every 33 ms while a transition runs; a tick that changes nothing renders nothing and starts nothing, so an idle console costs no CPU or network. Data on screen polls only while its page is visible and the terminal has focus, one request at a time; failures back off twice as long each time up to 5 min, or the server's `Retry-After` when longer. A 403 stops that poll until `Ctrl+r`, which refreshes everything visible and reads `GET /v1/me` again, at most once a second.
- **Tables** end a value cut at its column or at the window's edge with `…`. They hold at most 2,000 rows; a longer listing says `first 2,000 of N` in its title. At 200×60, a key press on Home or on a 500-row folder (update, view and render) takes at most 8 ms in a release build at the 90th percentile of 20 frames, the slowest at most 32 ms (`tests/frame_budget.rs`, run in `tui.yml`).

## Home

Home (`1`) is a dashboard of tiles, each loaded on its own and polled while Home shows:

- **Throughput**: the transfer queue's upload and download rates over the last 5 minutes (one column per 15 s), with the current rates.
- **Recent files**: the 10 newest files changed in the last 7 days (`GET /v1/files?q=modified > "<rfc3339>"`), every 60 s.
- **Storage** (everyone): the organization's stored bytes against its limit, with the plan, and your cap when you have one, every 60 s. It turns yellow from 80 % and says `Exceeded` in red at 100 %, when uploads are refused.
- **Activity**: the feed's events per minute over the last 60 minutes as a sparkline, with the latest events on wide terminals.
- **Jobs · this organization** (needs `drive.admin.jobs` and the admin scope): the caller's organization's own queue: dead jobs (`100+` past one page) and the queue's length (`100+` past one page) and how long its oldest listed job has been due (a lower bound past one page), every 30 s. `Enter` on the dead-jobs alert opens Admin → Jobs filtered to dead jobs.
- **Keys** (needs `drive.admin.keys` and the admin scope): the active key version and cipher, and a running rotation's progress, every 10 s while one runs, else 60 s.
- **Install** (needs the install-level `drive.operator.read` and the admin scope): shards ready, tenants, moves, jobs and quota use from the operator overview, every 30 s. Its job counts are the whole install's, marked `(install)`, so they differ from the Jobs tile's.

An admin tile the caller lacks only the scope for shows locked, with the sign-in hint; otherwise it is left out. A tile that fails shows its error in a few words and keeps the rest of Home. Alerts gather what needs attention from what is loaded (failed transfers, dead jobs, a failed rotation or audit report, shards not ready or not answering, missed activity, failing tiles), errors first; `Enter` or a click on an alert opens the screen that deals with it. Below 100 columns Home shows three tiles (Storage first, then the admin ones, the transfers and the feed), the alerts and the recent files. `rustdrive tui --demo` starts Home with a few minutes of transfers and an hour of activity, so its charts have something to draw.

## Preview and sharing

`p` opens the preview of the node selected in the browser, `s` its share modal; `Esc` closes either.

The preview shows a text or Markdown file's content up to 256 KiB (decision D-4c.7 C9), Markdown rendered with Termite's Markdown widget (headings, lists, code blocks), then the file's metadata namespaces as indented JSON and its annotations. A file counts as text by its MIME type (`text/*`, JSON, XML, YAML, TOML) or its extension; content that turns out not to be UTF-8 is treated as binary. PNG and JPEG files up to 8 MiB show inline (10 rows high): through the terminal's graphics protocol (Kitty, iTerm2, Sixel) with `--images auto`, the default, else and with `--images cells` in half-block cells; `--images off` treats them as binary. Any other file the server offers a thumbnail for (`hasThumbnail`: a picture over 8 MiB, WebP, GIF; see [thumbnails.md](thumbnails.md)) shows that thumbnail the same way, a JPEG of at most 512 pixels from `GET /v1/files/{id}/thumbnail`, under the line `Reduced picture (<width>×<height>), not the original.` and with the file's name as its alternative text; its original is never downloaded. While the server makes the picture (`202`), the preview shows the metadata at once with `Making a reduced picture...` and asks again after `Retry-After`, doubling the wait each time (1, 2, 4 and 8 s for the server's 1 s); still pending after four more asks, it shows `The reduced picture is not ready yet: metadata only.` (reopen the preview to try again). Closing the preview ends the asking. `--images off` asks for no thumbnail. A file without one (`hasThumbnail` false, or `404 no_thumbnail`: the decoder refused it, a failed attempt is within its hour, or thumbnails are off), a thumbnail that does not decode and a failed request other than a lost session show metadata and annotations only. Other binary files, text over the limit, folders and shortcuts show metadata and annotations only, and their content is never downloaded. The details come from `GET /v1/files/{id}?fields=id,name,kind,mimeType,size,hasThumbnail,metadata`, the text from a ranged `GET /v1/files/{id}/content`, the annotations from `GET /v1/files/{id}/annotations`. The content is an excerpt: the first 10 rows of the text (then how many lines follow) or of the rendered Markdown, with long lines cut at the terminal's width; the preview does not scroll. Annotations that cannot be listed (a denial or an outage) show as `annotations unavailable: <error>` in their place, and the rest of the preview still shows.

**AI summary.** Below the content, the preview shows the summary of a file that has [AI insights](api/insights.md), under the line `Summary written by AI, can be wrong`: at most 6 rows, then `…` (`rustdrive insights` prints all of it, [cli.md](cli.md#ai-insights)). The line also says when only the beginning of the file was read and when an earlier version made it. This is read-only: the TUI never asks for insights, so browsing sends no file to an AI provider, and it offers neither to ask for them nor to delete them. The summary is read from `GET /v1/files/{id}/insights` once the rest of the preview shows. While the server answers `202` the preview says `AI summary: being made...`, or `AI summary: waiting for the AI service, which can take hours.`, and reads again after `Retry-After` (at least 1 s) until the summary is there; closing the preview ends the reading, and an answer that arrives late is never shown under another file. A file without insights, the feature being off and a failed read other than a lost session show nothing. A file can make a model write anything, so escape sequences, control characters and characters that hide or reorder text are removed, and nothing in the summary is a link or markup.

The share modal lists the node's grants (inherited ones marked), share links and, on folders, file requests, above one form. The form's first row picks what it does: add a user, group or org grant (subject type, subject, role), remove a direct grant, create a share link (role, expiry in days, password, download cap), revoke a link, create a file request (title, expiry in days) or close one; the last two only on folders. `Tab` and `Shift+Tab` move between rows, `Space` changes a choice, characters type into text fields (the password masked) and `Enter` submits. A field the form refuses (a missing subject, a count that is not a whole number above 0, an expiry over 36500 days) and every server error are shown inline under the form, which keeps what was typed; a denied share (403) changes nothing. A created link or file request shows its URL once, the only time the server returns it, as a hyperlink (OSC 8; the sign-in page's URLs are links too, and `--no-links` or `TERM=dumb` prints them as plain text); `Enter` copies it to the clipboard (OSC 52, so it reaches the local clipboard over SSH too, where the terminal allows it) and `Tab` returns to the form. Copying is a `Cmd::Copy` the runtime carries out on the UI thread, since only the Termite session can write the clipboard.

## Admin (`4`)

Fourteen sub-tabs, each offered only to callers holding what it needs (K9): Jobs, Keys, Groups, Audit, Egress, Webhooks, Hooks, Credits, IPFS, Buckets, Access keys, Sites, Usage and Retention. Egress, Credits, IPFS and Buckets need the tenant admin role; a member who manages webhooks sees Webhooks but not those. Access keys needs only the read scope (creating and revoking need the write scope). Tables sort with `s` and filter with `f`; the end of a table loads the next page. Jobs refresh every 5 s, Keys every 10 s during a rotation (60 s otherwise) and webhook deliveries every 15 s, only while visible, with one timer per screen and at most one request per table in flight (a filter or selection changed meanwhile is sent once the request in flight answers). Failures back off up to 5 minutes and a 403 stops the refresh until `r`. While pages past the first are loaded the refresh pauses, since it would replace them; `r` loads the first page and resumes it. `r` runs at most once per second. An audit verification shows its elapsed time while it runs.

Usage (needs `drive.admin.quotas` and the admin scope) shows the organization's stored bytes against its limit, the plan and how it was resolved, the last plan sync with its error if it failed, and the operator's override, which is read-only here. Below are the users with their used and pending bytes and caps, most used first. `e` sets the selected user's cap from a size with its unit (`20 GB` is 20 × 10^9 bytes, `20 GiB` 20 × 2^30), `x` clears it after a confirmation, and `p` queues a plan sync, whose outcome `r` shows. A cap below what the user stores deletes nothing: it refuses their next uploads.

### Retention

Retention has two halves, each with its own permission besides the admin scope: **Policies** (`drive.admin.retention`) and **Legal holds** (`drive.admin.legal_hold`, which being an admin does not give). With both, `Tab` switches between them and each loads when it is first shown. With one, only that half shows, its keys are the only ones offered, and nothing is requested for the other. With neither, the sub-tab is not there. A permission withdrawn while the console runs also removes what its half had loaded. What policies and holds do is in [retention.md](retention.md). The server names folders, files and users by ID only, and so does the screen.

**Policies** lists the organization's policy and every folder's, with the values that apply; those that come from elsewhere are muted. Below are the selected policy's three rules: what is set here, what applies, where that comes from, and what a waiting change would set.

- `e` changes the selected policy, and `a` a folder's by its ID (for a drive, the ID of its root folder). The form has all three rules and sends all three; one left empty is not set, so the next policy above applies.
- `Enter` in the form shows a preview and saves nothing. If the change can delete content sooner, the preview says so, with how many trashed items and old versions are due by the new rules and when it takes effect. That count is an upper bound. `y` confirms it.
- If the preview is no longer valid when it is confirmed (it expired, or another policy changed), nothing is saved and a new preview shows, to be confirmed again.
- `x` cancels the change that waits. The rules in force stay. Changing policies and cancelling also need the `rustdrive:write` scope.

**Legal holds** lists the active holds, newest first; `v` adds the lifted ones. Below are who placed the selected hold and why.

- `p` places a hold: a name, a reason, and the IDs of files and folders, of drives, and the subjects of users, each separated by spaces. `t` adds targets to the selected hold. Pasting does not work in the console's forms, so IDs are typed.
- When the deletion of a target had already started, a dialog names it: part of its content is gone, and the hold keeps the rest. The targets' table marks it until you quit or sign out.
- `Enter` shows the hold's targets, also those added by a move out of a held folder, and `h` goes back.
- `u` lifts the hold. It needs the hold's name typed exactly and a reason. Like the other typed confirmations it refuses pasting and closes after 60 s without input.

The console has no delete for good, no version delete and no way to empty the trash. The one deletion it offers, shredding in Keys, is refused for kept content with "this content is kept by your organization's retention rules". The text is fixed in the client, so it never says whether a legal hold is the reason.

Changes go through a dialog (K10): a confirmation naming the target, or a form whose inline errors keep the input. Shredding the tenant's key or a blob needs the ID typed exactly; pasting is refused, 60 s without input cancel (also after the server refused a submit), and the typed tenant ID is what is sent as `confirmTenantId`. Webhook signing secrets and access-key secrets are shown once with `c` to copy; closing the dialog drops them, and the pinning token is never shown. The audit export writes a new local file (never replacing one), the only admin data the console writes to disk; it is written as `<name>.partial` and takes its name only when complete, so a failed export leaves nothing behind. On unix the file is readable by its owner only (0600), since an audit log names subjects, nodes and event details.

## Key bindings

Every action, its keys and where it applies, in the order of `src/keys.rs`. This table is the command palette's full listing (an admin's: members do not see audit verify) and `tests/keys_doc.rs` checks that the two are equal. An action with `(palette)` has no key: run it from the palette. On search, the palette and the share form, plain characters are text, so only their non-character keys (`Down`, `Home`, `Ctrl+c`, ...) fire there.

<!-- bindings:start (generated by the palette; see tests/keys_doc.rs) -->
| Keys | Action | Where | Needs |
| --- | --- | --- | --- |
| `q, Ctrl+c` | Quit | everywhere |  |
| `Esc` | Close or go back | everywhere |  |
| `1` | Show Home | everywhere |  |
| `2` | Show Files | everywhere |  |
| `3` | Show Activity | everywhere |  |
| `4` | Show Admin | everywhere |  |
| `5` | Show Operator | everywhere |  |
| `]` | Next sub-tab | everywhere |  |
| `[` | Previous sub-tab | everywhere |  |
| `(palette)` | Show transfers | everywhere |  |
| `?` | Help: every key | everywhere |  |
| `Ctrl+b` | Toggle the sidebar | everywhere |  |
| `Ctrl+t` | Next theme | everywhere |  |
| `Ctrl+r` | Refresh now | everywhere |  |
| `L` | Sign in as an admin (rustdrive:admin) | Sign in |  |
| `/` | Search | everywhere |  |
| `:` | Command palette | everywhere |  |
| `(palette)` | Verify the audit log | everywhere | `drive.admin.audit` |
| `j, Down` | Move down | Browser, Transfers, Activity, Search, Commands, Home, Jobs, Groups, Audit, Egress, Webhooks, Hooks, Credits, Buckets, Access keys, Sites, Usage, Retention, Tenants, Moves, Jobs |  |
| `k, Up` | Move up | Browser, Transfers, Activity, Search, Commands, Home, Jobs, Groups, Audit, Egress, Webhooks, Hooks, Credits, Buckets, Access keys, Sites, Usage, Retention, Tenants, Moves, Jobs |  |
| `g g, Home` | Go to the first row | Browser, Transfers, Activity, Search, Commands, Home, Jobs, Groups, Audit, Egress, Webhooks, Hooks, Credits, Buckets, Access keys, Sites, Usage, Retention, Tenants, Moves, Jobs |  |
| `G, End` | Go to the last row | Browser, Transfers, Activity, Search, Commands, Home, Jobs, Groups, Audit, Egress, Webhooks, Hooks, Credits, Buckets, Access keys, Sites, Usage, Retention, Tenants, Moves, Jobs |  |
| `l, Enter, Right` | Open the selected row | Browser, Home |  |
| `h, Left, Backspace` | Go to the parent folder | Browser |  |
| `Tab` | Switch pane | Browser |  |
| `r` | Refresh | Browser |  |
| `p` | Preview | Browser |  |
| `s` | Share | Browser |  |
| `Space, v` | Mark a file for copying | Browser |  |
| `c` | Copy to the other pane | Browser |  |
| `Space` | Pause or resume a transfer | Transfers |  |
| `x` | Cancel a transfer | Transfers |  |
| `Enter` | Submit | Sign in, Search, Commands, Share, Edit |  |
| `Tab` | Next field | Sign in, Search, Commands, Share, Edit |  |
| `Shift+Tab` | Previous field | Sign in, Search, Commands, Share, Edit |  |
| `Backspace` | Delete a character | Sign in, Search, Commands, Share, Edit |  |
| `r` | Reload | Jobs, Keys, Groups, Audit, Egress, Webhooks, Hooks, Credits, IPFS, Buckets, Access keys, Sites, Usage, Retention |  |
| `s` | Sort by the next column | Groups, Audit, Egress, Webhooks, Hooks, Credits, Buckets, Access keys, Sites, Usage, Retention |  |
| `f` | Filter the rows | Groups, Audit, Egress, Webhooks, Hooks, Credits, Buckets, Access keys, Sites, Usage, Retention |  |
| `y` | Confirm | Confirm |  |
| `Esc, n` | Cancel or close | Confirm |  |
| `Esc` | Cancel or close | Edit, Details |  |
| `c` | Copy the secret | Details |  |
| `R` | Requeue a dead job | Jobs | `drive.admin.jobs and scope rustdrive:admin` |
| `Enter` | Show the job's last error | Jobs | `drive.admin.jobs and scope rustdrive:admin` |
| `f` | Next state filter | Jobs | `drive.admin.jobs and scope rustdrive:admin` |
| `F` | Filter by kind | Jobs | `drive.admin.jobs and scope rustdrive:admin` |
| `(palette)` | Show dead jobs | Jobs | `drive.admin.jobs and scope rustdrive:admin` |
| `o` | Rotate the tenant key | Keys | `drive.admin.keys and scope rustdrive:admin` |
| `S` | Shred the tenant (typed confirmation) | Keys | `drive.admin.keys and scope rustdrive:admin` |
| `B` | Shred one blob (typed confirmation) | Keys | `drive.admin.keys and scope rustdrive:admin` |
| `Tab` | Groups or members | Groups | `drive.admin.groups and scope rustdrive:admin` |
| `a` | Add a group or member | Groups | `drive.admin.groups and scope rustdrive:admin` |
| `x` | Delete the group or remove the member | Groups | `drive.admin.groups and scope rustdrive:admin` |
| `v` | Verify the whole log | Audit | `drive.admin.audit and scope rustdrive:admin` |
| `V` | Verify from the selected entry | Audit | `drive.admin.audit and scope rustdrive:admin` |
| `J` | Jump to a sequence | Audit | `drive.admin.audit and scope rustdrive:admin` |
| `E` | Export the log to a file | Audit | `drive.admin.audit and scope rustdrive:admin` |
| `A` | Change anchoring | Audit | `role admin and scope rustdrive:admin` |
| `a` | Add a host | Egress | `role admin and scope rustdrive:admin` |
| `x` | Remove or restore a host | Egress | `role admin and scope rustdrive:admin` |
| `w` | Review and save the changes | Egress | `role admin and scope rustdrive:admin` |
| `Tab` | Webhooks or deliveries | Webhooks | `drive.webhooks.manage` |
| `a` | Create a webhook | Webhooks | `drive.webhooks.manage` |
| `e` | Edit the webhook | Webhooks | `drive.webhooks.manage` |
| `x` | Delete the webhook | Webhooks | `drive.webhooks.manage` |
| `p` | Replay from the selected delivery | Webhooks | `drive.webhooks.manage` |
| `Enter` | Show the delivery | Webhooks | `drive.webhooks.manage` |
| `Tab` | Components or bindings | Hooks | `drive.admin.hooks and scope rustdrive:admin` |
| `t` | Test-run the component | Hooks | `drive.admin.hooks and scope rustdrive:admin` |
| `u` | Upload a component (.wasm) | Hooks | `drive.admin.hooks and scope rustdrive:admin` |
| `e` | Turn the binding on or off | Hooks | `drive.admin.hooks and scope rustdrive:admin` |
| `o` | Flip the binding's fail-open | Hooks | `drive.admin.hooks and scope rustdrive:admin` |
| `x` | Delete the binding | Hooks | `drive.admin.hooks and scope rustdrive:admin` |
| `e` | Edit the pinning service | IPFS | `role admin and scope rustdrive:admin` |
| `a` | Add a bucket alias | Buckets | `role admin and scope rustdrive:admin` |
| `x` | Delete the bucket alias | Buckets | `role admin and scope rustdrive:admin` |
| `a` | Create an access key | Access keys | `scope rustdrive:write` |
| `x` | Revoke the access key | Access keys | `scope rustdrive:write` |
| `Enter` | Show the site | Sites | `drive.site.publish` |
| `e` | Set the user's storage cap | Usage | `drive.admin.quotas and scope rustdrive:admin and scope rustdrive:write` |
| `x` | Clear the user's storage cap | Usage | `drive.admin.quotas and scope rustdrive:admin and scope rustdrive:write` |
| `p` | Refresh the plan | Usage | `drive.admin.quotas and scope rustdrive:admin` |
| `Tab` | Policies or legal holds | Retention | `drive.admin.retention and drive.admin.legal_hold and scope rustdrive:admin` |
| `e` | Change the policy | Retention | `drive.admin.retention and scope rustdrive:admin and scope rustdrive:write` |
| `a` | Set a folder's policy | Retention | `drive.admin.retention and scope rustdrive:admin and scope rustdrive:write` |
| `x` | Cancel the waiting change | Retention | `drive.admin.retention and scope rustdrive:admin and scope rustdrive:write` |
| `p` | Place a legal hold | Retention | `drive.admin.legal_hold and scope rustdrive:admin` |
| `t` | Add targets to the hold | Retention | `drive.admin.legal_hold and scope rustdrive:admin` |
| `u` | Lift the hold (typed confirmation) | Retention | `drive.admin.legal_hold and scope rustdrive:admin` |
| `Enter, l` | Show the hold's targets | Retention | `drive.admin.legal_hold and scope rustdrive:admin` |
| `h, Backspace` | Back to the holds | Retention | `drive.admin.legal_hold and scope rustdrive:admin` |
| `v` | Show or hide lifted holds | Retention | `drive.admin.legal_hold and scope rustdrive:admin` |
| `Enter, l` | Open the tenant's detail | Tenants | `install drive.operator.read and scope rustdrive:admin` |
| `f` | Filter tenants by shard | Tenants | `install drive.operator.read and scope rustdrive:admin` |
| `t` | Filter tenants by state | Tenants | `install drive.operator.read and scope rustdrive:admin` |
| `s` | Order the loaded tenants by size | Tenants | `install drive.operator.read and scope rustdrive:admin` |
| `Enter, l` | Open the move's detail | Moves | `install drive.operator.read and scope rustdrive:admin` |
| `f` | Show all, unfinished or finished moves | Moves | `install drive.operator.read and scope rustdrive:admin` |
<!-- bindings:end -->

## Search, palette, activity and audit verify

### Search (`/`)

A prompt for a query in the server's filter language, such as `name ~ "plan"` (name contains `plan`) or `mime = "application/pdf" AND label:finance`; Enter sends it to `GET /v1/files?q=`. The table shows the first 50 results from every drive and share the caller reads, with a note when there are more; the server leaves out what the caller cannot read. `Down`, `Up`, `Home` and `End` move through the results. A query the server rejects (400 `invalid_query`) shows its message under the prompt; an unavailable server is a warning and the previous results stay.

### Command palette (`:`)

Lists every action of the table above with its keys; typing filters by name (`:share` lists Share). Enter closes the palette and runs the selected action as if its key had been pressed on the page beneath, so `:share` Enter opens the share form for the node selected in the browser. Actions that need a permission are listed only when `GET /v1/me` grants it: audit verify needs `drive.admin.audit`. The root checks the permission again when an action runs, and the server enforces it.

### Activity feed (`3`)

The change feed's events on nodes the caller reads, newest first (the last 200). Uploads to the caller's file requests (`file_request.upload_received`) are notifications, highlighted, with the file, its size and the uploader's name as given (`(unverified)` for an anonymous upload).

The feed starts the first time Home or this page is shown and runs until the session ends. It streams `GET /v1/changes/watch` (Server-Sent Events), resumed with `Last-Event-ID` from the committed cursor. When the stream cannot open or breaks (a 429 for too many streams, a node that does not serve it, a dropped connection), the feed polls `GET /v1/changes` through the client's follower instead (1 s between quiet polls, doubling to at most 10 s, back to 1 s once changes arrive), says so once in a warning toast, and tries the stream again after 60 s. Each change also counts in Home's sparkline, and changes list the browser's open remote folder again, at most once per 500 ms (the cursor stays where it was). Its cursor is kept in `$XDG_STATE_HOME/rustdrive/cursor-<tenant>-tui` (else under `~/.local/state`), apart from `rustdrive changes --follow`'s, and moves only after a batch is on screen, so a restart resumes after the last batch shown and skips nothing. A new access token (refreshed, or another sign-in) restarts the follower from that file with the new token and the caller's tenant. A cursor older than the feed's retention window restarts the feed at its end and says that some activity was missed. A failed poll shows its notice (a warning when the server is unavailable or unreachable, else an error) and is retried after 5 s, doubling up to 60 s while failures repeat, or after the server's `Retry-After` when that is longer. Errors a retry cannot fix (a 403, another 4xx, or an unusable answer such as an unwritable cursor file) stop the feed until the page is shown again; a 401 ends the session and the feed with it. The cursor file is per tenant, not per user: when different people sign in one after another under the same OS account, the next one resumes from where the previous one's feed stopped and does not see their own earlier activity on this page (nothing leaks, since the server returns only events the signed-in user reads).

### Audit verify (admins)

Offered in the palette only with `drive.admin.audit`. It runs `POST /v1/admin/audit/verify` over the whole chain and shows the verdict: on failure, the first sequence number whose hash or checkpoint signature fails and the server's reason; then the entries and checkpoints checked. A refusal by the server (the permission was withdrawn since sign-in) is shown in the modal.

## Operator (`5`)

The Operator section is for the install's operators: it is offered only when `GET /v1/me` lists the install permission `drive.operator.read` and the token carries the `rustdrive:admin` scope. A tenant admin pressing `5` is told what is missing and no operator request is sent. Its sub-tabs read the operator API (`/v1/operator/*`) and never show tenant content: only identifiers, placement, sizes and counts.

| Sub-tab | Shows | Refresh |
|---|---|---|
| Overview | Tiles for shards (readiness dots), tenants by state, unfinished moves by step, the job backlog, audit failures and stored bytes against quota, plus this node's own figures | 5 s |
| Shards | One card per shard: readiness from this node's probe, state, whether it accepts new tenants, weight and tenant count | 5 s |
| Tenants | The tenant table, paged from the server (`f` shard, `t` state, `s` orders the rows loaded so far by size: the API has no sort, so with more pages on the server the order is partial); `Enter` opens a tenant's detail, loaded when it opens and on `Ctrl+r` | 60 s, first page only |
| Moves | Each move with its step track, the current step highlighted, aborts and errors; `f` shows all, unfinished or finished moves; `Enter` opens every step and the verification, loaded when it opens and on `Ctrl+r` | 5 s |
| Usage | Bytes per shard as a bar chart and the largest tenants with their quota use | 60 s |
| Jobs | The job backlog per shard and kind: queued, running, dead and the oldest due | 15 s |

A screen polls only while it is shown, one request at a time; `Ctrl+r` refreshes it now. A shard that did not answer is named on every screen that leaves it out: its sizes show as unavailable (never as zero) and totals say `excl. <shard>`. A failed refresh keeps the last answer on screen marked `STALE`, with the error; a `429` or `503` waits for `Retry-After` or backs off. A `403` stops polling and re-reads the caller's grants. The backoff, `Retry-After` and a `403` stop also hold the filter and paging keys: a filter changed meanwhile, or while a refresh is in flight, is sent once the screen may ask again. A `404` from an operator list means the server's operator API is off: the section hides with a notice and stays hidden until the session ends, also when `GET /v1/me` is read again.

`rustdrive tui --demo` serves a demo install of three shards (one unready and not answering reports), forty tenants and an online, an aborted and a finished move. Against a server, the screens read `rustdrive_client`'s operator calls; their HTTP tests run against the in-process router with the operator API on (an install with a failing shard and an online move, an operator and a tenant admin, a catalog that is unavailable) and off (every call is `404`). A node without shards (one database, no `database.shards.*`) has no shard catalog: Overview shows its figures, while Shards and Tenants answer empty lists and say so ("No shards configured: this node runs unsharded (database.shards.* is not set)." and the same for tenants).

## Testing

- `update` unit tests in each module (`cargo test -p rustdrive-tui`), on plain state and messages.
- `tests/runtime.rs` drives the runtime on a headless Termite session and the fake remote: keys reach `update`, commands run on workers and the frame shows the result.
- Replay tests per screen (`tests/replay_<screen>.rs`) compare styled-frame snapshots in `tests/snapshots/<screen>/`. Accept reviewed changes with `TERMITE_UPDATE_SNAPSHOTS=1`; with `CI` set a missing snapshot fails instead of being recorded.
- `tests/e2e_smoke.rs` runs the TUI against a served node: a stored session, an upload stopped after its first chunk, a restart, the resume from the server's offset and the uploaded bytes. It needs `RUSTDRIVE_TEST_SERVER` and `RUSTDRIVE_TEST_TOKEN` and skips without them. Its console test also needs `RUSTDRIVE_TEST_OPERATOR_TOKEN` (an admin of the server's `operator.org_id` holding `drive.operator.read`, with the admin scope, whose tenant has a dead job of kind `tui.smoke`): it opens Home, requeues that job from Admin → Jobs and reads Operator → Overview, Shards and Tenants. `tui.yml`'s smoke job serves an `api,worker` node with the operator API on and the test issuer, seeds the job and runs both.
- The HTTP side of the remote (`src/remote/http/<area>.rs`) is tested against mock endpoints (sign-in, transfers, content) and, for search, the activity feed, audit verify, every admin screen (`src/remote/admin/http/tests.rs`) and the operator screens (`src/remote/operator/http/tests.rs`), against the real `/v1` router over the application's fakes, served in process. `GET /v1/me` goes through `rustdrive_client`.
- `tests/replay_admin_<screen>.rs` (with `replay_usage.rs` for Usage, `replay_admin_more.rs` for Egress, Credits, IPFS, Buckets, Access keys and Sites, and `replay_admin_sizes.rs` for every sub-tab but Retention, which its own test covers, at 80×24 and 160×48) and `tests/replay_operator_screens.rs` replay the Admin and Operator screens on the demo data.
- `tests/replay_preview.rs` replays the preview: Markdown, a binary file, text over the limit, a PNG in cells and with `--images off`, and thumbnails: a WebP, a GIF and a PNG over 8 MiB showing theirs in cells, the same WebP with `--images off` (no thumbnail asked for), a file whose thumbnail the server refused and one offered none, a thumbnail shown once it is made, and one given up after four more asks. None downloads the original.
- `tests/replay_insights.rs` replays the AI summary in the preview: at 80×24 and 160×48, a hostile and a long one, being made and waiting (read again after `Retry-After`, not after the preview is closed), a late answer for another file, and the unchanged preview without insights. No key asks for insights or deletes them.
- `tests/replay_usage.rs` replays the storage status line and Home tile without a limit, at 85 % and at 100 %, an upload the quota refuses, and Admin → Usage with and without its permission.
- `tests/replay_admin_retention.rs` replays Admin → Retention: both halves at 80×24 and 160×48, a previewed, confirmed and cancelled shortening, an expired preview, a hold on partly deleted content, the typed confirmation to lift one, and each half hidden and never requested without its permission.
- `tests/replay_shell.rs` covers the shell at 80×24 and 160×48, clicks, the help overlay, `Ctrl+b`, `Ctrl+t` and its saved theme, reduced motion and an idle console; `tests/replay_home.rs` covers Home as a member, an admin and an operator, in every theme. Set `RUSTDRIVE_TUI_SHOTS=<dir>` to also write the console's frames there as SVG (the README's screenshots come from them and from `replay_preview.rs`'s thumbnail frames, converted with `rsvg-convert`: `docs/images/tui-preview-thumbnail.png` is `preview-thumbnail_cells_160x48.svg`).
- `tests/frame_budget.rs` checks the frame budget and the 2,000-row cap.
- `tests/keys_doc.rs` checks that the key-bindings table above equals the command palette's listing.
- `tests/termite_pin.rs` checks that `Cargo.lock`, `crates/tui/TERMITE_LICENSE.md` and this document name the same Termite tag, commit and license.

`crates/tui` is a workspace member, so `ci.yml` runs all of these. `.github/workflows/tui.yml` adds a release build of `rustdrive` (its `--help` must list `tui`), the binary's `tui_command` test and the release frame budget. `cli.yml`'s `termite-free` job keeps Termite out of the server crates and `rustdrive-client`, and `scripts/check_dependency_direction.py` refuses a direct dependency of those crates on Termite and of `rustdrive-cli` on `rustdrive-tui`.

## Pinned Termite revision and license

| Field | Value |
| --- | --- |
| Crate | `termite-tui` 0.2.0, a git dependency in `crates/tui/Cargo.toml` only (not a workspace dependency) |
| Repository | https://github.com/vanedaltro/termite |
| Tag | `v0.2.0` |
| Commit | `e21df833c4b95da08bbe3c06c5b20b4cd5487ff8` (resolved in `Cargo.lock`) |
| License | `MIT OR Apache-2.0` |
| License record | [`crates/tui/TERMITE_LICENSE.md`](../crates/tui/TERMITE_LICENSE.md) |

| Date | Tag | Commit | Reason |
| --- | --- | --- | --- |
| 2026-12-05 | `v0.2.0` | `e21df833c4b95da08bbe3c06c5b20b4cd5487ff8` | First pin |

Upgrades are deliberate pull requests that bump the tag, re-check the license, add a row above and update the snapshots; see the license record for the steps.
