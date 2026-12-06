# Phase 4b (MCP and CLI): parallel work-stream plan

Written while phase 3 is being implemented (main `e07efb5`). Phase 4b starts once phase 3's exit gate has passed, in parallel with 4a (`phase-4a-s3-webdav`) and 4c (`phase-4c-tui`). It maps `tasks.md` onto waves and streams the way `phase-3-metadata-search/streams.md` did and records where the design no longer matches the code. The phase-4 shared-file plan and merge rules are canonical in [4a's streams.md, section 1.2](../phase-4a-s3-webdav/streams.md#12-phase-4-shared-files-canonical-for-4a-4b-and-4c); section 1.2 below lists 4b's part of it.

## 0. Decisions taken before wave 1

W1-CORE writes these into `design.md` (D-4b.5) and the spec deltas. Every other stream treats them as fixed.

| # | Decision |
|---|---|
| C1 | **Migrations**: 4b needs no table. 0750–0779 are reserved for it (W1-CORE 0750–0759, wave-2 streams 0760–0774 in stream order, gate 0775–0779) so a late need never collides with 4a (0700–0749) or 4c (0780–0799). |
| C2 | **Stateless MCP.** rmcp's streamable-HTTP server runs with `stateful_mode: false` and JSON responses: no `Mcp-Session-Id`, no server-initiated messages (there is no push before phase 5). Any `mcp` node answers any request, so no session table and no sticky routing. |
| C3 | **MCP authentication.** `wiring/mcp.rs` builds a second `Authenticator` whose verifier checks `aud` = `mcp.audience` (default `rustdrive-mcp`, the `/mcp` resource of `deploy/pyloros/setup.py`) with the phase-1 JWKS verifier. The `mcp` role serves `/.well-known/oauth-protected-resource/mcp` (RFC 9728: `resource` = `mcp.resource_url`, `authorization_servers` = [`identity.issuer`], `scopes_supported`); a 401 carries `WWW-Authenticate: Bearer resource_metadata="…"`. An `rustdrive-api` token is 401. |
| C4 | **Scopes.** `Scope::Share` (`rustdrive:share`, already registered in Pyloros) joins the domain, so the claims mapper keeps it. MCP read tools need `rustdrive:read`, write tools `rustdrive:write`, sharing tools (`share`, `create_share_link`, `create_file_request`) `rustdrive:share`. REST routes keep their phase-2 scopes. The catalog (`mcp/src/catalog.rs`: name, required scope, `readOnlyHint` / `destructiveHint` / `idempotentHint`, input type) is written by W1-CORE; input schemas come from the Rust input types through `schemars`. |
| C5 | **Denials.** A call outside the token's scopes writes `mcp.tool_denied` (new `EventKind`, `Hidden`, audited: tool, required scope, reason) and answers a tool error; nothing else runs. ReBAC denials inside a tool are the use cases' own (`authz.denied`, 403 → tool error). |
| C6 | **Metadata writer.** MCP passes `MetadataWriter::User`. `hook.*` and `system.*` are refused by phase 3's rule; `s3.*` and `dav.*` by 4a's `MetadataWriter::Protocol` (4a C11), which lands in 4a W1-CORE before 4b wave 2 starts. |
| C7 | **`read_file`.** `mcp.read_chunk_bytes` (default 262,144) per call, cut back to a UTF-8 boundary, with `nextOffset`; a file above `mcp.read_max_file_bytes` (default 10 MiB) without an explicit range is refused. Text = MIME `text/*`, JSON, XML, YAML, Markdown, and the first segment decodes as UTF-8; anything else is a tool error with the file's metadata and no bytes. Reads go through `usecases/download` (segment-aligned decryption). |
| C8 | **Read tools reuse use cases and page tokens.** `search_files` calls phase 3's search use case (at most 50 per page); `list_folder` calls the listing use case; both return the phase-1 signed page token as the cursor, so `wiring/mcp.rs` passes the `PageTokens` signer. `get_changes` calls the change-feed use case (cursor polling). |
| C9 | **`GET /v1/me`** (new, `authentication` spec delta): `subject`, `tenantId`, `roles`, `permissions`, `scopes` of the caller. `rustdrive whoami` prints it, and 4c hides admin actions with it. W1-CORE adds the route, DTO, client method and OpenAPI entry. |
| C10 | **Login discovery and client auth.** The api router serves `/.well-known/oauth-protected-resource` (RFC 9728) naming `identity.issuer` and carrying `rustdrive_cli_client_id` from the new `identity.cli_client_id`; `rustdrive login --server URL` reads it (`--issuer` and `--client-id` override). The device grant (RFC 8628), refresh rotation and token revocation are hand-written over the workspace `reqwest` 0.13 in `crates/client/src/auth/**`: `openidconnect` would bring its own HTTP stack. `TokenStore`: `keyring`, else a 0600 file under `~/.config/rustdrive/`. |
| C11 | **The CLI is part of the `rustdrive` binary.** `crates/cli` exports a clap `ClientCommand` enum and `run(command, globals, io) -> ExitCode`; `main.rs` flattens it into `Command`. Client commands never load the server configuration and run on a current-thread runtime. Usage errors exit 2 (clap's default); the exit-code table is `crates/cli/src/exit.rs`. W1-CORE writes the whole command tree (argument structs, `--server`, `--json`) with handlers that exit 1 "not implemented"; wave-2 streams fill handler files. |
| C12 | **Shared client helpers for the TUI.** `crates/client/src/resume.rs` (tus resume cache in `~/.cache/rustdrive/uploads.json`, keyed by server, local path, size, mtime and SHA-256) and `crates/client/src/follow.rs` (change-feed polling with 1 s → 10 s backoff, cursor persisted in `~/.local/state/rustdrive/cursor-<tenant>[-<drive>]`, `410` surfaced as `CursorExpired`) are library code in `crates/client`, written by W1-CLIENT, so 4c's queue and activity feed reuse them (D-4c.4, D-4c.5). |
| C13 | **`sync` compares hashes kept in metadata.** The API exposes no plaintext SHA-256, so `sync` writes `{"sha256", "size"}` to the CLI-owned namespace `cli.sync` after each upload. A remote file of another size is changed; same size → one read of `cli.sync`; no `cli.sync` → changed (uploaded once, then stable). |
| C14 | **Test harnesses.** CLI end-to-end tests (`crates/cli/tests/e2e_<area>.rs`, one test target per file) call `rustdrive_cli::run` in process against a server started like `scripts/smoke/run.sh` (test issuer, `--role api,worker`) and skip without `RUSTDRIVE_TEST_SERVER`. `.github/workflows/cli.yml` runs `cargo test -p rustdrive-cli --tests` and `cargo test -p rustdrive-mcp --tests` with the server up, so a new test file needs no workflow edit; W3-GATE adds the `--require`d named steps that turn a skip into a failure. Device approval in tests uses the test issuer; against Pyloros, `deploy/pyloros/login.py`. MCP tool tests (`crates/interfaces/mcp/tests/**`) use rmcp's client against the in-process router on fakes, which they seed through the use cases; `cli.yml` runs them in process, then against a served `api,mcp` node the role's authentication (`crates/bin/rustdrive/tests/mcp_role.rs`) and one call of each tool kind through the real adapters (`mcp_tools_served.rs`: write, read, search, metadata, a resource, the scope gate, authorization). |
| C15 | **Termite check.** `cli.yml` job `termite-free`: `cargo tree -p rustdrive-cli -p rustdrive-client -e normal,build --prefix none` must contain no `termite` line (plain `cargo tree -i termite-tui` errors while Termite is absent from the lock file). A fixture branch proves the job fails. |

## 1. Conventions and file ownership

### 1.1 Within phase 4b

The phase 1–3 conventions hold (section 1 of 4a's plan); branches are `p4b/wN-<key>`, merged `--no-ff` into `p4b/wave-N`.

| Topic | Rule |
|---|---|
| New crate | `crates/interfaces/mcp` (`rustdrive-mcp`, on `rmcp`): depends on `application`, `domain` and `api-types` only. `crates/cli` already exists as an empty skeleton; it depends on `rustdrive-client`, `clap`, `indicatif` only. |
| MCP crate | `src/{lib,server,catalog,auth,metadata_doc}.rs` (W1-CORE); `src/gate.rs`, `src/tools/{search,list_folder,read_file,get_metadata,get_changes}.rs`, `src/resources.rs` (W2-MCP-READ); `src/tools/{upload,move_node,set_metadata,annotate,share,share_link,file_request}.rs` (W2-MCP-WRITE). |
| CLI crate | `src/{lib,args,exit,output,paths}.rs` (W1-CORE); `src/commands/{auth,ls,cp,mv,rm,meta,sync}.rs` (W2-CLI-FILES); `src/commands/{share,link,request,changes,audit}.rs` (W2-CLI-SHARE). |
| Client crate | `src/me.rs` (W1-CORE); `src/{auth/**,resume.rs,follow.rs}` (W1-CLIENT). |
| Binary | `bin/rustdrive/src/mcp.rs` (`run_mcp`) and `wiring/mcp.rs`, `config/mcp.rs` (W1-CORE). |
| CI | New `.github/workflows/cli.yml`, written once by W1-CLIENT with the jobs `termite-free`, `cli-e2e` and `mcp` (C14); wave-2 streams add test files only; W3-GATE adds the named steps and makes it required. `pyloros.yml` gains the `/mcp` contract step (W1-PYLOROS). |

### 1.2 4b's part of the phase-4 shared files

Only 4b W1-CORE edits these, with append-only hunks, after or before 4a W1-CORE per the merge rules in 4a section 1.2: `Cargo.toml` (member `crates/interfaces/mcp`; deps `rmcp`, `keyring`, `indicatif`, `schemars`), `Cargo.lock`, `crates/bin/rustdrive/Cargo.toml` (`rustdrive-mcp`, `rustdrive-cli`), `main.rs` (flattened `ClientCommand`), `roles.rs` and `runtime.rs` (`Mcp`), `config.rs` (`mcp`, `identity.cli_client_id`), `wiring/mod.rs` (`pub mod mcp;`), `domain/src/event.rs` (`mcp.tool_denied`), `domain/src/access.rs` (`Scope::Share`), `http/src/{routes/mod.rs,openapi.rs,lib.rs}` and `api-types/src/lib.rs` (`/v1/me`, the api's protected-resource metadata), `openapi/rustdrive.json` and `web/src/lib/api/generated/**` (regenerated), `crates/client/src/lib.rs`, `docs/operations.md`, `scripts/check_dependency_direction.py`. 4b changes no phase 1–3 use case, so no file 4a W1-CORE edits in `usecases/**` is touched.

Cross-change dependencies: 4b wave 2 starts after 4a W1-CORE merged (C6). 4c wave 2 waits for 4b W1-CORE and W1-CLIENT.

## 2. Waves and streams

### Wave 1: contracts, client auth and the Pyloros contract (3 streams)

**W1-CORE: MCP endpoint, catalog, CLI skeleton, `/v1/me`, shared files** (critical path; branch `p4b/w1-core`)
- Tasks: 2.1; the decisions above written into `design.md`; the 4b rows of 4a section 1.2.
- Owns: `crates/interfaces/mcp/**` skeleton with the catalog (C4) and the tool input types, every tool answering "not implemented"; `--role mcp` (`roles.rs`, `runtime.rs`, `mcp.rs`, `wiring/mcp.rs`, `config/mcp.rs`); the protected-resource documents (C3, C10); `Scope::Share`; `EventKind::McpToolDenied`; `GET /v1/me` (`routes/me.rs`, `api-types/src/me.rs`, `client/src/me.rs`); `crates/cli/src/{lib,args,exit,output,paths}.rs` and the `main.rs` flattening (C11); `crates/client/src/lib.rs` with the module lines and empty placeholder files for W1-CLIENT's `auth/mod.rs`, `resume.rs` and `follow.rs`; the shared-file hunks; `docs/operations.md` rows.
- Verify: unauthenticated `/mcp` → 401 with the metadata URL, metadata names Pyloros; an `rustdrive-api` token → 401; a `rustdrive-mcp` token reaches the tool list (2.1); `GET /v1/me` API tests; `rustdrive --help` lists the client commands and `rustdrive ls` exits 1 "not implemented"; `rustdrive serve --role mcp` starts; clippy, dependency direction, `openspec validate --strict`.
- Risk: the catalog and the command tree are the contract for four wave-2 streams. Review them before merging.

| Stream | Branch | Tasks | Owns exclusively | Verify | Risks |
|---|---|---|---|---|---|
| **W1-CLIENT** | `p4b/w1-client` | 1.1, 1.2; the library halves of 3.2 (resume cache) and 3.5 (follower), ticked by their CLI streams | `crates/client/src/{auth/**,resume.rs,follow.rs}` (bodies; W1-CORE creates the module lines); `crates/client/Cargo.toml` (its new dependencies, such as `keyring`; only this stream edits it in phase 4); `crates/client/tests/{auth,resume,follow}.rs` (mock OIDC server); `.github/workflows/cli.yml` with the `termite-free` job (C15) | Approve, deny, expired code, slow-down, refresh rotation, 0600 file store (1.1); `termite-free` fails on a fixture branch that adds the dependency (1.2); resume-cache and follower unit tests (backoff, cursor persistence, `410`) | Keychain absent on Linux CI: the file store is the tested path, the keychain store gets a unit test behind a mock |
| **W1-PYLOROS** | `p4b/w1-pyloros` | 2.7 | `tests/pyloros/test_mcp_resource.py`; its step in `.github/workflows/pyloros.yml`; `docs/pyloros.md` (MCP section) | Against the pinned Pyloros image: the `/mcp` resource exists with the four scopes, dynamic client registration with PKCE yields a token with `aud` `rustdrive-mcp`, and that token carries the organization role claims | Settles the open question of section 4 item 1 before wave 2; if role claims are missing, the fallback is decided before W2-MCP-READ starts |

### Wave 2: tools and commands (4 streams, parallel)

| Stream | Branch | Tasks | Owns exclusively | Verify | Risks |
|---|---|---|---|---|---|
| **W2-MCP-READ** | `p4b/w2-mcp-read` | 2.2, 2.3, 2.4, 2.6 | `mcp/src/gate.rs` (list filter + per-call check + `mcp.tool_denied`); `mcp/src/tools/{search,list_folder,read_file,get_metadata,get_changes}.rs`; `mcp/src/resources.rs`; `mcp/tests/{gate,read_tools,resources}.rs` | Read-only token lists exactly the five read tools; forced `upload_file` denied and audited (2.2); search hides an unreadable file, `list_folder` pages 500 children with a cursor (2.3); chunked read with `nextOffset`, binary refusal, size limit (2.4); hints in the tool list, unreadable `rustdrive://file/{id}` not found without the name (2.6) | Search depends on phase 3's search use case (section 3) |
| **W2-MCP-WRITE** | `p4b/w2-mcp-write` | 2.5 | `mcp/src/tools/{upload,move_node,set_metadata,annotate,share,share_link,file_request}.rs`; `mcp/tests/write_tools.rs` | Events and audit rows equal to the REST calls (`file.created` with the agent's user as actor); ReBAC-denied `move` changes nothing; `set_metadata` on `hook.exif`, `s3.tags`, `dav.props` fails and leaves them unchanged | Uses W1-CORE's gate stub until W2-MCP-READ merges; the per-call check is tested once W2-MCP-READ is in |
| **W2-CLI-FILES** | `p4b/w2-cli-files` | 3.1, 3.2, 3.4, 3.6 | `cli/src/commands/{auth,ls,cp,mv,rm,meta,sync}.rs`; `cli/tests/e2e_{auth,files,meta,sync}.rs` | Login via scripted approval, `whoami` prints user and tenant, not-logged-in exit 3, denied code (3.1); 2 GB upload interrupted and resumed, `mv` denied exit 4, `rm --permanent` without `--yes` non-interactive fails (3.2); `meta` round-trip from argument, file and stdin (3.4); dry run changes nothing, second run uploads nothing (3.6) | The 2 GB run needs disk and time on the runner: use a sparse file and a local server |
| **W2-CLI-SHARE** | `p4b/w2-cli-share` | 3.3, 3.5, 3.7 | `cli/src/commands/{share,link,request,changes,audit}.rs`; `cli/tests/e2e_{sharing,changes,audit}.rs` | Link with expiry printed, exit 4 without share rights (3.3); `changes --follow` restart with no gap or duplicate, expired cursor exit 5, `--resync` (3.5); tamper fixture → exit 6 naming the sequence, non-admin exit 4 (3.7) | — |

### Wave 3: exit gate (1 stream)

- **W3-GATE** (`p4b/w3-gate`): tasks 2.8, 3.8, 4.1, 4.2.
- Owns `docs/mcp.md`, `docs/cli.md` (every command, `--json` shapes, the exit-code table) and `cli/tests/e2e_docs.rs` that runs its examples, the named steps in `cli.yml` and making it a required check, migrations 0775–0779 if any, `ROADMAP.md` (4b row).
- Verify: an MCP inspector connected to a served `mcp` role by following the doc (2.8); every `docs/cli.md` example runs in the e2e suite (3.8); MCP tool tests and the CLI suite green against the compose stack (4.1); `openspec validate --all --strict`, clippy, `cargo test` (4.2).

Critical path: W1-CORE → W2-MCP-READ → W3-GATE. W1-PYLOROS gated wave 2's MCP streams only if role claims were missing; they are present (section 4 item 1). Peak parallelism is 3 agents in wave 1 and 4 in wave 2.

## 3. External prerequisites

| Item | Tasks | What is needed |
|---|---|---|
| Phase-3 exit gate | 2.3, 2.5 | The search use case (phase-3 W3-SEARCH), metadata and annotation use cases |
| 4a W1-CORE merged | 2.5 | `MetadataWriter::Protocol` (4a C11) before wave 2 starts |
| `PYLOROS_READ_TOKEN` secret | 2.7, 4.1 | As in phases 2–3; without it the `/mcp` contract test and the live device-flow run skip, and 2.7 cannot be ticked |
| Pyloros features | 2.1, 2.7, 3.1 | Dynamic client registration and resource indicators (RFC 8707) for `/mcp`; the device grant for `rustdrive-cli` (registered by `setup.py`); token revocation (RFC 7009) for `logout` |
| Pyloros service settings | 2.1, 2.7 | Every Pyloros that serves MCP clients, production included, needs `OAUTH_DCR_ENABLED=true` and `PYLOROS_CONSENT_UI_PATH` pointing at `deploy/pyloros/consent-ui.json` (set in `deploy/compose.yaml`); without them registration is off and authorize answers 503 |
| MCP inspector | 2.8 | `@modelcontextprotocol/inspector` (pinned) for the manual doc check; an MCP-capable agent for the doc's walkthrough |
| Docker Desktop (local) | 3.x, 4.1 | The compose stack for end-to-end runs |

## 4. Design deltas found while planning

1. **Role claims in `/mcp` tokens: settled by W1-PYLOROS, no fallback needed.** `setup.py` notes that the service client's role catalog reaches user tokens because they share the API audience; `/mcp` tokens have audience `rustdrive-mcp`, so Pyloros might have omitted role claims and every call would be 503 `role_claims_missing`. `tests/pyloros/test_mcp_resource.py` shows, for the seeded member, admin and guest, that a `rustdrive-mcp` token and its refresh carry the organization in `org` and `orgs` and `<rustdrive-service id>:<role>` in `org_roles`, which is all the authenticator reads. `org_permissions` is `{}` (no admin client has that audience); product permissions come from the static role table (decision A4), so permissions granted in Pyloros outside that table apply to `/api` tokens only. Neither a Pyloros change nor 4a's `RoleDirectory` is needed. The same test found that dynamic client registration was not enabled (see section 3, Pyloros service settings).
2. **D-4b.1 kept MCP sessions implicit.** rmcp's default stateful mode pins a session to one node. Resolved by C2.
3. **D-4b.2 used "the same JWKS verifier as phase 1 (`AuthPort`)"** with one audience; the verifier is configured for `identity.audience`. Resolved by C3 (a second verifier).
4. **`rustdrive:share` is registered in Pyloros but not in `domain::Scope`**, so the claims mapper drops it today. Resolved by C4.
5. **D-4b.4 named `openidconnect`** and left open where the CLI learns the issuer and its client ID. Resolved by C10.
6. **`whoami` had no endpoint**, and the TUI must know the caller's permissions. Resolved by C9 (`authentication` spec delta added, proposal updated).
7. **D-4b.4 compared `sync` files "with SHA-256 from file metadata"**; no such field exists. Resolved by C13.
8. **The proposal called `crates/cli` new**; it exists as an empty skeleton, and `crates/client` is hand-written on `api-types` (decision A9), not OpenAPI-generated. No change needed beyond C11.
9. **The resume cache and the follower were CLI internals in D-4b.4**, while 4c reuses them. Resolved by C12.
