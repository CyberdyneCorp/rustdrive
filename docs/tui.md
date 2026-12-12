# Terminal UI (`rustdrive tui`)

`rustdrive tui` is an interactive terminal client built on [Termite](https://github.com/vanedaltro/termite) (decision D10). It lives in `crates/tui` and talks to the server only through the REST API, like the CLI. The plain CLI never depends on Termite.

## Building and running

The TUI is behind the `tui` cargo feature of the `rustdrive` binary, off by default. The binary also runs the server roles, so default builds (container images, CLI-only builds) stay free of Termite's dependency tree. Release CLI builds enable it.

```sh
cargo build --release -p rustdrive --features tui
target/release/rustdrive --server https://drive.example.com tui
target/release/rustdrive tui --demo
```

Without the feature, `rustdrive --help` lists no `tui` subcommand and `rustdrive tui` is an unknown subcommand.

Like every client command, the TUI takes the server from `--server` (or `RUSTDRIVE_SERVER`) and the organization from `--org` (or `RUSTDRIVE_ORG`, sent as `X-Rustdrive-Tenant` when the token names several); without a server it exits with an explanation before touching the terminal. `rustdrive tui --demo` opens it on a built-in sample drive served by the in-memory fake remote. It reads no server configuration (`--config`, `RUSTDRIVE_DATABASE__*` and the like).

## Signing in

The TUI uses the session `rustdrive login` stores (the OS keychain, or `~/.config/rustdrive/tokens.json`), refreshing and rotating its tokens there, so the CLI and the TUI share one sign-in. With a stored session it opens the Home section (the browser on the personal drive with `rustdrive tui --start files`) and asks `GET /v1/me` for the caller's permissions, which decide the actions offered (C8). Without one it opens the sign-in page and starts the OAuth device flow at once: the page shows the verification URL and user code (and the URL with the code filled in, when the issuer offers it) until the code is approved in a browser, then saves the session where `rustdrive login` would and opens the same section. `Enter` asks for a fresh code, or tries again after a failure. A session that ends while the TUI runs (a 401) returns to the sign-in page. No screen ever shows a token or the device code.

## Browser and transfers

The browser has two panes: a local directory (the current directory at start) on the left and a folder of the personal drive on the right, each with name, size and modification date; `*` marks a shared node (the listing does not report sharing yet, so the marker stays off for server listings; design D-4c.7 C13). The remote pane shows what the server lists, which is only what the caller can read. `j`/`k`, `g g`/`G`, `l`/`Enter` and `h`/`Backspace` act on the focused pane, whose cursor is `>` (the other pane's is `-`); `Tab` switches panes; `r` lists the pane again (and asks `GET /v1/me` again, so permissions a failed first lookup missed arrive without a restart).

`Space` (or `v`) marks or unmarks the row under the cursor (`+`) and moves down. `c` copies the marked files of the focused pane, or the file under the cursor when none is marked, to the other pane's open folder: uploads from the local pane, downloads from the remote pane; folders are skipped and the marks clear. A download onto a name the local folder already has is refused. Transfers go to the queue, the Files section's Transfers sub-tab (`2` then `]`, or `:transfers` in the palette), which runs them one at a time, one chunk per request, and shows each item's direction, progress bar, percentage, size and state (queued, running, paused, failed with the server's error, done, cancelled) above the total progress. `Space` pauses or resumes the selected item and `x` cancels it, discarding the server's upload (found through the resume cache when the item came from a restart or failed) or the partial download. Cancelling while a chunk runs waits for that chunk before discarding; if that chunk finished the transfer, the item is done instead. A finished transfer refreshes the pane showing its destination.

- **Uploads** are tus uploads in the server's chunk multiple. They resume through the resume cache `rustdrive cp` uses (`~/.cache/rustdrive/uploads.json`, keyed by the file's path, size, modification time, SHA-256 and destination): starting or resuming an upload asks the server's offset and continues from there. When the CLI and the TUI race on one upload, the loser's chunk fails with 409 `offset_mismatch`, and resuming the failed item asks the offset again.
- **Downloads** read the version the listing showed (pinned by its version ID, so a new version written meanwhile, even across a restart, never mixes in) with ranged requests into `<name>.<version>.rdpart` beside the destination, and move it into place once complete; resuming continues from the partial file's length. Only a partial file named after that version is resumed, so no other file is ever taken for one. A download never replaces a local file: an existing destination fails the item, and the partial file is kept.
- **Restarts**: the unfinished transfers are saved in `~/.cache/rustdrive/tui-queue.json` (per server, mode 0600) whenever the set changes, one save at a time so an older set never replaces a newer one. A restarted TUI lists them as paused; resuming an upload continues from the server's offset.

