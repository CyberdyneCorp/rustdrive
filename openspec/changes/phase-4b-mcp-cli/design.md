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
- `crates/interfaces/mcp` uses rmcp's streamable-HTTP server, mounted at `/mcp` under the `mcp` role. Tools call application use cases directly, not the REST API, so there is no extra hop and no second authz path.
- Each tool is a small adapter: parse the input → build the use-case command with the session's `Principal` → map the result to MCP content. Input schemas are derived from the Rust types, so the tool list is generated, not hand-written.
- Scope gating happens in two places: the tool list is filtered by token scopes, and every call re-checks scope before running (a client may call an unlisted tool). ReBAC runs inside the use case as usual through `AuthzPort` (D5).

### D-4b.2 MCP authorization follows the MCP auth spec with Pyloros (D5)
- `/.well-known/oauth-protected-resource` for `/mcp` names Pyloros as the authorization server (RFC 9728). Pyloros does dynamic client registration and PKCE. Rustdrive checks the `aud` claim against the `/mcp` resource indicator (RFC 8707) using the same JWKS verifier as phase 1 (`AuthPort`).
- Denied tool calls go to the audit log as `mcp.tool_denied` with tool name, scope and reason.

### D-4b.3 Bounded reads
`read_file` decrypts through the normal download path and stops at the chunk limit (default 256 KiB of text, configurable). It recognizes text by MIME type and a UTF-8 check on the first segment. Binary content never goes to the model as bytes.

### D-4b.4 CLI on `crates/client` (D10)
- `crates/cli` depends on clap, indicatif and `crates/client` only. CI runs `cargo tree -p rustdrive-cli` and fails if `termite` appears.
- `crates/client` adds an `auth` module: the device flow (openidconnect), refresh-token rotation and a `TokenStore` trait with keychain (`keyring`) and 0600-file implementations. The TUI reuses it.
- Uploads use tus resume via `crates/client`. The CLI stores the upload URL beside the local file's hash in `~/.cache/rustdrive/uploads.json`, so a rerun resumes.
- `changes --follow` polls `GET /v1/changes` with backoff (1 s → 10 s) and persists the cursor to `~/.local/state/rustdrive/cursor-<drive>`. In phase 5 it switches to SSE through the same command, with the same output.
- `sync` walks the local tree, hashes files and compares them against the remote listing (with SHA-256 from file metadata). It then runs a plan of uploads and trashes. The plan is computed first, so `--dry-run` is the same code without the execute step.
- Error mapping: problem+json `status` → exit code (401 → 3, 403 → 4, 410 → 5); verification failure → 6. The table lives in one module and is documented in `docs/cli.md`.

## Risks / Trade-offs

| Risk | Mitigation in this change |
| --- | --- |
| Termite is young, with no license (phase 4 register) | CLI has no Termite dependency; enforced by a `cargo tree` check in CI |
| An agent leaks or over-shares data | Scope-gated tool list plus per-call check; destructive hints on share tools; every denial audited; `read_file` bounded and text-only |
| Prompt-injected agents calling write tools | Tokens without `rustdrive:write`/`share` cannot call them, so the default suggested scope is read-only; documented in `docs/mcp.md` |
| Pyloros still under development (phase 2 register) | Only documented OAuth endpoints; the phase-2 contract tests are extended to the `/mcp` resource and DCR |
| Token theft from a developer machine | Keychain by default; file fallback at 0600; `logout` revokes the refresh token |
| CLI polling load before SSE exists | Backoff to 10 s when idle; documented as replaced by SSE in phase 5 |
