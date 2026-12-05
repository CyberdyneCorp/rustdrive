# Terminal UI (`rustdrive tui`)

`rustdrive tui` is an interactive terminal client built on [Termite](https://github.com/vanedaltro/termite) (decision D10). It lives in `crates/tui` and talks to the server only through the REST API, like the CLI. The plain CLI never depends on Termite.

## Building and running

The TUI is behind the `tui` cargo feature of the `rustdrive` binary, off by default. The binary also runs the server roles, so default builds (container images, CLI-only builds) stay free of Termite's dependency tree. Release CLI builds enable it.

```sh
cargo build --release -p rustdrive --features tui
target/release/rustdrive tui --demo
```

Without the feature, `rustdrive --help` lists no `tui` subcommand and `rustdrive tui` is an unknown subcommand.

The TUI cannot connect to a server yet: sign-in (stored tokens from `rustdrive login` and an in-UI device-flow login) comes with the login screen. Until then `rustdrive tui` exits with an explanation, and `rustdrive tui --demo` opens it on a built-in sample drive served by the in-memory fake remote. The TUI reads no server configuration (`--config`, `RUSTDRIVE_*`).

## Architecture

Elm-style (decision D-4c.1), so screens are plain Rust that tests can drive without a terminal:

| Part | File | Role |
| --- | --- | --- |
| State | `src/state.rs` | The route (a page: login, browser, queue, activity; and an optional modal: preview, share, search, palette, audit), an unfinished key chord, the notice line, the caller's permissions, and one sub-state per screen |
| Messages | `src/msg.rs` | Key presses, root actions, command failures, and one variant per screen wrapping its own messages |
| Update | `src/update.rs` | Resolves keys against the binding table, routes between pages and modals, shows failures, and hands everything else to the active screen. No I/O, no clock |
| View | `src/view.rs` | A pure function of the state: header, the active screen, the notice line and key hints |
| Commands | `src/cmd.rs` | The remote work `update` asks for, one variant per screen |
| Runtime | `src/runtime.rs` | The Termite adapter: terminal input to messages, commands on Termite workers, re-rendering |
| Keys | `src/keys.rs` | The key-binding table: action, keys, screens, required permission |
| Remote | `src/remote/` | The `Remote` trait the commands call, its view-model types and error classification, and the in-memory fake |
| Screens | `src/screens/<name>.rs` | Each screen's `State`, `Msg`, `Cmd`, `update`, `run` and `view` |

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

The server decides authorization; the TUI never filters or grants anything itself. Listings show what the server returns, which is only what the caller can read. Actions gated by a permission (audit verify needs `drive.admin.audit`) are offered only when `GET /v1/me` lists it, and the server still enforces it.

### Keys

Keys resolve against the active screen's bindings first, then the global ones. Two-key chords such as `g g` wait for their second key; a broken chord falls back to the last key. On screens with a prompt or form (search, palette, share), plain characters are text, so `q` types a `q` there; `Esc` closes the modal and `Ctrl+c` quits from anywhere. Their key hints leave out the keys that type text there (the palette shows `Down Move down`, not `j, Down`).

## Key bindings

Every action, its keys and where it applies, in the order of `src/keys.rs`. This table is the command palette's full listing (an admin's: members do not see audit verify) and `tests/keys_doc.rs` checks that the two are equal. An action with `(palette)` has no key: run it from the palette. On search, the palette and the share form, plain characters are text, so only their non-character keys (`Down`, `Home`, `Ctrl+c`, ...) fire there.

<!-- bindings:start (generated by the palette; see tests/keys_doc.rs) -->
| Keys | Action | Where | Needs |
| --- | --- | --- | --- |
| `q, Ctrl+c` | Quit | everywhere |  |
| `Esc` | Close or go back | everywhere |  |
| `1` | Show the browser | everywhere |  |
| `2` | Show the transfer queue | everywhere |  |
| `3` | Show the activity feed | everywhere |  |
| `/` | Search | everywhere |  |
| `:` | Command palette | everywhere |  |
| `(palette)` | Verify the audit log | everywhere | `drive.admin.audit` |
| `j, Down` | Move down | Browser, Transfers, Activity, Search, Commands |  |
| `k, Up` | Move up | Browser, Transfers, Activity, Search, Commands |  |
| `g g, Home` | Go to the first row | Browser, Transfers, Activity, Search, Commands |  |
| `G, End` | Go to the last row | Browser, Transfers, Activity, Search, Commands |  |
| `l, Enter, Right` | Open the selected folder | Browser |  |
| `h, Left, Backspace` | Go to the parent folder | Browser |  |
| `Tab` | Switch pane | Browser |  |
| `r` | Refresh | Browser |  |
| `p` | Preview | Browser |  |
| `s` | Share | Browser |  |
| `c` | Copy to the other pane | Browser |  |
| `Space` | Pause or resume a transfer | Transfers |  |
| `x` | Cancel a transfer | Transfers |  |
| `Enter` | Submit | Sign in, Search, Commands, Share |  |
| `Tab` | Next field | Sign in, Search, Commands, Share |  |
| `Shift+Tab` | Previous field | Sign in, Search, Commands, Share |  |
| `Backspace` | Delete a character | Sign in, Search, Commands, Share |  |
<!-- bindings:end -->

