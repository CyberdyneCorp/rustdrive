# Phase 4c (Termite TUI): parallel work-stream plan

Written while phase 3 is being implemented (main `e07efb5`). Phase 4c starts once phase 3's exit gate has passed, in parallel with 4a (`phase-4a-s3-webdav`) and 4b (`phase-4b-mcp-cli`). Its first wave needs nothing from 4b; its second wave builds on 4b's client auth, resume cache, change-feed follower and `GET /v1/me`. The phase-4 shared-file plan and merge rules are canonical in [4a's streams.md, section 1.2](../phase-4a-s3-webdav/streams.md#12-phase-4-shared-files-canonical-for-4a-4b-and-4c); section 1.2 below lists 4c's part of it.

## 0. Decisions taken before wave 1

W1-CORE writes these into `design.md` (D-4c.7). Every other stream treats them as fixed. C12 and C13 are amendments recorded after the W2-SHELL review.

| # | Decision |
|---|---|
| C1 | **Migrations**: none. 0780–0799 are reserved for 4c so a late need never collides with 4a (0700–0749) or 4b (0750–0779). |
| C2 | **Dependency on 4b.** Wave 1 uses only the existing `rustdrive_client::Client`. Wave 2 starts once 4b's W1-CORE (`GET /v1/me`) and W1-CLIENT (`auth`, `resume`, `follow` in `crates/client`, 4b C10 and C12) have merged. 4c never edits `crates/client` or `crates/cli`. |
| C3 | **The fake client is a trait in `crates/tui`**, not in `crates/client` (owned by 4b): `remote::Remote`, an async trait with the calls the screens make. `remote/http/<area>.rs` implements it over `rustdrive_client::Client`, one file per area, each owned by the stream of that area; `remote/fake.rs` (W1-CORE, extended by each stream in its own `fake/<area>.rs`) serves replay and `update` tests. |
| C4 | **No release guard.** Termite is public and dual-licensed `MIT OR Apache-2.0` (confirmed by the project owner), so the `build.rs` guard, its CI job and the dev-only fallback are dropped (decision log 2026-12-05). W1-CORE checks in `crates/tui/TERMITE_LICENSE.md` with the dependency: SPDX id, https://github.com/vanedaltro/termite, tag `v0.2.0`, commit `e21df833c4b95da08bbe3c06c5b20b4cd5487ff8`. |
| C5 | **`crates/tui` is a workspace member.** `cargo test --workspace` in `ci.yml` already runs its `update` and replay tests, so no new test job is needed; the Termite git dependency is pinned in `crates/tui/Cargo.toml` (tag) and `Cargo.lock` (commit). `.github/workflows/tui.yml` holds only what `ci.yml` cannot: `cargo build --release -p rustdrive` with `rustdrive --help` lacking `tui`, the same build with `--features tui` listing it, and the compose smoke test. |
| C6 | **App skeleton.** W1-CORE writes the root `State` (one sub-state per screen), `Msg` (one variant per screen wrapping its own message type), `update` dispatching to `screens::<name>::update`, `view` routing to `screens::<name>::view`, the `Cmd` runner on Termite workers and the key-binding table (`keys.rs`: action, binding, screen, required permission) that the palette and `docs/tui.md` read. Screen streams edit only their screen modules. |
| C7 | **Snapshots** live in `crates/tui/tests/snapshots/<screen>/`, replay tests in `crates/tui/tests/replay_<screen>.rs`, one directory and one file per screen, so streams never share a snapshot file. |
| C8 | **Admin gating** reads `permissions` from `GET /v1/me` (4b C9) once after login; the server still enforces `drive.admin.audit`. |
| C9 | **Preview limits**: text and Markdown up to 256 KiB (the MCP default), rendered with Termite's Markdown widget; anything else shows metadata (`GET /v1/files/{id}?fields=metadata`) and annotations only. |
| C10 | **Activity feed** uses 4b's `follow` helper with its own cursor file (`cursor-<tenant>-tui`), so the CLI's `changes --follow` and the TUI never move each other's cursor. |
| C11 | **The `tui` feature stays, off by default**, only so server and CLI-only builds of the shared binary carry no Termite dependencies. It is not a license gate: release builds may enable it, and the release CLI artifacts do. |
| C12 | *Wave-2 amendment.* **The compose smoke test starts from a stored session**: the device grant needs a person to approve the code, so `e2e_smoke.rs` seeds the session `rustdrive login` would store and covers upload, restart and resume. The in-UI sign-in (`HttpRemote` device flow, session saved to the store, signed in afterwards) is tested against a mock issuer in `remote/http/auth.rs`. |
| C13 | *Wave-2 amendment.* **The shared marker waits for the listing**: `GET /v1/files` does not report sharing and a lookup per row is too costly, so the HTTP remote leaves the marker off; the browser and the fake already carry it. |

## 1. Conventions and file ownership

### 1.1 Within phase 4c

The phase 1–3 conventions hold; branches are `p4c/wN-<key>`, merged `--no-ff` into `p4c/wave-N`. Views are pure functions of `State` (D-4c.1); Termite types appear only in `view` functions and `runtime.rs`.

| Area | Files |
|---|---|
| Core (W1-CORE) | `crates/tui/{Cargo.toml,README.md}`, `src/{lib,app,state,msg,update,view,runtime,cmd,keys}.rs`, `src/remote/{mod,fake}.rs`, `crates/tui/TERMITE_LICENSE.md`, `docs/tui.md` (pinned revision and license), `.github/workflows/tui.yml` |
| Shell (W2-SHELL) | `src/screens/{login,browser,queue}.rs`, `src/remote/http/{auth,files,transfers}.rs`, `src/remote/fake/{auth,files,transfers}.rs` |
| Content (W2-CONTENT) | `src/screens/{preview,share}.rs`, `src/remote/http/{content,sharing}.rs`, `src/remote/fake/{content,sharing}.rs` |
| Palette (W2-PALETTE) | `src/screens/{search,palette,activity,audit}.rs`, `src/remote/http/{search,feed,admin}.rs`, `src/remote/fake/{search,feed,admin}.rs`, the key-binding section of `docs/tui.md` |

### 1.2 4c's part of the phase-4 shared files

Only 4c W1-CORE edits these, with append-only hunks, after 4a and 4b W1-CORE per the merge rules in 4a section 1.2: `Cargo.toml` (member `crates/tui`; Termite is **not** a workspace dependency, D-4c.2), `Cargo.lock`, `crates/bin/rustdrive/Cargo.toml` (optional `rustdrive-tui`, feature `tui`), `main.rs` (`#[cfg(feature = "tui")] Tui` variant, rebased on 4b's flattened `ClientCommand`), `scripts/check_dependency_direction.py` (`rustdrive-tui` → `rustdrive-client` only). 4c touches no `config.rs`, wiring, routes, OpenAPI document or `docs/operations.md`: the TUI is a client. The exit gate edits `ROADMAP.md` (4c row) only.

## 2. Waves and streams

### Wave 1: crate, Termite pin and app core (1 stream)

**W1-CORE** (critical path; branch `p4c/w1-core`)
- Tasks: 1.1, 1.2, 1.3, 1.4, 2.1; the decisions above written into `design.md`.
- Owns the core files of section 1.1 and the shared-file hunks of section 1.2.
- Verify: `TERMITE_LICENSE.md` and `docs/tui.md` name `MIT OR Apache-2.0`, tag `v0.2.0` and the commit `Cargo.lock` resolves (1.1); `cargo build --release -p rustdrive` gives a binary whose `--help` has no `tui` (1.2); the `tui.yml` job builds `cargo build --release -p rustdrive --features tui` and its `--help` lists `tui` (1.3); 4b's `termite-free` job is green with `crates/tui` in the workspace (1.4; W1-CORE merges after 4b W1-CLIENT, which adds the job); `update` unit tests for navigation and error states on the fake remote (2.1); clippy, dependency direction.
- Risk: Termite is pre-1.0, so minor releases may break its API. Keep it inside `runtime.rs` and the `view` functions, and pin the tag and commit in this PR.

### Wave 2: screens (3 streams, parallel; starts after 4b W1-CORE and W1-CLIENT merged)

| Stream | Branch | Tasks | Owns exclusively | Verify | Risks |
|---|---|---|---|---|---|
| **W2-SHELL** | `p4c/w2-shell` | 2.2, 3.1, 3.2 | Shell files of section 1.1; `tests/replay_{login,browser,queue}.rs`, `tests/snapshots/{login,browser,queue}/`; `tests/e2e_smoke.rs` and its step in `tui.yml` | Replay snapshots: logged-in start on the personal drive, login screen with URL and code, no token on screen (2.2); vim navigation, Tab focus, `update` test that unreadable nodes from the fake are absent (3.1); `update` tests for queued, running, paused, failed (write denied), done; compose smoke: log in, upload, restart mid-upload, resume from the server offset through 4b's resume cache (3.2) | The shared resume cache means a CLI run and the TUI can race on one upload; the cache entry is the tus URL, and tus `PATCH` offsets make the loser fail cleanly |
| **W2-CONTENT** | `p4c/w2-content` | 3.3, 3.4 | Content files of section 1.1; `tests/replay_{preview,share}.rs`, `tests/snapshots/{preview,share}/` | Snapshots for a Markdown file (headings, lists, code) and a binary file (metadata and annotations only, C9) (3.3); link form showing URL and copy action, permission-denied shown inline with nothing added (3.4) | — |
| **W2-PALETTE** | `p4c/w2-palette` | 3.5, 3.6, 3.7, 3.8 | Palette files of section 1.1; `tests/replay_{search,palette,activity,audit}.rs`, `tests/snapshots/{search,palette,activity,audit}/`; `tests/keys_doc.rs` | Palette `:share` opens the share form for the selected node, audit verify absent for a non-admin `me` (3.5); `update` test resuming the feed without gaps, snapshot of a `file_request.upload_received` notification (3.6); audit modal showing a failure at a given sequence (3.7); the bindings table in `docs/tui.md` equals the palette's output (3.8) | Opening the share form from the palette needs W2-CONTENT's form: the palette emits `Msg::Share(Open)` from the skeleton, so the replay test passes on W1's stub and is rerun after W2-CONTENT merges |

### Wave 3: exit gate (1 stream)

- **W3-GATE** (`p4c/w3-gate`): tasks 4.1 and 4.2.
- Owns `ROADMAP.md` (4c row).
- Verify: replay snapshots green in CI, and `TERMITE_LICENSE.md` and `docs/tui.md` match the tag, commit and license pinned in `Cargo.lock` (4.1); `openspec validate --all --strict`, `cargo clippy -D warnings --features tui`, `cargo test --features tui` (4.2).

Critical path: W1-CORE → (4b W1-CLIENT) → W2-SHELL → W3-GATE; nothing waits on the Termite maintainer. Peak parallelism is 3 agents in wave 2.

## 3. External prerequisites

| Item | Tasks | What is needed |
|---|---|---|
| Termite repository and revision | 1.1, 1.2 | Resolved: https://github.com/vanedaltro/termite, tag `v0.2.0`, commit `e21df833c4b95da08bbe3c06c5b20b4cd5487ff8`, `MIT OR Apache-2.0`. CI needs network access to fetch it |
| 4b W1-CORE and W1-CLIENT merged | wave 2 | `GET /v1/me`; `crates/client` `auth`, `resume`, `follow` |
| Phase-3 exit gate | 3.3, 3.5 | Search (`GET /v1/files?q=`), metadata and annotations endpoints |
| Docker Desktop (local) | 3.2 | The compose stack for the end-to-end smoke test |

## 4. Design deltas found while planning

1. **D-4c.3 gated release builds on a Termite license that did not exist.** Termite is now public and `MIT OR Apache-2.0` with tagged releases, so the release guard and its fallback are dropped and the feature flag only keeps Termite out of server and CLI-only builds. Resolved by C4 and C11 (design text updated).
2. **D-4c.6 put the fake client in `crates/client`**, which 4b owns in phase 4 and which has no trait. Resolved by C3.
3. **The admin check had no source** for the caller's permissions. Resolved by C8 (4b's `GET /v1/me`).
4. **The activity feed and the CLI shared one cursor file** under the same path. Resolved by C10.
