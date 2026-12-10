# Tasks

## 1. Shared client auth

- [x] 1.1 Add the `auth` module to `crates/client`: device flow, refresh rotation, `TokenStore` with keychain and 0600-file implementations; verify unit tests with a mock OIDC server cover approve, deny, expired code and refresh
- [x] 1.2 Add a CI check that `crates/cli` and `crates/client` have no Termite dependency (`cargo tree -i termite` must find nothing); verify the check fails when a test branch adds the dependency

## 2. MCP server

- [x] 2.1 Create `crates/interfaces/mcp` with rmcp streamable HTTP at `/mcp`, wire `--role mcp`, and serve protected-resource metadata; verify an unauthenticated call gets `401` with the metadata URL and an `/api`-audience token is refused
- [x] 2.2 Implement scope-gated tool listing and per-call scope checks, with `mcp.tool_denied` audit entries; verify tests that a read-only token lists only read tools and that a forced `upload_file` call is denied and audited
- [x] 2.3 Implement read tools (`search_files`, `list_folder`, `get_metadata`, `get_changes` polling) on the use cases; verify tests that search hides unreadable files and that listing pages with a cursor
- [x] 2.4 Implement `read_file` with text detection and chunk limits; verify tests for chunked reads, binary refusal and the size limit
- [x] 2.5 Implement write and share tools (`upload_file`, `move`, `set_metadata`, `annotate`, `share`, `create_share_link`, `create_file_request`), with reserved-namespace refusal; verify the events and audit rows match the equivalent REST calls, and a ReBAC-denied `move` changes nothing
- [x] 2.6 Add tool annotations and the `rustdrive://file|folder` resources; verify a test reading the tool list annotations and an unreadable-resource not-found test
- Moved to `verification-backlog` 1.1: 2.7 Extend the Pyloros contract tests to the `/mcp` resource and dynamic client registration; verify the contract job passes against the pinned Pyloros image
- [x] 2.8 Write `docs/mcp.md` (connecting Claude and other MCP clients, scopes, recommended read-only default); verify by connecting an MCP inspector to compose by following the doc

## 3. CLI

- [x] 3.1 Create `crates/cli` with clap: `login`, `logout`, `whoami`, global `--server`, `--json`, and the exit-code table; verify end-to-end tests for login via a scripted device approval, not-logged-in exit 3, and denied device code
- [x] 3.2 Implement `ls`, `cp` (with tus resume cache), `mv`, `rm` (`--permanent` + `--yes`); verify an end-to-end test that interrupts a 2 GB upload and resumes, plus the permission-denied exit 4
- [x] 3.3 Implement `share`, `link`, `request`; verify end-to-end tests create a link with expiry and fail with exit 4 without share rights
- [x] 3.4 Implement `meta get|set|patch|rm` with argument, file and stdin input; verify a round-trip test
- [x] 3.5 Implement `changes` and `changes --follow` with a persisted cursor, backoff and `--resync`; verify a restart test with no gaps or duplicates and an expired-cursor exit 5
- [x] 3.6 Implement `sync` with plan, `--dry-run` and `--delete`; verify tests that dry run changes nothing and a second run uploads nothing
- [x] 3.7 Implement `audit verify`; verify the CI tamper fixture makes it exit 6 naming the bad seq, and a non-admin gets exit 4
- [x] 3.8 Write `docs/cli.md` with every command, the `--json` shapes and the exit-code table; verify the documented examples run in the end-to-end suite

## 4. Exit gate

- [x] 4.1 Re-check the phase-4b exit gate from ROADMAP.md: the MCP tool tests and the CLI end-to-end suite pass in CI against the compose stack
- [x] 4.2 Run `openspec validate --all --strict`, `cargo clippy -D warnings` and `cargo test`; verify all are green
