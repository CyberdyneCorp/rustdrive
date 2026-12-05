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

## Preview and sharing

`p` opens the preview of the node selected in the browser, `s` its share modal; `Esc` closes either.

The preview shows a text or Markdown file's content up to 256 KiB (decision D-4c.7 C9), Markdown rendered with Termite's Markdown widget (headings, lists, code blocks), then the file's metadata namespaces as indented JSON and its annotations. A file counts as text by its MIME type (`text/*`, JSON, XML, YAML, TOML) or its extension; content that turns out not to be UTF-8 is treated as binary. Binary files, text over the limit, folders and shortcuts show metadata and annotations only, and their content is never downloaded. The details come from `GET /v1/files/{id}?fields=id,name,kind,mimeType,size,metadata`, the text from a ranged `GET /v1/files/{id}/content`, the annotations from `GET /v1/files/{id}/annotations`. The content is an excerpt: the first 10 rows of the text (then how many lines follow) or of the rendered Markdown, with long lines cut at the terminal's width; the preview does not scroll. Annotations that cannot be listed (a denial or an outage) show as `annotations unavailable: <error>` in their place, and the rest of the preview still shows.

The share modal lists the node's grants (inherited ones marked), share links and, on folders, file requests, above one form. The form's first row picks what it does: add a user, group or org grant (subject type, subject, role), remove a direct grant, create a share link (role, expiry in days, password, download cap), revoke a link, create a file request (title, expiry in days) or close one; the last two only on folders. `Tab` and `Shift+Tab` move between rows, `Space` changes a choice, characters type into text fields (the password masked) and `Enter` submits. A field the form refuses (a missing subject, a count that is not a whole number above 0, an expiry over 36500 days) and every server error are shown inline under the form, which keeps what was typed; a denied share (403) changes nothing. A created link or file request shows its URL once, the only time the server returns it; `Enter` copies it to the clipboard (OSC 52, so it reaches the local clipboard over SSH too, where the terminal allows it) and `Tab` returns to the form. Copying is a `Cmd::Copy` the runtime carries out on the UI thread, since only the Termite session can write the clipboard.

## Key bindings

The full table, generated from `src/keys.rs` and equal to the command palette's list, is added with the command palette.

## Testing

- `update` unit tests in each module (`cargo test -p rustdrive-tui`), on plain state and messages.
- `tests/runtime.rs` drives the runtime on a headless Termite session and the fake remote: keys reach `update`, commands run on workers and the frame shows the result.
- Replay tests per screen (`tests/replay_<screen>.rs`) compare styled-frame snapshots in `tests/snapshots/<screen>/`. Accept reviewed changes with `TERMITE_UPDATE_SNAPSHOTS=1`; with `CI` set a missing snapshot fails instead of being recorded.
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