## Architecture

Elm-style (decision D-4c.1), so screens are plain Rust that tests can drive without a terminal:

| Part | File | Role |
| --- | --- | --- |
| State | `src/state.rs` | The sign-in page or the route (a section and sub-tab, and an optional modal: preview, share, search, palette, audit), the route a sign-in lands on, an unfinished key chord, the notice line, the caller's capabilities, and one sub-state per screen |
| Navigation | `src/nav.rs` | The sections (Home, Files, Activity, Admin, Operator), their sub-tabs with what each needs, and the route |
| Capabilities | `src/caps.rs` | The `Need` of a binding or sub-tab (a permission, role, scope or installation permission) and the caller's `Capabilities` from `GET /v1/me` |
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

## Preview and sharing

`p` opens the preview of the node selected in the browser, `s` its share modal; `Esc` closes either.

The preview shows a text or Markdown file's content up to 256 KiB (decision D-4c.7 C9), Markdown rendered with Termite's Markdown widget (headings, lists, code blocks), then the file's metadata namespaces as indented JSON and its annotations. A file counts as text by its MIME type (`text/*`, JSON, XML, YAML, TOML) or its extension; content that turns out not to be UTF-8 is treated as binary. Binary files, text over the limit, folders and shortcuts show metadata and annotations only, and their content is never downloaded. The details come from `GET /v1/files/{id}?fields=id,name,kind,mimeType,size,metadata`, the text from a ranged `GET /v1/files/{id}/content`, the annotations from `GET /v1/files/{id}/annotations`. The content is an excerpt: the first 10 rows of the text (then how many lines follow) or of the rendered Markdown, with long lines cut at the terminal's width; the preview does not scroll. Annotations that cannot be listed (a denial or an outage) show as `annotations unavailable: <error>` in their place, and the rest of the preview still shows.

The share modal lists the node's grants (inherited ones marked), share links and, on folders, file requests, above one form. The form's first row picks what it does: add a user, group or org grant (subject type, subject, role), remove a direct grant, create a share link (role, expiry in days, password, download cap), revoke a link, create a file request (title, expiry in days) or close one; the last two only on folders. `Tab` and `Shift+Tab` move between rows, `Space` changes a choice, characters type into text fields (the password masked) and `Enter` submits. A field the form refuses (a missing subject, a count that is not a whole number above 0, an expiry over 36500 days) and every server error are shown inline under the form, which keeps what was typed; a denied share (403) changes nothing. A created link or file request shows its URL once, the only time the server returns it; `Enter` copies it to the clipboard (OSC 52, so it reaches the local clipboard over SSH too, where the terminal allows it) and `Tab` returns to the form. Copying is a `Cmd::Copy` the runtime carries out on the UI thread, since only the Termite session can write the clipboard.

## Admin (`4`)

Twelve sub-tabs, each offered only to callers holding what it needs (K9): Jobs, Keys, Groups, Audit, Egress, Webhooks, Hooks, Credits, IPFS, Buckets, Access keys and Sites. Egress, Credits, IPFS and Buckets need the tenant admin role; a member who manages webhooks sees Webhooks but not those. Access keys needs only the read scope (creating and revoking need the write scope). Tables sort with `s` and filter with `f`; the end of a table loads the next page. Jobs refresh every 5 s, Keys every 10 s during a rotation (60 s otherwise) and webhook deliveries every 15 s, only while visible, with one timer per screen and at most one request per table in flight (a filter or selection changed meanwhile is sent once the request in flight answers). Failures back off up to 5 minutes and a 403 stops the refresh until `r`. While pages past the first are loaded the refresh pauses, since it would replace them; `r` loads the first page and resumes it. `r` runs at most once per second. An audit verification shows its elapsed time while it runs.

