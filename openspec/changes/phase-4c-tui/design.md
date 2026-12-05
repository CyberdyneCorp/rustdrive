# Design: Phase 4c — Termite TUI

## Context

D10 puts the TUI on Termite and keeps the plain CLI on clap only. Termite is young: there is no license file or license field, no tagged releases, and it is not on crates.io (`publish = false`). 4b delivers `crates/client`, with device-flow auth and a token store. The change feed is cursor-polling until phase 5 adds SSE.

## Goals / Non-Goals

**Goals:**
- A TUI covering browse, transfer, preview, share, search, activity and audit verify, on the shared client crate.
- Views that are pure functions of state, so screens are snapshot-tested and a Termite upgrade touches as little code as possible.
- A hard, automated gate that keeps the TUI out of release builds until the license is resolved.

**Non-Goals:**
- SSE live updates (phase 5), hooks/webhooks admin (phase 5), IPFS/Arweave/publish (phase 6), browser transport (backlog).

## Decisions

### D-4c.1 Elm-style architecture over Termite (D10)
- `State` struct + `Msg` enum + `fn update(&mut State, Msg) -> Vec<Cmd>` + `fn view(&State) -> Node`. `view` has no I/O and no clock; `update` is plain Rust and unit-tested without Termite.
- `Cmd`s run on Termite workers and call `crates/client`. Results come back as `Msg`s. No screen calls HTTP directly.
- Termite-specific code is limited to `view` functions and a thin runtime adapter, so an API break in Termite stays in those files.

### D-4c.2 Termite pinned by git revision
`termite-tui = { git = "...", rev = "<sha>", package = "termite-tui" }` in `crates/tui/Cargo.toml` only. Upgrades are deliberate PRs that bump `rev` and update snapshots. `docs/tui.md` records the revision and the reason for each bump.

### D-4c.3 Feature flag and release guard
- `bin/rustdrive` has a `tui` feature, off by default. The `tui` subcommand exists only with the feature on.
- `build.rs` in `bin/rustdrive` (D-4c.7 C4): when the `tui` feature is on, the profile is `release` and the license record `crates/tui/TERMITE_LICENSE.md` does not exist, it fails the build with a message naming the license gate. The record is a reviewed file (license, SPDX id, upstream commit), so opening the gate is a code-reviewed change, not an environment toggle. CI release jobs build with default features. A dedicated job checks that `--features tui --release` fails while the record is absent.
- The record is added only once `docs/tui.md` records the Termite license (SPDX ID and commit) or a link to written permission. The ROADMAP follow-up action tracks it.

### D-4c.4 Transfers and resume
The queue reuses `crates/client`'s tus upload resume cache from 4b, so a TUI restart and a CLI rerun resume the same way. Downloads resume with Range requests. Progress events flow as `Msg::Progress`.

### D-4c.5 Activity feed by polling until phase 5
A worker polls `GET /v1/changes` through 4b's follower in `crates/client`, with the same backoff as `changes --follow`, persists its own cursor under `~/.local/state/rustdrive/` (D-4c.7 C10), and maps events to feed rows. In phase 5 the worker switches to `/v1/changes/watch` and the view does not change.

### D-4c.6 Tests
- `update` unit tests for each screen's state transitions.
- Termite replay tests: scripted key input → styled-frame snapshots, checked into `crates/tui/tests/snapshots/`. They run on a fake client (the `remote::Remote` trait in `crates/tui`, D-4c.7 C3) so CI needs no server.
- One end-to-end smoke test against compose: log in, upload a file and see it in the remote pane.

### D-4c.7 Decisions taken before wave 1 (C1–C10)

4c runs in parallel with 4a and 4b and builds on 4b's client work, and D-4c.3 kept a leftover of the environment-variable gate that the decision log replaced. These decisions, recorded in [streams.md](streams.md) section 0, settle that; where this table refines D-4c.1 to D-4c.6, this table wins.

| # | Decision |
| --- | --- |
| C1 | 4c adds no table; migrations 0780–0799 are reserved for it (4a 0700–0749, 4b 0750–0779) |
| C2 | Wave 1 needs nothing from 4b. Wave 2 starts once 4b's `GET /v1/me` and its `crates/client` `auth`, `resume` and `follow` modules have merged. 4c never edits `crates/client` or `crates/cli` |
| C3 | The fake client is a `remote::Remote` trait in `crates/tui`, implemented over `rustdrive_client::Client` (one file per area) and by a fake for tests |
| C4 | The release guard is `crates/bin/rustdrive/build.rs`: it fails when the `tui` feature is on, the profile is `release` and `crates/tui/TERMITE_LICENSE.md` is absent. A build script in `crates/tui` could not see the binary's feature and would fail any release build of the workspace. No environment variable opens the gate |
| C5 | `crates/tui` is a workspace member, so the existing workspace test job runs its `update` and replay tests; `.github/workflows/tui.yml` holds the release-guard job, the default release build check and the compose smoke test |
| C6 | Wave 1 writes the root `State`, `Msg`, `update` and `view` with one module per screen, the `Cmd` runner and the key-binding table; screen streams edit only their modules |
| C7 | Snapshots are per screen (`crates/tui/tests/snapshots/<screen>/`) and replay tests per screen (`tests/replay_<screen>.rs`) |
| C8 | Admin actions are shown according to the permissions of `GET /v1/me`; the server still enforces them |
| C9 | Text and Markdown previews are limited to 256 KiB; other files show metadata and annotations only |
| C10 | The activity feed keeps its own cursor file (`cursor-<tenant>-tui`), separate from `rustdrive changes --follow` |

## Risks / Trade-offs

| Risk (register, phase 4) | Mitigation in this change |
| --- | --- |
| Termite has no license file or license field | `tui` feature off by default; `build.rs` release guard keyed on a checked-in license record; CI job proves the guard; license recorded in `docs/tui.md` before the gate opens |
| Termite: no tagged releases, not on crates.io, young project | Git dependency pinned to a revision; deliberate upgrade PRs; views as pure functions of state; Termite code limited to views and runtime adapter; CLI independent of Termite (4b check) |
| The license never arrives | The TUI stays a dev-only build; the CLI covers every function. Fallback: port the views to ratatui behind the same `State`/`update`, which stays untouched |
| Snapshot churn on Termite upgrades | Upgrades are isolated PRs whose only diff is snapshots plus adapter fixes |
