# Proposal: Phase 4c — Termite TUI

Roadmap: phase 4 of [ROADMAP.md](../../../ROADMAP.md). Phase 4 runs as three parallel changes: 4a (S3 + WebDAV), 4b (MCP + CLI) and 4c (this one, TUI). 4c reuses the client crate and auth module from 4b, so it starts on those once they merge. Phase 5 does not depend on 4c.

**Termite license: resolved.** Termite is public at https://github.com/vanedaltro/termite and dual-licensed `MIT OR Apache-2.0` (workspace `license` field, `LICENSE-MIT` and `LICENSE-APACHE` at the root), confirmed by the project owner. It has tagged releases; this change pins `termite-tui` 0.2.0 at tag `v0.2.0` (commit `e21df833c4b95da08bbe3c06c5b20b4cd5487ff8`). Release builds may include the TUI.

## Why

Terminal users want more than one-shot CLI commands: browsing, queued transfers, previews, sharing dialogs and a live activity feed in one screen, including over SSH. Termite provides trees, tables, forms, Markdown, logs, modals and a command palette, with a retained view model that is easy to test with snapshots (D10).

## What Changes

- Add `rustdrive tui`, built on Termite and pinned to tag `v0.2.0` and its commit, with these screens:
  - Two-pane browser (local ↔ remote) with vim keys.
  - Upload/download queue with progress.
  - Preview: text, Markdown, metadata JSON, annotations.
  - Share dialog, link and file-request forms.
  - Search (`/`) and command palette (`:`).
  - Activity feed and notifications, from the change feed.
  - Admin: audit verify.
- Views are pure functions of an app state struct. All I/O goes through `crates/client` on Termite workers.
- Add UI tests with Termite replay and styled-frame snapshots in CI.
- Put the TUI behind a `tui` cargo feature of `bin/rustdrive`, off by default so server and CLI-only builds carry no Termite dependencies; release builds may enable it.
- Check in `crates/tui/TERMITE_LICENSE.md` as the reviewed license record (SPDX id, upstream repository, tag, commit).

## Non-goals

- Live updates over SSE. The activity feed and queue refresh poll the change feed until phase 5 adds `/v1/changes/watch`; then the TUI switches to it.
- Admin screens for hooks and webhook deliveries → phase 5. IPFS/Arweave/publish actions → phase 6.
- Termite's browser transport (web admin console) → backlog.
- Any Termite dependency in the plain CLI (D10).

## Capabilities

### New Capabilities

- `tui`: the interactive terminal UI: screens, key bindings, transfer queue, previews, sharing forms, search, activity feed, admin audit verify, and its feature flag and dependency pinning.

### Modified Capabilities

None. Earlier-phase capabilities are not archived yet; this change only adds new ones.

## Impact

- New crate `crates/tui`. Depends on `termite-tui` (git dependency at tag `v0.2.0`, commit `e21df83`) and `crates/client`.
- `bin/rustdrive` gains the `tui` subcommand behind the `tui` cargo feature.
- CI: TUI snapshot tests; a release build with `--features tui`; a `cargo tree` check that `crates/cli` has no Termite dependency (shared with 4b).
- Release process: the release checklist records the pinned Termite tag, commit and license.