Changes go through a dialog (K10): a confirmation naming the target, or a form whose inline errors keep the input. Shredding the tenant's key or a blob needs the ID typed exactly; pasting is refused, 60 s without input cancel (also after the server refused a submit), and the typed tenant ID is what is sent as `confirmTenantId`. Webhook signing secrets and access-key secrets are shown once with `c` to copy; closing the dialog drops them, and the pinning token is never shown. The audit export writes a new local file (never replacing one), the only admin data the console writes to disk; it is written as `<name>.partial` and takes its name only when complete, so a failed export leaves nothing behind.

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
| `/` | Search | everywhere |  |
| `:` | Command palette | everywhere |  |
| `(palette)` | Verify the audit log | everywhere | `drive.admin.audit` |
| `j, Down` | Move down | Browser, Transfers, Activity, Search, Commands, Jobs, Groups, Audit, Egress, Webhooks, Hooks, Credits, Buckets, Access keys, Sites |  |
| `k, Up` | Move up | Browser, Transfers, Activity, Search, Commands, Jobs, Groups, Audit, Egress, Webhooks, Hooks, Credits, Buckets, Access keys, Sites |  |
| `g g, Home` | Go to the first row | Browser, Transfers, Activity, Search, Commands, Jobs, Groups, Audit, Egress, Webhooks, Hooks, Credits, Buckets, Access keys, Sites |  |
| `G, End` | Go to the last row | Browser, Transfers, Activity, Search, Commands, Jobs, Groups, Audit, Egress, Webhooks, Hooks, Credits, Buckets, Access keys, Sites |  |
| `l, Enter, Right` | Open the selected folder | Browser |  |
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
| `r` | Reload | Jobs, Keys, Groups, Audit, Egress, Webhooks, Hooks, Credits, IPFS, Buckets, Access keys, Sites |  |
| `s` | Sort by the next column | Groups, Audit, Egress, Webhooks, Hooks, Credits, Buckets, Access keys, Sites |  |
| `f` | Filter the rows | Groups, Audit, Egress, Webhooks, Hooks, Credits, Buckets, Access keys, Sites |  |
| `y` | Confirm | Confirm |  |
| `Esc, n` | Cancel or close | Confirm |  |
| `Esc` | Cancel or close | Edit, Details |  |
| `c` | Copy the secret | Details |  |
| `R` | Requeue a dead job | Jobs | `drive.admin.jobs` |
| `Enter` | Show the job's last error | Jobs | `drive.admin.jobs` |
| `f` | Next state filter | Jobs | `drive.admin.jobs` |
| `F` | Filter by kind | Jobs | `drive.admin.jobs` |
| `(palette)` | Show dead jobs | Jobs | `drive.admin.jobs` |
| `o` | Rotate the tenant key | Keys | `drive.admin.keys` |
| `S` | Shred the tenant (typed confirmation) | Keys | `drive.admin.keys` |
| `B` | Shred one blob (typed confirmation) | Keys | `drive.admin.keys` |
| `Tab` | Groups or members | Groups | `drive.admin.groups` |
| `a` | Add a group or member | Groups | `drive.admin.groups` |
| `x` | Delete the group or remove the member | Groups | `drive.admin.groups` |
| `v` | Verify the whole log | Audit | `drive.admin.audit` |
| `V` | Verify from the selected entry | Audit | `drive.admin.audit` |
| `J` | Jump to a sequence | Audit | `drive.admin.audit` |
| `E` | Export the log to a file | Audit | `drive.admin.audit` |
| `A` | Change anchoring | Audit | `role admin` |
| `a` | Add a host | Egress | `role admin` |
| `x` | Remove or restore a host | Egress | `role admin` |
| `w` | Review and save the changes | Egress | `role admin` |
| `Tab` | Webhooks or deliveries | Webhooks | `drive.webhooks.manage` |
| `a` | Create a webhook | Webhooks | `drive.webhooks.manage` |
| `e` | Edit the webhook | Webhooks | `drive.webhooks.manage` |
| `x` | Delete the webhook | Webhooks | `drive.webhooks.manage` |
| `p` | Replay from the selected delivery | Webhooks | `drive.webhooks.manage` |
| `Enter` | Show the delivery | Webhooks | `drive.webhooks.manage` |
| `Tab` | Components or bindings | Hooks | `drive.admin.hooks` |
| `t` | Test-run the component | Hooks | `drive.admin.hooks` |
| `u` | Upload a component (.wasm) | Hooks | `drive.admin.hooks` |
| `e` | Turn the binding on or off | Hooks | `drive.admin.hooks` |
| `o` | Flip the binding's fail-open | Hooks | `drive.admin.hooks` |
| `x` | Delete the binding | Hooks | `drive.admin.hooks` |
| `e` | Edit the pinning service | IPFS | `role admin` |
| `a` | Add a bucket alias | Buckets | `role admin` |
| `x` | Delete the bucket alias | Buckets | `role admin` |
| `a` | Create an access key | Access keys | `scope rustdrive:write` |
| `x` | Revoke the access key | Access keys | `scope rustdrive:write` |
| `Enter` | Show the site | Sites | `drive.site.publish` |
<!-- bindings:end -->

## Search, palette, activity and audit verify

### Search (`/`)

A prompt for a query in the server's filter language, such as `name ~ "plan"` (name contains `plan`) or `mime = "application/pdf" AND label:finance`; Enter sends it to `GET /v1/files?q=`. The table shows the first 50 results from every drive and share the caller reads, with a note when there are more; the server leaves out what the caller cannot read. `Down`, `Up`, `Home` and `End` move through the results. A query the server rejects (400 `invalid_query`) shows its message under the prompt; an unavailable server is a warning and the previous results stay.

