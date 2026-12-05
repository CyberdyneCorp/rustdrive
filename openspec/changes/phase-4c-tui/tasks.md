# Tasks

## 1. Crate setup and Termite pin

- [x] 1.1 Check in `crates/tui/TERMITE_LICENSE.md` (SPDX `MIT OR Apache-2.0`, https://github.com/vanedaltro/termite, tag `v0.2.0`, commit `e21df833c4b95da08bbe3c06c5b20b4cd5487ff8`) and record the pinned revision and license in `docs/tui.md`; verify both name the commit that `Cargo.lock` resolves
- [x] 1.2 Create `crates/tui` with `termite-tui = { git = "https://github.com/vanedaltro/termite", tag = "v0.2.0" }`, and add the `tui` feature (off by default) to `bin/rustdrive`; verify `cargo build --release` produces a binary with no `tui` subcommand
- [x] 1.3 Add the release build with `--features tui` to `.github/workflows/tui.yml`; verify `cargo build --release -p rustdrive --features tui` succeeds in CI and the binary lists `tui` in `--help`
- [x] 1.4 Confirm the 4b CI check (`cargo tree` shows no Termite under `crates/cli`) also covers this change; verify it is green with `crates/tui` in the workspace

## 2. App architecture and login

- [x] 2.1 Implement `State`, `Msg`, `update`, the `Cmd` runner on Termite workers and a fake-client trait; verify `update` unit tests for navigation and error states
- [ ] 2.2 Implement launch with stored tokens and an in-UI device-flow login screen; verify replay snapshots for the logged-in start and the login screen

## 3. Screens

- [ ] 3.1 Two-pane browser with vim keys, Tab focus and readable-only remote listing; verify replay snapshots for navigation and an `update` test that unreadable nodes from the fake client are not shown
- [ ] 3.2 Transfer queue with progress, pause, resume, cancel and restart resume through the shared tus cache; verify `update` tests for each state and an end-to-end smoke test against compose that restarts mid-upload
- [ ] 3.3 Preview of text, Markdown, metadata JSON and annotations with a size limit; verify replay snapshots for Markdown and binary files
- [ ] 3.4 Share, link and file-request modal forms with inline server errors; verify replay snapshots including the permission-denied case
- [ ] 3.5 Search (`/`) and command palette (`:`) with every action listed with its binding; verify replay tests that the palette opens the share form, and that audit verify is hidden for non-admins
- [ ] 3.6 Activity feed polling the change feed with a persisted cursor, including file-request notifications; verify an `update` test for resume without gaps and a replay snapshot of a notification
- [ ] 3.7 Admin audit-verify modal; verify a replay snapshot showing a failure at a given seq
- [ ] 3.8 Document key bindings and screens in `docs/tui.md`; verify the bindings table matches the command palette output in a test

## 4. Exit gate

- [ ] 4.1 Re-check the phase-4c exit gate from ROADMAP.md: replay snapshot tests pass in CI, and `crates/tui/TERMITE_LICENSE.md` and `docs/tui.md` name the tag, commit and license that `Cargo.lock` pins
- [ ] 4.2 Run `openspec validate --all --strict`, `cargo clippy -D warnings --features tui` and `cargo test --features tui`; verify all are green
