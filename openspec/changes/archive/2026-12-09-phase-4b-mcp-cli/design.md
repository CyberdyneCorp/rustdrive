# Design: Phase 4b — MCP server and CLI

## Context

Phases 1–3 deliver the REST API, OpenAPI generation, Pyloros token verification, ReBAC, metadata and search. The change feed exists as a cursor API (phase 1); SSE watch arrives in phase 5. The MCP server is another **interface** (D1) inside the binary (D4). The CLI is a **client** of the REST API, through the OpenAPI-generated `crates/client`. The TUI in 4c shares that crate, and per D10 the CLI must never depend on Termite.

## Goals / Non-Goals

**Goals:**
- An MCP server that gives agents scoped, audited access through the same use cases as REST.
- A CLI that covers daily file, sharing, metadata, change-feed, sync and audit work, with stable `--json` output and exit codes.
- One shared client crate with device-flow login and token refresh, ready for the TUI.

**Non-Goals:**
- MCP `pin_to_ipfs`, `archive_to_arweave`, `publish_site` and CLI `pin`/`arweave`/`publish` (phase 6); CLI `hooks`/`webhooks` and SSE-based follow (phase 5).
- Delta sync (backlog).

## Decisions

### D-4b.1 MCP runs in-process on the application core (D1, D4)
- `crates/interfaces/mcp` uses rmcp's streamable-HTTP server in stateless mode, mounted at `/mcp` under the `mcp` role, so any node answers any request (D-4b.5 C2). Tools call application use cases directly, not the REST API, so there is no extra hop and no second authz path.
- Each tool is a small adapter: parse the input → build the use-case command with the session's `Principal` → map the result to MCP content. Input schemas are derived from the Rust types, so the tool list is generated, not hand-written.
- Scope gating happens in two places: the tool list is filtered by token scopes, and every call re-checks scope before running (a client may call an unlisted tool). ReBAC runs inside the use case as usual through `AuthzPort` (D5).

### D-4b.2 MCP authorization follows the MCP auth spec with Pyloros (D5)
- `/.well-known/oauth-protected-resource` for `/mcp` names Pyloros as the authorization server (RFC 9728). Pyloros does dynamic client registration and PKCE. Rustdrive checks the `aud` claim against the `/mcp` resource indicator (RFC 8707) with a second instance of the phase-1 JWKS verifier (`AuthPort`), configured with the `/mcp` audience (D-4b.5 C3).
- Denied tool calls go to the audit log as `mcp.tool_denied` with tool name, scope and reason.

### D-4b.3 Bounded reads
`read_file` decrypts through the normal download path and stops at the chunk limit (default 256 KiB of text, configurable). It recognizes text by MIME type and a UTF-8 check on the first segment. Binary content never goes to the model as bytes.

### D-4b.4 CLI on `crates/client` (D10)
- `crates/cli` depends on clap, indicatif and `crates/client` only. CI runs `cargo tree -p rustdrive-cli` and fails if `termite` appears.
- `crates/client` adds an `auth` module: the device flow (RFC 8628, over the workspace `reqwest`), refresh-token rotation and a `TokenStore` trait with keychain (`keyring`) and 0600-file implementations. The TUI reuses it (D-4b.5 C10).
- Uploads use tus resume via `crates/client`. The client's resume cache stores the upload URL beside the local file's hash in `~/.cache/rustdrive/uploads.json`, so a rerun of the CLI or the TUI resumes (D-4b.5 C12).
- `changes --follow` polls `GET /v1/changes` with backoff (1 s → 10 s) and persists the cursor to `~/.local/state/rustdrive/cursor-<drive>`. In phase 5 it switches to SSE through the same command, with the same output.
- `sync` walks the local tree, hashes files and compares them against the remote listing (sizes first, then the SHA-256 that `sync` records in the `cli.sync` metadata namespace, D-4b.5 C13). It then runs a plan of uploads and trashes. The plan is computed first, so `--dry-run` is the same code without the execute step.
- Error mapping: problem+json `status` → exit code (401 → 3, 403 → 4, 410 → 5); verification failure → 6. The table lives in one module and is documented in `docs/cli.md`.

### D-4b.5 Decisions taken before wave 1 (C1–C15)