### Command palette (`:`)

Lists every action of the table above with its keys; typing filters by name (`:share` lists Share). Enter closes the palette and runs the selected action as if its key had been pressed on the page beneath, so `:share` Enter opens the share form for the node selected in the browser. Actions that need a permission are listed only when `GET /v1/me` grants it: audit verify needs `drive.admin.audit`. The root checks the permission again when an action runs, and the server enforces it.

### Activity feed (`3`)

The change feed's events on nodes the caller reads, newest first (the last 200). Uploads to the caller's file requests (`file_request.upload_received`) are notifications, highlighted, with the file, its size and the uploader's name as given (`(unverified)` for an anonymous upload).

The feed starts the first time the page is shown and runs until the session ends, polling `GET /v1/changes` through the client's follower: 1 s between quiet polls, doubling to at most 10 s, back to 1 s once changes arrive (until phase 5 brings `/v1/changes/watch`). Its cursor is kept in `$XDG_STATE_HOME/rustdrive/cursor-<tenant>-tui` (else under `~/.local/state`), apart from `rustdrive changes --follow`'s, and moves only after a batch is on screen, so a restart resumes after the last batch shown and skips nothing. A new access token (refreshed, or another sign-in) restarts the follower from that file with the new token and the caller's tenant. A cursor older than the feed's retention window restarts the feed at its end and says that some activity was missed. A failed poll shows its notice (a warning when the server is unavailable or unreachable, else an error) and is retried after 5 s, doubling up to 60 s while failures repeat, or after the server's `Retry-After` when that is longer. Errors a retry cannot fix (a 403, another 4xx, or an unusable answer such as an unwritable cursor file) stop the feed until the page is shown again; a 401 ends the session and the feed with it. The cursor file is per tenant, not per user: when different people sign in one after another under the same OS account, the next one resumes from where the previous one's feed stopped and does not see their own earlier activity on this page (nothing leaks, since the server returns only events the signed-in user reads).

### Audit verify (admins)

Offered in the palette only with `drive.admin.audit`. It runs `POST /v1/admin/audit/verify` over the whole chain and shows the verdict: on failure, the first sequence number whose hash or checkpoint signature fails and the server's reason; then the entries and checkpoints checked. A refusal by the server (the permission was withdrawn since sign-in) is shown in the modal.

## Testing

- `update` unit tests in each module (`cargo test -p rustdrive-tui`), on plain state and messages.
- `tests/runtime.rs` drives the runtime on a headless Termite session and the fake remote: keys reach `update`, commands run on workers and the frame shows the result.
- Replay tests per screen (`tests/replay_<screen>.rs`) compare styled-frame snapshots in `tests/snapshots/<screen>/`. Accept reviewed changes with `TERMITE_UPDATE_SNAPSHOTS=1`; with `CI` set a missing snapshot fails instead of being recorded.
- `tests/e2e_smoke.rs` runs the TUI against a served node: a stored session, an upload stopped after its first chunk, a restart, the resume from the server's offset and the uploaded bytes. It needs `RUSTDRIVE_TEST_SERVER` and `RUSTDRIVE_TEST_TOKEN` and skips without them; `tui.yml`'s smoke job serves an `api,worker` node with the test issuer and runs it.
- The HTTP side of the remote (`src/remote/http/<area>.rs`) is tested against mock endpoints (sign-in, transfers, content) and, for search, the activity feed and audit verify, against the real `/v1` router over the application's fakes, served in process.
- `tests/keys_doc.rs` checks that the key-bindings table above equals the command palette's listing.
- `tests/termite_pin.rs` checks that `Cargo.lock`, `crates/tui/TERMITE_LICENSE.md` and this document name the same Termite tag, commit and license.

`crates/tui` is a workspace member, so `ci.yml` runs all of these. `.github/workflows/tui.yml` adds release builds of `rustdrive` without the feature (its `--help` must not list `tui`) and with `--features tui` (it must), plus the binary's `tui_feature` test in both configurations. Its `termite-free` job runs `cargo tree` to check that the default `rustdrive` build resolves no `rustdrive-tui` (task 1.4). It once checked that the default build and `rustdrive-cli` resolve no Termite crate at all; since visual-refresh reversed decision D10, the CLI styles its output with Termite, so every build links Termite and only the full-screen client stays behind the feature. `cli.yml`'s `termite-free` job keeps Termite out of the server crates and `rustdrive-client`, and `scripts/check_dependency_direction.py` refuses a direct dependency of those crates on Termite and of `rustdrive-cli` on `rustdrive-tui`.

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
