# Proposal: Phase 4b — MCP server and CLI

Roadmap: phase 4 of [ROADMAP.md](../../../ROADMAP.md). Phase 4 runs as three parallel changes: 4a (S3 + WebDAV), 4b (this one, MCP + CLI) and 4c (TUI). 4b depends on phases 1–3; it does not depend on 4a or 4c. 4c's TUI reuses the client crate that this change hardens, but neither change blocks the other.

## Why

Two kinds of users need Rustdrive outside the browser. AI agents need a safe, scoped way to search, read and organize files, and MCP is the standard they speak. Developers and operators need a scriptable command line for everyday file work, sharing and admin tasks. Both should sit on the same API and authorization as the web app, not on side channels.

## What Changes

- Add an **MCP server** (the `mcp` role) at `/mcp` over streamable HTTP. Agents authenticate with OAuth: dynamic client registration, PKCE and resource-bound tokens from Pyloros (RFC 9728/8707).
  - Tools: `search_files`, `list_folder`, `read_file`, `get_metadata`, `set_metadata`, `annotate`, `upload_file`, `move`, `share`, `create_share_link`, `create_file_request`, `get_changes` (cursor polling only).
  - Resources: `rustdrive://file/{id}`, `rustdrive://folder/{id}`.
  - Tools that delete or make content public are annotated as destructive. Token scopes decide which tools an agent may call.
- Add the **`rustdrive` CLI** (clap, no Termite dependency): `login` (device flow), `logout`, `whoami`, `ls`, `cp`, `mv`, `rm`, `share`, `link`, `request`, `meta`, `changes` (with `--follow` by polling), `sync <local> <remote>`, `audit verify`, with `--json` output for scripts.
- Make `crates/client` (OpenAPI-generated) the only HTTP path for the CLI, with token storage in the OS keychain.

## Non-goals

Deferred to later phases:
- MCP tools `pin_to_ipfs`, `archive_to_arweave`, `publish_site` → phase 6.
- Live `get_changes` watch over SSE for MCP, and `changes --follow` over SSE in the CLI → phase 5 (both poll the cursor API until then).
- CLI subcommands `pin`, `arweave`, `publish` → phase 6. `hooks`, `webhooks` → phase 5.

Not planned:
- A delete tool for MCP beyond trashing; permanent delete stays in REST, web and CLI.
- Delta sync with FastCDC chunking (backlog). `sync` here compares whole files by hash.
- The TUI (4c), S3 and WebDAV (4a).

## Capabilities

### New Capabilities

- `mcp-server`: MCP endpoint, its OAuth authentication, tool and resource catalog, scope enforcement and destructive-tool annotations.
- `cli`: the `rustdrive` command line: authentication, file operations, sharing, metadata, change feed, sync and audit verification.

### Modified Capabilities

- `authentication`: adds `GET /v1/me`, which describes the caller (subject, tenant, roles, permissions, scopes) for `rustdrive whoami` and the TUI (design D-4b.5 C9), and the api role's sign-in discovery document at `/.well-known/oauth-protected-resource`, from which `rustdrive login --server` learns the issuer and the CLI's client (C10).

## Impact

- New crate `crates/interfaces/mcp`; `crates/cli` (an empty skeleton today) is filled. `crates/client` gains auth helpers (device flow, refresh), the tus resume cache and the change-feed follower, shared by CLI and TUI.
- New REST endpoint `GET /v1/me`.
- `rustdrive serve` gains the `mcp` role. The CLI is built as a separate `rustdrive` subcommand set in `bin/rustdrive`. It shares the binary, but its dependency tree excludes Termite.
- Pyloros: `setup.py` already registers the `/mcp` protected resource with the four product scopes (phase 0). Dynamic client registration was not enabled: the Pyloros service needs `OAUTH_DCR_ENABLED=true` and a consent page (`PYLOROS_CONSENT_UI_PATH`, bundle `deploy/pyloros/consent-ui.json`), now set in `deploy/compose.yaml` and required in every deployment that serves MCP (task 2.7, docs/pyloros.md).
- CI: MCP tool tests with an MCP client against compose; CLI end-to-end suite against compose; a `cargo tree` check that `crates/cli` has no Termite dependency.
