# Design: Phase 4c — Termite TUI

## Context

D10 puts the TUI on Termite and keeps the plain CLI on clap only. Termite is young but public at https://github.com/vanedaltro/termite, dual-licensed `MIT OR Apache-2.0` (workspace `license` field, `LICENSE-MIT`, `LICENSE-APACHE`; confirmed by the project owner), with tagged releases `v0.1.0` and `v0.2.0`. The crate `termite-tui` 0.2.0 lives at `crates/termite` in that workspace and is not on crates.io, so it is a git dependency. 4b delivers `crates/client`, with device-flow auth and a token store. The change feed is cursor-polling until phase 5 adds SSE.

## Goals / Non-Goals

**Goals:**
- A TUI covering browse, transfer, preview, share, search, activity and audit verify, on the shared client crate.
- Views that are pure functions of state, so screens are snapshot-tested and a Termite upgrade touches as little code as possible.
- Termite pinned to a reviewed tag and commit, with its license recorded in the repository.

**Non-Goals:**
- SSE live updates (phase 5), hooks/webhooks admin (phase 5), IPFS/Arweave/publish (phase 6), browser transport (backlog).

## Decisions

### D-4c.1 Elm-style architecture over Termite (D10)
- `State` struct + `Msg` enum + `fn update(&mut State, Msg) -> Vec<Cmd>` + `fn view(&State) -> Node`. `view` has no I/O and no clock; `update` is plain Rust and unit-tested without Termite.
- `Cmd`s run on Termite workers and call `crates/client`. Results come back as `Msg`s. No screen calls HTTP directly.
- Termite-specific code is limited to `view` functions and a thin runtime adapter, so an API break in Termite stays in those files.

### D-4c.2 Termite pinned by tag and commit
`termite-tui = { git = "https://github.com/vanedaltro/termite", tag = "v0.2.0" }` in `crates/tui/Cargo.toml` only; `Cargo.lock` pins the tag's commit `e21df833c4b95da08bbe3c06c5b20b4cd5487ff8`. Upgrades are deliberate PRs that bump the tag, check that the license is unchanged and update snapshots. `docs/tui.md` and `crates/tui/TERMITE_LICENSE.md` record the tag, the commit and the reason for each bump.

### D-4c.3 Feature flag and license record
- `bin/rustdrive` has a `tui` feature, off by default. The `tui` subcommand exists only with the feature on. The flag stays because the same binary serves the server and worker roles and the CLI: default builds (container images, CLI-only builds) stay free of Termite's dependency tree and size. It is no longer a license gate: release builds may enable it, and the release CLI artifacts are built with `--features tui`.
- `crates/tui/TERMITE_LICENSE.md` is the reviewed license record: SPDX id `MIT OR Apache-2.0`, upstream repository, tag and commit. It is checked in with the dependency, and `docs/tui.md` records the same pinned revision and license.

### D-4c.4 Transfers and resume
The queue reuses `crates/client`'s tus upload resume cache from 4b, so a TUI restart and a CLI rerun resume the same way. Downloads resume with Range requests. Progress events flow as `Msg::Progress`.

### D-4c.5 Activity feed by polling until phase 5
A worker polls `GET /v1/changes` through 4b's follower in `crates/client`, with the same backoff as `changes --follow`, persists its own cursor under `~/.local/state/rustdrive/` (D-4c.7 C10), and maps events to feed rows. In phase 5 the worker switches to `/v1/changes/watch` and the view does not change.

### D-4c.6 Tests
- `update` unit tests for each screen's state transitions.
- Termite replay tests: scripted key input → styled-frame snapshots, checked into `crates/tui/tests/snapshots/`. They run on a fake client (the `remote::Remote` trait in `crates/tui`, D-4c.7 C3) so CI needs no server.
- One end-to-end smoke test against a served node: upload a file, restart mid-upload, resume and see it in the remote pane (it starts from a stored session; the in-UI sign-in is tested against a mock issuer, D-4c.7 C12).

### D-4c.7 Decisions taken before wave 1 (C1–C11) and wave-2 amendments (C12–C13)

4c runs in parallel with 4a and 4b and builds on 4b's client work. These decisions, recorded in [streams.md](streams.md) section 0, settle the open points; where this table refines D-4c.1 to D-4c.6, this table wins.

| # | Decision |
| --- | --- |
| C1 | 4c adds no table; migrations 0780–0799 are reserved for it (4a 0700–0749, 4b 0750–0779) |
| C2 | Wave 1 needs nothing from 4b. Wave 2 starts once 4b's `GET /v1/me` and its `crates/client` `auth`, `resume` and `follow` modules have merged. 4c never edits `crates/client` or `crates/cli` |
| C3 | The fake client is a `remote::Remote` trait in `crates/tui`, implemented over `rustdrive_client::Client` (one file per area) and by a fake for tests |
| C4 | No release guard: Termite is `MIT OR Apache-2.0`, so the `build.rs` guard, its CI job and the dev-only fallback are dropped. W1-CORE checks in `crates/tui/TERMITE_LICENSE.md` (SPDX id, upstream repository, tag `v0.2.0`, commit `e21df83`) with the dependency |
| C5 | `crates/tui` is a workspace member, so the existing workspace test job runs its `update` and replay tests; `.github/workflows/tui.yml` holds the release build checks (default features without `tui`, `--features tui` with it) and the compose smoke test |
| C6 | Wave 1 writes the root `State`, `Msg`, `update` and `view` with one module per screen, the `Cmd` runner and the key-binding table; screen streams edit only their modules |
| C7 | Snapshots are per screen (`crates/tui/tests/snapshots/<screen>/`) and replay tests per screen (`tests/replay_<screen>.rs`) |
| C8 | Admin actions are shown according to the permissions of `GET /v1/me`; the server still enforces them |
| C9 | Text and Markdown previews are limited to 256 KiB; other files show metadata and annotations only |
| C10 | The activity feed keeps its own cursor file (`cursor-<tenant>-tui`), separate from `rustdrive changes --follow` |
| C11 | The `tui` feature stays off by default only to keep server and CLI-only builds free of Termite's dependencies; release builds may enable it (D-4c.3) |
| C12 | Amended in wave 2 (W2-SHELL review). The smoke test of `tui.yml` runs against a served `api,worker` node with the `test_issuer` example and starts from a stored session, because the device grant needs a person to approve the code in a browser. The in-UI sign-in is covered without compose: the HTTP remote's device flow runs against a mock issuer (discovery, device authorization, token endpoint) and is checked to save the session where `rustdrive login` does and to sign in; the login screen runs on the fake |
| C13 | Amended in wave 2 (W2-SHELL review). The REST listing does not say whether a node is shared, and asking per row would cost one permission lookup each, so the HTTP remote leaves the shared marker off until the listing reports it (a server change outside 4c); the fake sets it, so the browser's marker and its snapshots are ready |

## Risks / Trade-offs

| Risk (register, phase 4) | Mitigation in this change |
| --- | --- |
| Termite: young project, not on crates.io | Git dependency pinned to tag `v0.2.0` and its commit; license recorded in `crates/tui/TERMITE_LICENSE.md` and re-checked on each upgrade; views as pure functions of state; Termite code limited to views and runtime adapter; CLI independent of Termite (4b check) |
| Snapshot churn on Termite upgrades | Upgrades are isolated PRs whose only diff is snapshots plus adapter fixes |
