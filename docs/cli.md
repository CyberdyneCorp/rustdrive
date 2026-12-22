# Command-line client

The `rustdrive` binary is also the command-line client (phase 4b, `openspec/changes/archive/2026-12-09-phase-4b-mcp-cli`). Next to the server commands (`serve`, `migrate`, ...) it has the client commands below. They talk to a Rustdrive server over its REST API only, never load the server configuration, and work the same against any deployment you can sign in to.

Every example on this page runs in CI: `crates/cli/tests/e2e_docs.rs` runs the console blocks in order against a test server and checks each exit code and each `--json` output's shape (see [Testing the examples](#testing-the-examples)). Edit an example or a command's output, and that test tells you which one no longer matches.

## Conventions

**Remote paths** are `<drive>:/<path>`. The drive `drive` is your personal drive; any other name is a shared drive of that name (`Finance:/reports/q3.pdf`). The path is absolute within the drive. `.` and `..` are refused rather than resolved. A trailing `/` says the path is a folder (`cp ./a.txt drive:/inbox/` uploads into `inbox`). A one-letter drive (`C:/x`) is a Windows path, never a remote one. Anything that is not a remote path is a local path.

**Global options** go before or after the command:

| Option | Environment | Meaning |
| --- | --- | --- |
| `--server URL` | `RUSTDRIVE_SERVER` | The server. `login` remembers it, so later commands need it only to switch servers |
| `--org ORG` | `RUSTDRIVE_ORG` | The organization to act in when your token names several (sent as `X-Rustdrive-Tenant`) |
| `--json` | | Print results as JSON for scripts: one pretty-printed JSON document on stdout (`changes --follow`: one compact document per line) |
| `--color WHEN` | `NO_COLOR` (and `TERM=dumb`) | `auto` (default), `always` or `never`: whether human output is styled with tables, panels and colors ([Colors and styling](#colors-and-styling)) |

**Plain HTTP.** The server must be HTTPS, or HTTP on a loopback address. `RUSTDRIVE_INSECURE_HTTP_HOSTS` (comma-separated `host` or `host:port`) also allows plain HTTP to the hosts it lists, for test clients inside a cluster without TLS; the token travels to them in the clear, so never set it against a real deployment ([authentication.md](authentication.md)).

**Output.** Results go to stdout, progress and prompts to stderr. Errors go to stderr as `rustdrive: <message>` (on a styled terminal as `error: <message>`, the prefix in red), and the process exits with a code of the [exit-code table](#exit-codes). With `--json` an error is one problem+json document (RFC 9457) on stderr with the exit code as the extension member `exitCode`: when the server refused the request, its problem as it sent it (`type`, `title`, `status`, the stable `code` and `detail`, as in [api/conventions.md](api/conventions.md)); when the CLI itself failed (not signed in, a local file, a broken audit chain), `type` `about:blank`, the exit code's `title` from the table and the message as `detail`. JSON never carries a raw control or text-reordering character: those are escaped inside its strings. The `--json` shapes below are the contract scripts can rely on; the plain text is for people and may change.

**Placeholders.** The examples use `https://drive.example.com` for the server, `<subject>` for another user's identity-provider subject, and `<permission-id>`, `<link-id>`, `<request-id>` and `<cursor>` for values an earlier command printed. They start from a local folder holding `report.pdf`, `notes.txt`, `contract.json`, `password.txt` and `site/` (with `index.html` and `about.html`), and a personal drive with an empty folder `inbox`.

## Signing in

`login` runs the OAuth 2.0 device grant (RFC 8628). It reads the server's `/.well-known/oauth-protected-resource` document to find the authorization server and the CLI's client ID, prints a URL and a code on stderr, and waits while you approve in a browser. `--issuer` and `--client-id` override what the server names.

<!-- cli-docs: fresh -->
```console
$ rustdrive login --server https://drive.example.com
Signed in to https://drive.example.com.
$ rustdrive whoami
user:         alice
organization: 0b6c5a0e-3f43-4f4e-9a8e-6d1c1b0f2a11
roles:        member
scopes:       rustdrive:read rustdrive:write rustdrive:share
$ rustdrive --json whoami
{
  "subject": "alice",
  "tenantId": "0b6c5a0e-3f43-4f4e-9a8e-6d1c1b0f2a11",
  "roles": ["member"],
  "permissions": ["drive.create_shared"],
  "installPermissions": [],
  "scopes": ["rustdrive:read", "rustdrive:write", "rustdrive:share"]
}
$ rustdrive logout
Signed out of https://drive.example.com.
```

While it waits, `login` prints on stderr:

```text
To sign in, open https://id.example.com/activate?user_code=WDJB-MJHT
and enter the code WDJB-MJHT
```

`login` asks for the read, write and share scopes. `login --admin` also asks for `rustdrive:admin`, which every `/v1/admin/*` route and the operator API (`/v1/operator/*`) require; the scope grants nothing by itself, since the server still checks the role or permission of each route. `whoami` prints the scopes the session was issued, so you can check whether the issuer granted it (see [pyloros.md](pyloros.md) for how an issuer can restrict who gets it). `rustdrive tui --admin`, or `Shift+L` on the TUI's sign-in page, runs the same admin sign-in ([tui.md](tui.md#signing-in)).

A denied or expired code stores nothing and exits 1. A second `login` to the same server revokes the refresh token of the session it replaces. `logout` revokes the refresh token (RFC 7009) and forgets the session; signing out of a server you are not signed in to is not an error.

<!-- cli-docs: fresh -->
```console
$ rustdrive --json login --server https://drive.example.com --issuer https://id.example.com --client-id rustdrive-cli
{
  "server": "https://drive.example.com",
  "issuer": "https://id.example.com"
}
$ rustdrive --json logout
{
  "server": "https://drive.example.com",
  "signedOut": true
}
$ rustdrive ls  # exit 3
rustdrive: not signed in to https://drive.example.com; run `rustdrive login`
$ rustdrive --json ls  # exit 3
{
  "type": "about:blank",
  "title": "Not signed in",
  "detail": "not signed in to https://drive.example.com; run `rustdrive login`",
  "exitCode": 3
}
```

Access tokens are refreshed when they expire; a refresh the server no longer accepts exits 3 and asks you to sign in again.

## Files

`ls` lists a folder (your personal drive's root by default) or shows one file; `-l` adds kind, size, modification time and ID; `--trashed` lists the trash.

```console
$ rustdrive cp ./report.pdf drive:/report.pdf
report.pdf
$ rustdrive ls drive:/
inbox/
report.pdf
$ rustdrive ls -l drive:/
dir             0 2026-12-05T10:00:00Z 6f1c0a52-7d0e-4c55-b0a4-2a5f3e9d7c10 inbox/
file           25 2026-12-05T10:00:01Z 2c9d3f7e-8a1b-4e6f-9c2d-5b7a1e0f3d42 report.pdf
$ rustdrive --json ls drive:/
[
  {
    "id": "6f1c0a52-7d0e-4c55-b0a4-2a5f3e9d7c10",
    "name": "inbox",
    "kind": "folder",
    "size": 0,
    "modifiedAt": "2026-12-05T10:00:00Z"
  },
  {
    "id": "2c9d3f7e-8a1b-4e6f-9c2d-5b7a1e0f3d42",
    "name": "report.pdf",
    "kind": "file",
    "size": 25,
    "mimeType": "application/pdf",
    "modifiedAt": "2026-12-05T10:00:01Z"
  }
]
```

`cp SOURCE DESTINATION` copies in one of three directions:

- **Upload** (local to remote): into a folder under the local name (`drive:/inbox/`), as a new version of an existing file, or as a new file named by the path's last segment. The upload is resumable (tus): the offset is kept in `~/.cache/rustdrive/uploads.json`, keyed by server, local path, size, modification time and SHA-256, so running the same `cp` again after an interruption continues where it stopped. A progress bar shows on a terminal.
- **Download** (remote to local): to the path, or into a local folder under the remote name. The file is written to `<path>.rustdrive-part` and renamed when complete, so a failed download leaves nothing behind.
- **Copy on the server** (remote to remote), in the same or another drive.

```console
$ rustdrive --json cp ./notes.txt drive:/inbox/
{
  "id": "9a3e5c71-2b4d-4f80-8e1a-0c6d7b2f5e93",
  "name": "notes.txt",
  "kind": "file",
  "size": 14,
  "mimeType": "text/plain",
  "modifiedAt": "2026-12-05T10:00:02Z"
}
$ rustdrive --json cp drive:/report.pdf ./report-copy.pdf
{
  "path": "/home/alice/report-copy.pdf",
  "size": 25
}
$ rustdrive --json cp drive:/report.pdf drive:/report-2026.pdf
{
  "id": "4d2b8e60-1f3a-4c97-a5e8-7b0c9d1e2f34",
  "name": "report-2026.pdf",
  "kind": "file",
  "size": 25,
  "mimeType": "application/pdf",
  "modifiedAt": "2026-12-05T10:00:03Z"
}
```

`mv SOURCE DESTINATION` moves or renames within a drive: into an existing folder under the same name, or to a new path.

```console
$ rustdrive mv drive:/report-2026.pdf drive:/inbox/
report-2026.pdf
$ rustdrive --json mv drive:/inbox/report-2026.pdf drive:/inbox/old.pdf
{
  "id": "4d2b8e60-1f3a-4c97-a5e8-7b0c9d1e2f34",
  "name": "old.pdf",
  "kind": "file",
  "size": 25,
  "mimeType": "application/pdf",
  "modifiedAt": "2026-12-05T10:00:04Z"
}
```

`rm` moves files and folders to the trash. `--permanent` deletes them instead, which cannot be undone: it asks for confirmation on a terminal and, when nobody can answer (a script, a pipe), refuses unless `--yes` is given. A drive's root cannot be removed. Content your organization must keep ([retention](retention.md)) can go to the trash but not be deleted: `--permanent` then fails with exit 1, `Conflict: this content is kept by your organization's retention rules` (`code` `retained` with `--json`), and nothing in the folder is deleted.

```console
$ rustdrive rm drive:/inbox/notes.txt
trashed drive:/inbox/notes.txt
$ rustdrive ls --trashed drive:/inbox
notes.txt
$ rustdrive rm --permanent drive:/inbox/old.pdf  # exit 1
rustdrive: refusing to delete permanently without confirmation; pass --yes
$ rustdrive --json rm --permanent --yes drive:/inbox/old.pdf
[
  {
    "path": "drive:/inbox/old.pdf",
    "id": "4d2b8e60-1f3a-4c97-a5e8-7b0c9d1e2f34",
    "permanent": true
  }
]
```

## Metadata

`meta` reads and writes a node's metadata namespaces (two lowercase segments, such as `legal.contract`; see [api/metadata.md](api/metadata.md)). `set` replaces the document, `patch` merges a JSON Merge Patch (RFC 7396) into it, `rm` deletes the namespace. The document comes from the argument, from `--file`, or from stdin when neither is given (or the argument is `-`). Plain output is the document itself; `--json` prints the whole namespace with its ETag and who changed it last. Namespaces owned by hooks, protocols or the system (`hook.*`, `system.*`, `s3.*`, `dav.*`) are refused with exit 4.

```console
$ rustdrive meta set drive:/report.pdf legal.contract < ./contract.json
{
  "status": "draft",
  "parties": [
    "ACME",
    "Initech"
  ]
}
$ rustdrive meta patch drive:/report.pdf legal.contract '{"status": "signed"}'
{
  "status": "signed",
  "parties": [
    "ACME",
    "Initech"
  ]
}
$ rustdrive --json meta set drive:/report.pdf team.review --file ./contract.json
{
  "namespace": "team.review",
  "doc": {
    "status": "draft",
    "parties": ["ACME", "Initech"]
  },
  "etag": "\"3\"",
  "updatedBy": "alice",
  "updatedAt": "2026-12-05T10:00:05Z"
}
$ rustdrive --json meta patch drive:/report.pdf team.review '{"parties": null}'
{
  "namespace": "team.review",
  "doc": {
    "status": "draft"
  },
  "etag": "\"4\"",
  "updatedBy": "alice",
  "updatedAt": "2026-12-05T10:00:06Z"
}
$ rustdrive --json meta get drive:/report.pdf legal.contract
{
  "namespace": "legal.contract",
  "doc": {
    "status": "signed",
    "parties": ["ACME", "Initech"]
  },
  "etag": "\"2\"",
  "updatedBy": "alice",
  "updatedAt": "2026-12-05T10:00:05Z"
}
$ rustdrive --json meta rm drive:/report.pdf team.review
{
  "path": "drive:/report.pdf",
  "namespace": "team.review"
}
$ rustdrive meta set drive:/report.pdf hook.exif '{}'  # exit 4
rustdrive: Forbidden: this namespace is not writable by the caller
$ rustdrive --json meta set drive:/report.pdf hook.exif '{}'  # exit 4
{
  "type": "about:blank",
  "title": "Forbidden",
  "status": 403,
  "code": "forbidden",
  "detail": "this namespace is not writable by the caller",
  "exitCode": 4
}
```

A namespace with a registered schema also prints `schemaVersion`, the schema version the document was validated against.

## AI insights

`insights` prints what an AI wrote about a file: a summary, the text found in a picture, suggested labels, and who made it and when ([api/insights.md](api/insights.md)). It only reads. An AI can be wrong, and a file can make it write anything, so the output says that an AI wrote it.

**`--request` sends the file** to the AI provider your organization consented to ([ai.md](ai.md)), unless the insights exist already, and needs write access. Then it waits, reading again after the server's `Retry-After`, for up to 10 minutes; stopping it with Ctrl+C does not take the request back.

<!-- cli-docs: insights -->
```console
$ rustdrive insights drive:/letter.txt
Written by AI: it can be wrong.
summary:          A letter from Ann about an invoice due in May.
language:         en
made:             2026-12-22T10:00:00Z by chat-v1 at example
$ rustdrive --json insights drive:/letter.txt --request
{
  "fileId": "7c1d9e52-4a3b-4f60-8d2e-5b6c7d8e9f01",
  "versionId": "8d2e0f63-5b4c-4071-9e3f-6c7d8e9f0a12",
  "summary": "A letter from Ann about an invoice due in May.",
  "language": "en",
  "suggestedLabels": [],
  "truncated": false,
  "outdated": false,
  "models": ["chat-v1"],
  "provider": "example",
  "madeAt": "2026-12-22T10:00:00Z"
}
```

The text of a picture is in `text`, which other files do not have; plain output prints it last, indented. Suggested labels, when there are any, get a line of their own; none is on the file until a person attaches it.

The command exits 0 only when it prints insights. Otherwise the message says why:

| What | Exit |
| --- | --- |
| Still being made, or waiting for an AI service that does not answer (the file is sent when it does, which can take hours). With `--json`, stdout also has `{"state": "making"}` or `{"state": "waiting"}` | 1 |
| No insights: nobody asked, or an attempt made none (`reason`) | 1 |
| AI insights are not turned on (`ai_off`), the file is never sent (`ai_not_allowed`), or a limit is reached (`ai_limit`, `rate_limited`) | 1 |
| `--request` without write access | 4 |
| The file's content was destroyed | 5 |

Plain output has no terminal escape sequences, control characters or characters that reorder text: they are removed from everything the AI or the provider wrote. `--json` keeps them, escaped (`\u001b`). There is no option to delete insights; use the web app or the [API](api/insights.md#deleting).

## Sharing

`share` grants, lists and removes permissions on a file or folder: `add` gives a user (`--user SUBJECT`), a group (`--group GROUP_ID`) or the whole organization (`--everyone`) the role `viewer`, `commenter` or `editor`. `list` shows direct grants first, then inherited ones with the folder they come from (`inheritedFrom`); `remove` takes a direct grant's ID. Without share rights on the node these commands exit 4.

```console
$ rustdrive --json share add drive:/report.pdf --user <subject> --role viewer
{
  "id": "7e4f2a90-3c1b-4d58-9f6e-1a2b3c4d5e6f",
  "subject": {
    "type": "user",
    "id": "bob"
  },
  "role": "viewer",
  "grantedBy": "alice",
  "grantedAt": "2026-12-05T10:00:07Z"
}
$ rustdrive share list drive:/report.pdf
7e4f2a90-3c1b-4d58-9f6e-1a2b3c4d5e6f  viewer  user:bob  granted 2026-12-05T10:00:07Z by alice
$ rustdrive --json share list drive:/report.pdf
[
  {
    "id": "7e4f2a90-3c1b-4d58-9f6e-1a2b3c4d5e6f",
    "subject": {
      "type": "user",
      "id": "bob"
    },
    "role": "viewer",
    "grantedBy": "alice",
    "grantedAt": "2026-12-05T10:00:07Z"
  }
]
$ rustdrive --json share remove drive:/report.pdf <permission-id>
{
  "removed": "7e4f2a90-3c1b-4d58-9f6e-1a2b3c4d5e6f"
}
```

`link` creates, lists and revokes share links. `create` prints the URL and the expiry; `--role` is `view` (default), `comment` or `edit`, `--expires` a lifetime such as `7d`, `12h` or `30m` (the server's maximum by default), `--max-downloads N` caps downloads, and `--password-stdin` reads a password from stdin, never from the command line. The URL and token are shown only once. `revoke` revokes a link only if it belongs to the node named, so a mistyped path never revokes another node's link.

```console
$ rustdrive link create drive:/report.pdf --expires 7d
https://drive.example.com/s/q7Lr2YxK0vTn3mWc8aBdEf9gHiJkLmNoPqRsTuVwXyZ
expires: 2026-12-12T10:00:08Z
$ rustdrive --json link create drive:/report.pdf --role view --expires 12h --max-downloads 5 --password-stdin < ./password.txt
{
  "link": {
    "id": "1b2c3d4e-5f60-4718-9a0b-c1d2e3f4a5b6",
    "fileId": "2c9d3f7e-8a1b-4e6f-9c2d-5b7a1e0f3d42",
    "role": "view",
    "expiresAt": "2026-12-05T22:00:09Z",
    "hasPassword": true,
    "maxDownloads": 5,
    "downloads": 0,
    "createdBy": "alice",
    "createdAt": "2026-12-05T10:00:09Z",
    "revokedAt": null
  },
  "url": "https://drive.example.com/s/Zy9XwVuTsRqPoNmLkJiHgF8eDcBa7Wm3nTv0KxY2rLq",
  "token": "Zy9XwVuTsRqPoNmLkJiHgF8eDcBa7Wm3nTv0KxY2rLq"
}
$ rustdrive --json link list drive:/report.pdf
[
  {
    "id": "1b2c3d4e-5f60-4718-9a0b-c1d2e3f4a5b6",
    "fileId": "2c9d3f7e-8a1b-4e6f-9c2d-5b7a1e0f3d42",
    "role": "view",
    "expiresAt": "2026-12-05T22:00:09Z",
    "hasPassword": true,
    "maxDownloads": 5,
    "downloads": 0,
    "createdBy": "alice",
    "createdAt": "2026-12-05T10:00:09Z",
    "revokedAt": null
  }
]
$ rustdrive --json link revoke drive:/report.pdf <link-id>
{
  "revoked": "1b2c3d4e-5f60-4718-9a0b-c1d2e3f4a5b6"
}
```

`request` creates, lists and closes upload-only file requests on a folder: people with the URL can upload into it (each uploader gets a subfolder) without seeing anything else. `create` takes `--title`, and optionally `--instructions`, `--expires` and `--max-files`; `close` stops further uploads.

```console
$ rustdrive --json request create drive:/inbox --title "Signed contracts" --instructions "PDF only, please" --expires 14d --max-files 20
{
  "request": {
    "id": "5a6b7c8d-9e0f-4a1b-8c2d-3e4f5a6b7c8d",
    "folderId": "6f1c0a52-7d0e-4c55-b0a4-2a5f3e9d7c10",
    "title": "Signed contracts",
    "instructions": "PDF only, please",
    "maxFileBytes": null,
    "maxFiles": 20,
    "maxTotalBytes": null,
    "allowedMimeTypes": [],
    "requireSignIn": false,
    "expiresAt": "2026-12-19T10:00:10Z",
    "closedAt": null,
    "uploadCount": 0,
    "totalBytes": 0,
    "createdBy": "alice",
    "createdAt": "2026-12-05T10:00:10Z"
  },
  "url": "https://drive.example.com/r/Hk3mPq8sTv1wXy4zAb6cDe9fGh2jKl5nMo7pQr0sTuV",
  "token": "Hk3mPq8sTv1wXy4zAb6cDe9fGh2jKl5nMo7pQr0sTuV"
}
$ rustdrive request list drive:/inbox
5a6b7c8d-9e0f-4a1b-8c2d-3e4f5a6b7c8d  "Signed contracts"  expires 2026-12-19T10:00:10Z  0/20 files
$ rustdrive --json request list drive:/inbox
[
  {
    "id": "5a6b7c8d-9e0f-4a1b-8c2d-3e4f5a6b7c8d",
    "folderId": "6f1c0a52-7d0e-4c55-b0a4-2a5f3e9d7c10",
    "title": "Signed contracts",
    "instructions": "PDF only, please",
    "maxFileBytes": null,
    "maxFiles": 20,
    "maxTotalBytes": null,
    "allowedMimeTypes": [],
    "requireSignIn": false,
    "expiresAt": "2026-12-19T10:00:10Z",
    "closedAt": null,
    "uploadCount": 0,
    "totalBytes": 0,
    "createdBy": "alice",
    "createdAt": "2026-12-05T10:00:10Z"
  }
]
$ rustdrive --json request close drive:/inbox <request-id>
{
  "id": "5a6b7c8d-9e0f-4a1b-8c2d-3e4f5a6b7c8d",
  "folderId": "6f1c0a52-7d0e-4c55-b0a4-2a5f3e9d7c10",
  "title": "Signed contracts",
  "instructions": "PDF only, please",
  "maxFileBytes": null,
  "maxFiles": 20,
  "maxTotalBytes": null,
  "allowedMimeTypes": [],
  "requireSignIn": false,
  "expiresAt": "2026-12-19T10:00:10Z",
  "closedAt": "2026-12-05T10:00:11Z",
  "uploadCount": 0,
  "totalBytes": 0,
  "createdBy": "alice",
  "createdAt": "2026-12-05T10:00:10Z"
}
```

## Change feed

`changes` prints the changes to files you can read since the last run: all your drives, or one with `--drive` (`drive` for your personal drive, or a shared drive's name). The cursor is saved in `~/.local/state/rustdrive/cursor-<organization>[-<drive>]`, so the first run starts at the feed's end and each later run prints only what is new. `--cursor` starts after a given cursor instead and leaves the saved one alone (`--json` output carries `nextCursor` to pass back). `--follow` keeps polling (every second while changes arrive, backing off to ten seconds on a quiet feed) and prints changes as they come, one JSON document per line with `--json` (a change's `fields` depend on its kind, as in [api/changes.md](api/changes.md)); it saves the cursor as it goes, so a restart continues with no gap and no duplicate. A cursor the server has expired exits 5; `--resync` starts again from the feed's end instead.

```console
$ rustdrive --json changes
{
  "changes": [],
  "nextCursor": "01000000006b3a384032323a31373936333835363030a1c4e2f07b5d3e9a8c6f1b2d4e7a9c3f"
}
$ rustdrive cp ./report.pdf drive:/report.pdf
report.pdf
$ rustdrive changes
2026-12-05T10:00:12Z  version.created  2c9d3f7e-8a1b-4e6f-9c2d-5b7a1e0f3d42  alice
$ rustdrive --json changes --cursor <cursor>
{
  "changes": [
    {
      "kind": "version.created",
      "fileId": "2c9d3f7e-8a1b-4e6f-9c2d-5b7a1e0f3d42",
      "driveId": "8c7b6a59-4d3e-4f21-a0b9-c8d7e6f5a4b3",
      "actor": "alice",
      "at": "2026-12-05T10:00:12Z",
      "fields": {
        "mime_type": "application/pdf",
        "number": 2,
        "size": 25,
        "version": "3e2d1c0b-9a8f-4e7d-b6c5-a4b3c2d1e0f9"
      }
    }
  ],
  "nextCursor": "01000000006b3a384032323a31373936333835363030b566e3f0b7a62f94a62ce78c23e19540"
}
$ rustdrive changes --drive drive --resync
$ rustdrive --json changes --follow
```

## Sync

`sync LOCAL REMOTE` makes a remote folder match a local folder: it creates missing folders, uploads new files and changed ones as new versions, and with `--delete` moves remote files missing locally to the trash. It prints the plan it carried out; `--dry-run` prints the plan and changes nothing. Files are compared by size and by the SHA-256 the CLI records in the `cli.sync` metadata namespace after each upload, so a second run uploads nothing.

```console
$ rustdrive sync ./site drive:/site --dry-run
mkdir drive:/site
upload drive:/site/about.html
upload drive:/site/index.html
3 planned (dry run, nothing changed), 0 unchanged
$ rustdrive --json sync ./site drive:/site
{
  "dryRun": false,
  "actions": [
    {
      "action": "mkdir",
      "path": "drive:/site"
    },
    {
      "action": "upload",
      "path": "drive:/site/about.html"
    },
    {
      "action": "upload",
      "path": "drive:/site/index.html"
    }
  ],
  "unchanged": 0
}
$ rustdrive --json sync ./site drive:/site --delete
{
  "dryRun": false,
  "actions": [],
  "unchanged": 2
}
```

## Audit

`audit verify` asks the server to verify the organization's audit hash chain and checkpoint signatures (`--from SEQ` starts at a sequence number). It needs the `drive.admin.audit` permission, which organization admins hold, and a token with the `rustdrive:admin` scope; anyone else gets exit 4. A broken chain prints the report and exits 6, naming the first bad sequence number.

<!-- cli-docs: admin -->
```console
$ rustdrive audit verify
audit chain verified: 42 entries and 1 checkpoints checked, through seq 42
$ rustdrive --json audit verify --from 1
{
  "ok": true,
  "entriesChecked": 42,
  "checkpointsChecked": 1,
  "checkedThrough": 42,
  "firstFailedSeq": null,
  "reason": null
}
```

```console
$ rustdrive audit verify  # exit 4
rustdrive: Forbidden: this operation needs the `rustdrive:admin` scope
```

## Operator commands

`rustdrive admin ...` runs on the server's configuration, with direct access to its database, and is not a client of the API: it takes `--config`, needs no sign-in and always prints plain text. The commands are listed in [operations.md](operations.md#commands). For AI insights ([ai.md](ai.md#operator-commands)):

```sh
rustdrive admin ai status                 # settings, files that wait, each tenant's consent and use
rustdrive admin ai check                  # send each model the built-in sample; exit 1 if one fails
rustdrive admin ai purge --tenant <org>   # delete a tenant's insights; without --tenant, everybody's
```

An organization's administrator consents and withdraws through the API ([api/insights.md](api/insights.md#the-organizations-consent)).

## Storage usage

`usage` prints your stored and pending bytes against your cap, and the organization's against its limit, from `GET /v1/usage` ([storage usage](api/usage.md)). Bytes are logical: every stored version at its uploaded size, trash included; pending bytes are unfinished resumable uploads. A percentage shows only where there is a limit; on a terminal the figures are a panel, yellow from the first warning level (80 % by default) and red at the limit. Every member may run it; it needs a session (exit 3 without one).

```console
$ rustdrive usage
you:          4.0 GiB of 10.0 GiB (40 %), 1.0 GiB pending
organization: 30.0 GiB of 100.0 GiB (30 %)
plan:         pro
enforced:     yes
$ rustdrive --json usage
{
  "tenant": {
    "usedBytes": 32212254720,
    "pendingBytes": 0,
    "limitBytes": null,
    "level": 0,
    "plan": null
  },
  "caller": {
    "usedBytes": 4294967296,
    "pendingBytes": 1073741824,
    "capBytes": null,
    "level": 0
  },
  "enforced": true
}
```

A write the organization's limit or your cap has no room for (`cp`, `sync`, a server-side copy) is refused with HTTP 507 and exits 7, naming whose limit it is and the free space; nothing was stored, and deleting files (then emptying the trash) frees space. A resumable upload is refused when it is created, before any byte is sent, and is not retried:

```text
rustdrive: storage quota exceeded: the organization's storage is full: 1.0 GiB free of 100.0 GiB, 2.0 GiB needed
```

With `--json` the server's problem+json is printed on stderr as it came (`code` `quota_exceeded`, `scope` `tenant` or `user`, `limitBytes`, `usedBytes`, `requiredBytes`) with `"exitCode": 7`. See [storage quotas](quotas.md).

## Colors and styling

On a terminal the CLI draws its human output with Termite, the toolkit of `rustdrive tui`: `ls -l` and the share, link and file-request lists are tables with a bold header row, while `ls` without `-l` stays one name per line with folders colored; `whoami`, `usage` and a new link or file request are panels; status words are colored (green for `granted`, `verified`, `active`, `open`; yellow for `expiring` (within a week), `trashed`, a dry run; red for `revoked`, `expired`, `closed`, `deleted`, `FAILED` and errors). Folders are bold blue, IDs and times dim, sizes human-readable and right-aligned (`ls -l`), and `meta get` prints its JSON in color. Uploads with `cp` and `sync` show Termite's progress bar on stderr, redrawn at most ten times a second and cleared when the transfer ends. For example, `rustdrive ls -l drive:/docs` on a terminal shows (without its colors):

```text
TYPE     SIZE  MODIFIED              ID                                    NAME
dir         -  2026-12-05T10:00:00Z  6b0d9f0e-3c1a-4f7e-9a51-0c3b8e2f4d11  drafts/
file  1.2 KiB  2026-12-05T10:02:13Z  0f6e2a4c-9b7d-4e18-8c3a-5d1f7b9e2a60  notes.txt
```

Styling is on for a stream only when all of these hold; otherwise the CLI prints the plain text shown in the examples above, byte for byte, which is what scripts should read:

- the stream is a terminal: stdout for results, stderr for errors and the progress bar;
- `--json` is off (JSON is never styled);
- `NO_COLOR` is unset or empty ([no-color.org](https://no-color.org));
- `TERM` is not `dumb`.

`--color always` styles human output even into a pipe or a file (`rustdrive --color always ls | less -R`), and `--color never` turns styling off on a terminal; both override `NO_COLOR` and `TERM`. The progress bar is drawn only on a terminal, whatever `--color` says, and is narrowed to the terminal's width so it redraws in place; tables and panels take their natural width and wrap like plain output on a narrower terminal.

`--color` applies to the client commands on this page. The server and operator commands (`serve`, `migrate`, `admin ...`, including `admin keys` and the shard reports) accept it, as they accept `--json`, but always print plain text.

Styling a 200-entry folder both ways (`ls` and `ls -l`) took about 10 ms in a release build (2026-12-12, Apple M-series laptop), within the 50 ms that styling may add to `ls`; Termite does no work before a printer runs. The `styling-budget` job of `cli.yml` checks that bound on every pull request.

## Exit codes

Every command maps its outcome through one table (`crates/cli/src/exit.rs`). The meaning starts with the `title` a `--json` error of the CLI's own carries:

| Code | Meaning |
| --- | --- |
| 0 | Success |
| 1 | Failure: anything else, such as not found, conflict, a refused or expired device code, a local file error, a server error |
| 2 | Usage error: a malformed argument or option (clap's own code), or a command that cannot run as given |
| 3 | Not signed in: no session, or the session or token was refused (HTTP 401); run `rustdrive login` |
| 4 | Permission denied: HTTP 403 |
| 5 | Gone: HTTP 410, such as an expired change-feed cursor (`changes --resync` recovers) or destroyed content |
| 6 | Verification failed: `audit verify` found a broken chain |
| 7 | Storage quota exceeded: HTTP 507, the organization's limit or your cap has no room for the write |

## Local state

| What | Where |
| --- | --- |
| Sessions (access and refresh tokens) | The OS keychain (`keyring`), else `~/.config/rustdrive/tokens.json` (mode 0600); only the file with `RUSTDRIVE_TOKEN_STORE=file` |
| The remembered server | `~/.config/rustdrive/cli.json` |
| Upload resume cache | `~/.cache/rustdrive/uploads.json` |
| Change-feed cursors | `~/.local/state/rustdrive/cursor-<organization>[-<drive>]` |

The CLI renders its styled output with Termite (decision D10, reversed in visual-refresh). `rustdrive-client`, the library under it, and the server crates never depend on Termite; the `termite-free` job of `cli.yml` checks it ([ci.md](ci.md#cliyml-every-pull-request-and-push-to-main)).

## Testing the examples

`crates/cli/tests/e2e_docs.rs` reads this page: each line starting with `$ rustdrive` in a `console` block is a command, the lines after it its output, and a trailing `# exit N` the exit code it must end with (0 otherwise). With `--json`, the printed JSON must have the documented keys at every level and values of the same kind; `null` matches anything. A failing `--json` command's documented output is its problem+json on stderr, compared the same way. A documented non-empty array must be printed non-empty; `[]` documents a list that may be empty. Plain output is not compared. A block runs as a signed-in member unless an HTML comment above it names an admin (`<!-- cli-docs: admin -->`), a new CLI with nobody signed in (`<!-- cli-docs: fresh -->`), or a member of an in-process server that has AI insights turned on (`<!-- cli-docs: insights -->`). The test also fails when a command of the CLI has no example with `--json` output, or when the exit-code table differs from the one the CLI uses.

```sh
cargo test -p rustdrive-cli --test e2e_docs
```

Without `RUSTDRIVE_TEST_SERVER` it runs against the API router served in process over in-memory fakes; `cli.yml` runs it against a served `api,worker` node.
