# MCP server

Rustdrive serves the [Model Context Protocol](https://modelcontextprotocol.io) at `/mcp` (phase 4b, `openspec/changes/archive/2026-12-09-phase-4b-mcp-cli`), so AI agents such as Claude can search, read and, when you allow it, change files with your permissions. An agent signs in as you through Pyloros with OAuth 2.1; every tool call then runs the same use cases, permission checks, events and audit entries as the REST API.

This page is for people connecting a client and for operators running the role. The server side (listener, tokens, logs, proxy rules) is in [operations.md](operations.md#mcp); Pyloros' part (the `/mcp` resource, dynamic client registration, consent) in [pyloros.md](pyloros.md#the-mcp-resource).

## Connecting a client

You need the MCP URL of your deployment, such as `https://drive.example.com/mcp`, and an account in its organization. Clients discover everything else:

1. The client calls `/mcp` without a token and gets `401` with `WWW-Authenticate: Bearer resource_metadata="https://drive.example.com/.well-known/oauth-protected-resource/mcp"`.
2. That document (RFC 9728) names the resource, the authorization server (Pyloros) and the scopes on offer (`rustdrive:read`, `rustdrive:write`, `rustdrive:share`).
3. The client registers itself with Pyloros (dynamic client registration, RFC 7591), sends you to Pyloros to sign in, and asks for a token for the `/mcp` resource (RFC 8707) with PKCE.
4. Pyloros shows a consent page naming the client (marked as not reviewed by your administrator) and what it will be able to do. **Allow** returns you to the client, which now holds an access token with audience `rustdrive-mcp` and a refresh token.

Tokens for the REST API are refused at `/mcp` (and `/mcp` tokens at the REST API), so a client must go through this flow; pasting a web-session token does not work.

**Claude Code**:

```sh
claude mcp add --transport http rustdrive https://drive.example.com/mcp
```

Then run `/mcp` in Claude Code, pick `rustdrive` and choose to authenticate; your browser opens Pyloros' sign-in and consent pages.

**Claude (desktop and web)**: Settings → Connectors → Add custom connector, with the name `Rustdrive` and the URL `https://drive.example.com/mcp`, then Connect.

**Other clients**: any client that speaks MCP over streamable HTTP and implements the MCP authorization flow above connects with the URL alone. The server is stateless: it sends no `Mcp-Session-Id` and no server-initiated messages, and answers with JSON rather than an event stream.

## Scopes

The token's scopes decide which tools the client sees and may call; your permissions decide what each call may touch.

| Scope | Tools | What they do |
| --- | --- | --- |
| `rustdrive:read` | `search_files`, `list_folder`, `read_file`, `get_metadata`, `get_changes`, and the resources | Search with the [filter language](api/search.md), list folders, read text files in bounded chunks, read metadata, poll the change feed |
| `rustdrive:write` | `upload_file`, `move`, `set_metadata`, `annotate` | Create text files, move and rename, replace a metadata namespace, add annotations |
| `rustdrive:share` | `share`, `create_share_link`, `create_file_request` | Give people access, create share links and upload-only file requests: content leaves your control |

- A tool outside the token's scopes is not listed. A client that calls it anyway gets a tool error, nothing runs, and the audit log records `mcp.tool_denied` with the tool and the missing scope.
- Inside its scopes a tool can do only what you can do: a file you cannot read is never found, listed or searched; a write you are not allowed is a tool error and changes nothing. An authorization answer the server cannot get (Pyloros unreachable) is an error saying to retry, never a denial or an allow.
- A write past the organization's storage limit or your own cap is a tool error with `code: quota_exceeded`, a `detail` naming which one and the free bytes, and REST's figures: `scope` (`tenant` or `user`), `freeBytes`, `limitBytes`, `usedBytes` and `requiredBytes`. Nothing is created; reads keep working.
- `rustdrive:admin` is never needed: no tool administers the organization.
- Namespaces owned by hooks, protocols or the system (`hook.*`, `system.*`, `s3.*`, `dav.*`) are refused by `set_metadata`.

### Recommended: read-only

Start agents with `rustdrive:read` alone. A read-only agent can answer questions about your files but cannot change, move or share anything, and the tool list it sees has no write or share tools to be talked into. Grant `rustdrive:write` when you want an agent to file things for you, and `rustdrive:share` only to an agent you trust to decide who sees your content: share links and file requests work for anyone who holds their URL.

How you choose depends on the client: clients that let you pick the scopes they request (the MCP Inspector's OAuth settings, a client registered with a `scope`) should ask for `rustdrive:read`; a client that asks for every scope the server offers gets all three, and Pyloros' consent page lists them before you allow it. To take access away, revoke the client's grant in Pyloros: its refresh token stops working at once, but `/mcp` verifies access tokens locally against the issuer's keys, so an access token the client already holds keeps working until it expires (15 minutes on the dev stack's Pyloros; the token's `exp` claim says exactly).

## Tools

Every tool carries MCP annotations, so clients can ask before running anything that is not read-only:

| Tool | Scope | `readOnlyHint` | `destructiveHint` | `idempotentHint` |
| --- | --- | --- | --- | --- |
| `search_files` | read | yes | no | yes |
| `list_folder` | read | yes | no | yes |
| `read_file` | read | yes | no | yes |
| `get_metadata` | read | yes | no | yes |
| `get_changes` | read | yes | no | yes |
| `upload_file` | write | no | no | no |
| `move` | write | no | no | no |
| `set_metadata` | write | no | yes | yes |
| `annotate` | write | no | no | no |
| `share` | share | no | yes | no |
| `create_share_link` | share | no | yes | no |
| `create_file_request` | share | no | yes | no |

No tool reaches outside the drive (`openWorldHint` is false everywhere). The input schemas come with the tool list.

- **Listing and search** return at most a page (search: 50) and a `cursor` for the next one; `list_folder` without a folder lists your personal drive's root.
- **`read_file`** returns text only: MIME types `text/*`, JSON, XML, YAML and Markdown whose content decodes as UTF-8. It returns at most `mcp.read_chunk_bytes` (256 KiB by default) per call, cut back to a UTF-8 boundary, with `nextOffset` for the next call. A file above `mcp.read_max_file_bytes` (10 MiB by default) needs an explicit `offset` or `length`. A binary file is a tool error carrying its metadata and no bytes.
- **`get_changes`** polls the change feed after a cursor, showing only changes to files you can read.
- **Write and share tools** return the affected node's ID; they write the same versions, events (with you as the actor) and audit entries as the equivalent REST calls.

**Resources.** `rustdrive://file/{id}` is a file's metadata plus the first chunk of its text (within the `read_file` limits); `rustdrive://folder/{id}` is the first page of a folder's children. A node you cannot read is "not found", exactly like one that does not exist, and the error never names it.

## Running the role

`rustdrive serve --role mcp` (alone or with other roles) serves `/mcp` on `mcp.listen` (default `0.0.0.0:8083`). It needs `identity.issuer` and `mcp.resource_url`, the public URL of `/mcp`, whose path must be `/mcp`; tokens must carry `mcp.audience` (default `rustdrive-mcp`, the audience `deploy/pyloros/setup.py` registers for the `/mcp` resource). Behind a proxy shared with the api role, route `/mcp` and `/.well-known/oauth-protected-resource/mcp` to the mcp role. All keys and the proxy rules are in [operations.md](operations.md#mcp).

Pyloros must allow dynamic client registration and render the consent page (`OAUTH_DCR_ENABLED=true` and `PYLOROS_CONSENT_UI_PATH`, both set in `deploy/compose.yaml`); without them registration fails and authorization answers 503 ([pyloros.md](pyloros.md#the-mcp-resource)). The `/mcp` resource Pyloros knows is `<public URL>/mcp` as `setup.sh --public-url` registered it, and `mcp.resource_url` must be the same URL, because clients send it as the token's `resource`.

## Checking a server with the MCP Inspector

The [MCP Inspector](https://github.com/modelcontextprotocol/inspector) connects like any client. Its web UI runs the whole OAuth flow:

```sh
npx -y @modelcontextprotocol/inspector@2.18.0
```

Choose the transport **Streamable HTTP**, enter `https://drive.example.com/mcp`, open the authentication settings to set the scope (`rustdrive:read` for a read-only check), and connect. A protected-resource document's `resource` must be the URL the client connects to (RFC 9728, section 3.3), and clients check it, so check a deployment through its public URL.

### On the dev stack

The dev stack has no TLS proxy, so the `/mcp` resource Pyloros knows (`https://rustdrive.localhost/mcp`, the default of `setup.sh --public-url`) is not the URL a local node listens on, and the browser flow above stops at that check. Instead, take a token for a seeded user without a browser and give it to the inspector's command-line mode. With the stack up and seeded (`deploy/README.md`), from the repository root:

1. Serve the api, worker and mcp roles against the stack. Start from the environment of [Run Rustdrive against the stack](../deploy/README.md#run-rustdrive-against-the-stack) and add the API audience and roles client that `setup.sh` wrote, a development master key (the first `upload_file` encrypts with it), and the mcp settings:

   ```sh
   set -a; . deploy/.env.local; set +a
   export RUSTDRIVE_IDENTITY__AUDIENCE=$RUSTDRIVE_PYLOROS_AUDIENCE
   export RUSTDRIVE_IDENTITY__ROLES_CLIENT_ID=$RUSTDRIVE_PYLOROS_SERVICE_CLIENT_ID
   test -f target/dev-master.key || (umask 077; openssl rand -hex 32 > target/dev-master.key)
   export RUSTDRIVE_KMS__LOCAL_KEY_FILE=$PWD/target/dev-master.key
   export RUSTDRIVE_MCP__LISTEN=127.0.0.1:8083
   export RUSTDRIVE_MCP__RESOURCE_URL=https://rustdrive.localhost/mcp
   cargo run -p rustdrive -- migrate
   cargo run -p rustdrive -- serve --role api,worker,mcp
   ```

2. In another terminal, check the challenge and the metadata document:

   ```sh
   curl -si -X POST http://127.0.0.1:8083/mcp | grep -i www-authenticate
   # www-authenticate: Bearer resource_metadata="https://rustdrive.localhost/.well-known/oauth-protected-resource/mcp"
   curl -s http://127.0.0.1:8083/.well-known/oauth-protected-resource/mcp
   # {"resource":"https://rustdrive.localhost/mcp","authorization_servers":["http://127.0.0.1:28000"],"scopes_supported":["rustdrive:read","rustdrive:write","rustdrive:share"],"bearer_methods_supported":["header"],"resource_name":"Rustdrive MCP"}
   ```

3. Get a read-only `/mcp` token for the seeded member. `login.sh` signs in with the trusted `rustdrive-web` client and asks for the `/mcp` resource (RFC 8707), so no consent page is involved; the token has audience `rustdrive-mcp` and the scopes `openid rustdrive:read`:

   ```sh
   TOKEN=$(deploy/pyloros/login.sh member --mcp-resource https://rustdrive.localhost/mcp --read-only)
   ```

4. List the tools and call one with the inspector:

   ```sh
   inspect() {
     npx -y @modelcontextprotocol/inspector@2.18.0 --cli http://127.0.0.1:8083/mcp --transport http \
       --header "Authorization: Bearer $TOKEN" "$@"
   }
   inspect --method tools/list
   inspect --method tools/call --tool-name list_folder
   ```

   The list has the five read tools, each with `readOnlyHint: true`, and no others; `list_folder` returns the (empty) root of the member's personal drive as `{"children": [], "folderId": "..."}`.

5. Force a write anyway. The inspector refuses to call a tool the server did not list, so send the JSON-RPC request yourself:

   ```sh
   curl -s http://127.0.0.1:8083/mcp -H "Authorization: Bearer $TOKEN" \
     -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
     -d '{"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "upload_file",
          "arguments": {"parentId": "00000000-0000-0000-0000-000000000000", "name": "x.txt", "content": "x"}}}'
   # {"jsonrpc":"2.0","id":1,"result":{"content":[...],"structuredContent":{"code":"insufficient_scope","detail":"`upload_file` needs the `rustdrive:write` scope, which your token lacks"},"isError":true}}
   ```

   Nothing is written, and within seconds (the audit chain is written in the background) the organization's audit log gains an `mcp.tool_denied` entry with the tool, the scope and the reason: `GET /v1/admin/audit` with a token from `deploy/pyloros/login.sh admin --admin-scope`.

Without `--read-only`, `login.sh --mcp-resource` asks for the three product scopes: the list then has all twelve tools, and `upload_file` (with the `folderId` from `list_folder` as `parentId`) creates a file that `read_file` and the `rustdrive://file/{id}` resource read back.

The 401 challenge, the refused API token, the tool list of a `rustdrive-mcp` token and the tool behaviour are also covered in CI: `cli.yml` runs the MCP tool tests in process on fakes, and on a served `api,mcp` node its authentication and one call of each tool kind (write, read, search, metadata, a resource, the scope gate, authorization) ([ci.md](ci.md#cliyml-every-pull-request-and-push-to-main)), and `pyloros.yml` the Pyloros side of the flow (registration, consent, PKCE, the token's claims).