Phases 1–3 shipped code that D-4b.1 to D-4b.4 did not assume: one token audience per verifier, `domain::Scope` without `rustdrive:share`, a hand-written `crates/client` on `api-types`, no endpoint describing the caller, and no plaintext hash on files. 4b also runs in parallel with 4a and 4c, which reuse or constrain parts of it. These decisions, recorded in [streams.md](streams.md) section 0, settle the differences; where this table refines D-4b.1 to D-4b.4, this table wins.

| # | Decision |
| --- | --- |
| C1 | 4b adds no table; migrations 0750–0779 are reserved for it (4a 0700–0749, 4c 0780–0799) |
| C2 | rmcp runs stateless (`stateful_mode: false`, JSON responses, no server-initiated messages), so no session state and no sticky routing across `mcp` nodes |
| C3 | The `mcp` role verifies tokens with a second authenticator whose audience is `mcp.audience` (default `rustdrive-mcp`); it serves `/.well-known/oauth-protected-resource/mcp` naming `identity.issuer`, and its 401 carries `WWW-Authenticate: Bearer resource_metadata="…"`. API-audience tokens are 401 |
| C4 | `Scope::Share` (`rustdrive:share`) joins the domain. Read tools need `rustdrive:read`, write tools `rustdrive:write`, sharing tools `rustdrive:share`; REST scopes do not change. The tool catalog (scope, hints, input type) is one table; input schemas derive from the Rust input types |
| C5 | An out-of-scope call writes the hidden, audited event `mcp.tool_denied` (tool, scope, reason) and runs nothing |
| C6 | MCP writes metadata as `MetadataWriter::User`; `hook.*` and `system.*` are refused by phase 3's rule, `s3.*` and `dav.*` by 4a's `MetadataWriter::Protocol` |
| C7 | `read_file` returns at most `mcp.read_chunk_bytes` (default 256 KiB) per call, cut at a UTF-8 boundary, with `nextOffset`; files above `mcp.read_max_file_bytes` (default 10 MiB) need an explicit range. Text means a text-like MIME type and a first segment that decodes as UTF-8 |
| C8 | `search_files`, `list_folder` and `get_changes` call the phase-3 search, listing and change-feed use cases; cursors are the phase-1 signed page tokens |
| C9 | New `GET /v1/me` (subject, tenant, roles, permissions, scopes), for `whoami` and the TUI's admin actions |
| C10 | The api router serves `/.well-known/oauth-protected-resource` with the issuer and `rustdrive_cli_client_id` (new `identity.cli_client_id`); `login` discovers both from `--server`. Device grant, refresh rotation and revocation are hand-written over the workspace `reqwest`, not `openidconnect`. Tokens go to the keychain, else a 0600 file |
| C11 | `crates/cli` exports a clap `ClientCommand` enum flattened into the `rustdrive` binary's commands; client commands never load the server configuration. Usage errors exit 2; the exit-code table is one module |
| C12 | The tus resume cache (`resume.rs`) and the change-feed follower (`follow.rs`, 1 s → 10 s backoff, persisted cursor) are library code in `crates/client`, shared with the TUI |
| C13 | `sync` records `{"sha256", "size"}` in the `cli.sync` metadata namespace after each upload and compares sizes first, then that hash; a remote file without it counts as changed once |
| C14 | CLI end-to-end tests call the CLI library in process against a test server and skip without `RUSTDRIVE_TEST_SERVER`; MCP tool tests use rmcp's client on the in-process router. Both run in `.github/workflows/cli.yml` |
| C15 | `cli.yml` fails when `cargo tree -p rustdrive-cli -p rustdrive-client` lists any `termite` package |

Settled while building W1-CORE (they refine C2, C3, C8, C10 and C11):

