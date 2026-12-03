# Proposal: Phase 4c — Termite TUI

Roadmap: phase 4 of [ROADMAP.md](../../../ROADMAP.md). Phase 4 runs as three parallel changes: 4a (S3 + WebDAV), 4b (MCP + CLI) and 4c (this one, TUI). 4c reuses the client crate and auth module from 4b, so it starts on those once they merge. Phase 5 does not depend on 4c.

**Gate: the Termite license.** Termite has no license file or license field today. Until its maintainer adds a license, or gives written permission, the TUI crate stays out of release builds. Development and CI run behind a feature flag. This gate is part of the phase-4c exit criteria.

## Why

Terminal users want more than one-shot CLI commands: browsing, queued transfers, previews, sharing dialogs and a live activity feed in one screen, including over SSH. Termite provides trees, tables, forms, Markdown, logs, modals and a command palette, with a retained view model that is easy to test with snapshots (D10).

## What Changes

- Add `rustdrive tui`, built on Termite and pinned to a git revision, with these screens:
  - Two-pane browser (local ↔ remote) with vim keys.
  - Upload/download queue with progress.
  - Preview: text, Markdown, metadata JSON, annotations.
  - Share dialog, link and file-request forms.
  - Search (`/`) and command palette (`:`).
  - Activity feed and notifications, from the change feed.
  - Admin: audit verify.
- Views are pure functions of an app state struct. All I/O goes through `crates/client` on Termite workers.
- Add UI tests with Termite replay and styled-frame snapshots in CI.
- Add a release-build guard: the `tui` cargo feature is off in release profiles, and CI fails a release build that enables it while no license record (`crates/tui/TERMITE_LICENSE.md`) is checked in.

## Non-goals

- Live updates over SSE. The activity feed and queue refresh poll the change feed until phase 5 adds `/v1/changes/watch`; then the TUI switches to it.
- Admin screens for hooks and webhook deliveries → phase 5. IPFS/Arweave/publish actions → phase 6.
- Termite's browser transport (web admin console) → backlog.
- Any Termite dependency in the plain CLI (D10).

## Capabilities

### New Capabilities

- `tui`: the interactive terminal UI: screens, key bindings, transfer queue, previews, sharing forms, search, activity feed, admin audit verify, and its build gating.

### Modified Capabilities

None. Earlier-phase capabilities are not archived yet; this change only adds new ones.

## Impact

- New crate `crates/tui`. Depends on `termite-tui` (git dependency at a pinned revision) and `crates/client`.
- `bin/rustdrive` gains the `tui` subcommand behind the `tui` cargo feature.
- CI: TUI snapshot tests; a release-guard job; a `cargo tree` check that `crates/cli` has no Termite dependency (shared with 4b).
- Release process: the release checklist records the Termite license status and the pinned revision.