## Search, palette, activity and audit verify

### Search (`/`)

A prompt for a query in the server's filter language, such as `name ~ "plan"` (name contains `plan`) or `mime = "application/pdf" AND label:finance`; Enter sends it to `GET /v1/files?q=`. The table shows the first 50 results from every drive and share the caller reads, with a note when there are more; the server leaves out what the caller cannot read. `Down`, `Up`, `Home` and `End` move through the results. A query the server rejects (400 `invalid_query`) shows its message under the prompt; an unavailable server is a warning and the previous results stay.

### Command palette (`:`)

Lists every action of the table above with its keys; typing filters by name (`:share` lists Share). Enter closes the palette and runs the selected action as if its key had been pressed on the page beneath, so `:share` Enter opens the share form for the node selected in the browser. Actions that need a permission are listed only when `GET /v1/me` grants it: audit verify needs `drive.admin.audit`. The root checks the permission again when an action runs, and the server enforces it.

### Activity feed (`3`)

The change feed's events on nodes the caller reads, newest first (the last 200). Uploads to the caller's file requests (`file_request.upload_received`) are notifications, highlighted, with the file, its size and the uploader's name as given (`(unverified)` for an anonymous upload).

The feed starts the first time the page is shown and runs until the session ends, polling `GET /v1/changes` through the client's follower: 1 s between quiet polls, doubling to at most 10 s, back to 1 s once changes arrive (until phase 5 brings `/v1/changes/watch`). Its cursor is kept in `$XDG_STATE_HOME/rustdrive/cursor-<tenant>-tui` (else under `~/.local/state`), apart from `rustdrive changes --follow`'s, and moves only after a batch is on screen, so a restart resumes after the last batch shown and skips nothing. A cursor older than the feed's retention window restarts the feed at its end and says that some activity was missed. A failed poll shows its notice (a warning when the server is unavailable or unreachable, else an error) and is retried after 5 s, doubling up to 60 s while failures repeat, or after the server's `Retry-After` when that is longer. Errors a retry cannot fix (a 403, another 4xx, or an unusable answer such as an unwritable cursor file) stop the feed until the page is shown again; a 401 ends the session and the feed with it. The cursor file is per tenant, not per user: when different people sign in one after another under the same OS account, the next one resumes from where the previous one's feed stopped and does not see their own earlier activity on this page (nothing leaks, since the server returns only events the signed-in user reads).

### Audit verify (admins)

Offered in the palette only with `drive.admin.audit`. It runs `POST /v1/admin/audit/verify` over the whole chain and shows the verdict: on failure, the first sequence number whose hash or checkpoint signature fails and the server's reason; then the entries and checkpoints checked. A refusal by the server (the permission was withdrawn since sign-in) is shown in the modal.

## Testing

- `update` unit tests in each module (`cargo test -p rustdrive-tui`), on plain state and messages.
- `tests/runtime.rs` drives the runtime on a headless Termite session and the fake remote: keys reach `update`, commands run on workers and the frame shows the result.
- Replay tests per screen (`tests/replay_<screen>.rs`) compare styled-frame snapshots in `tests/snapshots/<screen>/`. Accept reviewed changes with `TERMITE_UPDATE_SNAPSHOTS=1`; with `CI` set a missing snapshot fails instead of being recorded.
- The HTTP side of the remote (`src/remote/http/<area>.rs`) is tested against the real `/v1` router over the application's fakes, served in process.
- `tests/keys_doc.rs` checks that the key-bindings table above equals the command palette's listing.
- `tests/termite_pin.rs` checks that `Cargo.lock`, `crates/tui/TERMITE_LICENSE.md` and this document name the same Termite tag, commit and license.

`crates/tui` is a workspace member, so `ci.yml` runs all of these. `.github/workflows/tui.yml` adds release builds of `rustdrive` without the feature (its `--help` must not list `tui`) and with `--features tui` (it must), plus the binary's `tui_feature` test in both configurations. Its `termite-free` job runs `cargo tree` to check that the default `rustdrive` build and, once it exists, `rustdrive-cli` resolve no Termite crate, directly or transitively (task 1.4); `scripts/check_dependency_direction.py` also refuses a direct dependency of `rustdrive-cli` on Termite or `rustdrive-tui`.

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