- rmcp 3.12 names C2's switch `legacy_session_mode: false` (with `json_response: true` and no SSE keep-alive), served through its `NeverSessionManager`. Its `Host` and `Origin` checks are off: they protect unauthenticated local servers from DNS rebinding, and every `/mcp` request carries a bearer token.
- The api's protected-resource document needs the api's public URL as its `resource` (the CLI refuses metadata for another resource), so `identity.resource_url` joins `identity.cli_client_id`; without it the document is not served. The mcp role listens on `mcp.listen` (default `0.0.0.0:8083`) and serves `/healthz` and `/readyz` too.
- The MCP crate cannot depend on the HTTP interface, so C8's page-token signer is the `rustdrive_mcp::PageTokenSigner` trait, implemented in `wiring/mcp.rs` over the api's `PageTokens`; MCP cursors are the REST API's signed tokens, bound to the tenant and listing.
- The tool input types live in `crates/interfaces/mcp/src/inputs.rs`; `catalog.rs` holds the table.
- The client options are `--server`, `--org` (the `X-Rustdrive-Tenant` organization; `--tenant` is taken by `admin`) and `--json`, global so they go before or after the command. Being global on the one `rustdrive` parser, they are accepted and ignored by server commands, as `--config` is by client commands; `--server` and `--org` also read `RUSTDRIVE_SERVER` and `RUSTDRIVE_ORG`, so refusing them there would break operators who set those variables.
- `mcp.resource_url` must have the path `/mcp`: the role serves `/mcp` and `/.well-known/oauth-protected-resource/mcp` only, and every 401 names the document derived from that URL. The mcp role refuses an empty `mcp.audience` or one equal to `identity.audience` (either would accept REST tokens at `/mcp`). The api's document lists only the REST scopes (`read`, `write`, `admin`).
- `changes --cursor <C>` starts after an explicit cursor instead of the saved one; `--json` output carries the next cursor. A remote argument whose path starts with `//` (`https://host/file`) is refused as a URL. `share add` names its subject with `--user`, `--group` or `--everyone`; `link create` reads a password with `--password-stdin`, never from the command line.

Settled while building W2-MCP-READ (they refine C5, C7 and C8):

- The gate (`gate.rs`) checks the scope before the arguments are parsed, so an out-of-scope call is a recorded `mcp.tool_denied` whatever it carries; the call is refused even if the event cannot be written. Unknown tool names stay a protocol error (`invalid_params`). Use-case failures are tool errors `{code, detail}` (plus `retryAfterSeconds` when retryable): `not_found` for anything unreadable, `unavailable` when authorization is undetermined, never an empty result.
- `search_files` uses the REST default order (newest change first); `list_folder` the REST default (folders first, by name). MCP cursors bind to `mcp.search_files` + `q`, `mcp.list_folder` + `folderId` and `mcp.get_changes`, so a REST token is not an MCP cursor. A `get_changes` cursor carries `"{seq}:{at}"` like the REST feed's and is refused once `at` leaves the retention window; the signer's 24-hour token lifetime also applies (the trait has no per-call lifetime), so an agent returning after a day starts again without a cursor.
- `read_file` judges text by the version's MIME type (parameters ignored; `text/*`, JSON, XML, YAML, Markdown, NDJSON and the `+json`/`+xml` suffixes) and by the returned chunk decoding as UTF-8; every chunk is checked, so a binary tail of a text-typed file is refused too. A non-zero `offset` inside a character is `invalid_request`. The size limit needs an explicit `length`.
- `rustdrive://file/{id}` answers a JSON metadata part (`file`, `contentIncluded`, `nextOffset`) and, for text within `mcp.read_max_file_bytes`, the first `read_file` chunk; `rustdrive://folder/{id}` the first `list_folder` page. Unreadable and missing nodes are the same `resource_not_found` "resource not found"; an undetermined answer is an internal error, never a not-found.

Settled while building W2-MCP-WRITE (they refine C4 and C6):

- Each write tool calls the use case of its REST route with the same command: `upload_file` the simple upload of `POST /v1/files` (`upload.simple_max_bytes`, MIME type `text/plain` unless given), `move` the update of `PATCH /v1/files/{id}` (no `If-Match`; a call changing neither parent nor name is `invalid_request`), `set_metadata` the replace of `PUT …/metadata/{namespace}`, `annotate`, `share`, `create_share_link` and `create_file_request` their `POST`s. `expiresInDays` becomes now plus that many days (0 is `invalid_request`); a file request gets the server's default limits and no sign-in requirement. Tests compare every tool with its REST request in two identically built fake worlds: both must end with the same events, `audited` flag included.
- The sharing tools need only `rustdrive:share`, but the sharing use cases, shared with REST where sharing is a write, ask for `rustdrive:write`. The tools check `rustdrive:share` themselves (so they refuse without it even where the gate has not run) and hand the use case the caller's context with `rustdrive:write` added, for that one call; no use case changes, and ReBAC still checks the node. Write tools rely on the use cases' own `rustdrive:write` check behind the gate.
- Results carry the affected IDs: `upload_file` `{file, versionId}`, `move` `{file}`, `set_metadata` `{nodeId, namespace, document, schemaVersion, updatedBy, updatedAt}`, `annotate` `{annotationId, fileId, versionId}`, `share` `{permissionId, nodeId, subjectType, subjectId, role}`, `create_share_link` `{linkId, nodeId, url, role, expiresAt, maxDownloads, passwordProtected}` and `create_file_request` `{requestId, folderId, url, title, expiresAt}`; the link and request URLs carry their secret tokens, which only this answer holds. A malformed `share` subject is reported only to a caller who manages the node, as in REST.
- Tool arguments (a link password) and results (link and request tokens) hold secrets, and rmcp logs every request and response at `debug`, so the binary's log filter drops rmcp's `debug` and `trace` events whatever `RUST_LOG` says. `upload_file` counts its content in `rustdrive_upload_bytes_total`, like REST's uploads.
- Follow-ups: `share` parses its subject with a copy of REST's `subject_of` (same code and message, pinned by the paired malformed-subject test); both should move to one shared parser in a change both owners agree on. With W2-MCP-READ's gate merged, out-of-scope write and share calls are filtered from `list_tools` and audited as `mcp.tool_denied` before the tool runs.

Settled while building W2-CLI-FILES (they refine C10, C12 and C13):

- `login` remembers its server in `$XDG_CONFIG_HOME/rustdrive/cli.json` (else `~/.config/rustdrive/cli.json`); every client command uses it when `--server` is absent. Commands reach the token store, that file, the resume cache and the HTTP client through `rustdrive_cli::Environment`, so the end-to-end tests run them against a temporary directory (`execute_in`).
- `drive:/` is the personal drive whose `owner` is the caller (`GET /v1/me`); another name is the shared drive of that name, and two shared drives of one name are an error. Paths resolve with one listing per segment, exact names, live nodes only.
- `cp` sends files up to one chunk (four times `Rustdrive-Chunk-Multiple`) as one simple upload and larger ones through tus with the resume cache; a destination that is a folder keeps the local name, an existing file gets a new version. Downloads write `<name>.rustdrive-part` and rename it when complete. `rm` resolves every path before removing anything.
- `sync` plans before acting (`--dry-run` stops there), refuses a file on one side against a folder on the other, trashes only the outermost missing node with `--delete`, and skips symbolic links and `*.rustdrive-part` files.
- `cp` into a local folder keeps the remote name only when it is one plain path segment on the client's platform (no `\\`, `:` or `/`, not `.` or `..`); otherwise it refuses and asks for a file path, so a shared file's name cannot place a download outside the chosen folder. A remote destination ending in `/` names a folder: `cp` fails when it is missing or a file instead of creating a file of that name. Server offsets past the end of the upload are refused. A second `login` revokes the refresh token of the session it replaces (a failed revocation only warns).
- C13's record is `{"sha256", "size", "versionId"}`: a file is unchanged only when the record matches the local content and names the remote's current version, so a same-size version uploaded by another client counts as changed. `sync` hashes the file again after the upload and writes no record when the content changed meanwhile, so the next run uploads it again. A changed large file is therefore read up to four times per run (plan or pre-upload hash, the resume key's hash, the upload, the post-upload hash); accepted until the client library can build a `ResumeKey` from a hash the caller already has.
- The CLI end-to-end tests fall back to the real `/v1` router over the in-memory fakes when `RUSTDRIVE_TEST_SERVER` is unset, instead of skipping (C14); `cli.yml` still runs them against a served node. The 2 GB resume test runs a sparse file against a local tus server that counts bytes.

## Risks / Trade-offs

| Risk | Mitigation in this change |
| --- | --- |
| Termite is young (phase 4 register; `MIT OR Apache-2.0`, pinned at `v0.2.0`) | CLI has no Termite dependency, so the CLI-only build stays lean; enforced by a `cargo tree` check in CI |
| An agent leaks or over-shares data | Scope-gated tool list plus per-call check; destructive hints on share tools; every denial audited; `read_file` bounded and text-only |
| Prompt-injected agents calling write tools | Tokens without `rustdrive:write`/`share` cannot call them, so the default suggested scope is read-only; documented in `docs/mcp.md` |
| Pyloros still under development (phase 2 register) | Only documented OAuth endpoints; the phase-2 contract tests are extended to the `/mcp` resource and DCR |
| Token theft from a developer machine | Keychain by default; file fallback at 0600; `logout` revokes the refresh token |
| CLI polling load before SSE exists | Backoff to 10 s when idle; documented as replaced by SSE in phase 5 |
