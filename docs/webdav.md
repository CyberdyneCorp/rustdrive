# WebDAV endpoint

The `dav` role serves the drive over WebDAV, so desktop file managers (macOS Finder, Windows Explorer), `davfs2` and `rclone` can mount it without a Rustdrive client. Like the [S3 endpoint](s3.md) it is a protocol layer only: every request runs the REST API's use cases, so writes are encrypted, versioned, evented and audited, and the caller's access is checked by the same authorization (ReBAC). The spec is `webdav-api` (phase 4a, design D-4a.3, decisions C12 to C14 of D-4a.6).

The code:

- `crates/interfaces/webdav/`: the `/dav` router (`handler.rs`), Basic authentication (`auth.rs`), the TLS rule (`tls.rs`), the filesystem over the use cases (`fs/`), dead properties (`props.rs`) and locks (`locks.rs`).
- `crates/application/src/usecases/object_paths/`: drives and paths to nodes, and the credential-scope checks, shared with S3.
- `crates/application/src/usecases/dav_locks/`: locks in the shared `dav_locks` table and the `dav.lock_sweep` singleton.

## Endpoint and authentication

`rustdrive serve --role dav` listens on `dav.listen` (default `0.0.0.0:8082`) and serves `/dav/`.

- **HTTPS only.** Rustdrive listeners speak plain HTTP behind a TLS proxy. The dav role accepts a request only when it comes from an `api.trusted_proxies` peer with `X-Forwarded-Proto: https`; anything else is `403` before the credentials are read, so a password never travels in clear text. `dav.allow_insecure_http = true` lifts the rule for development and logs a warning at startup.
- **HTTP Basic with an [app password](access-keys.md)** (an access key of kind `webdav`): the user name is the key ID (`RDK…`), shown with the password when it is created; the password is the 32-character secret. The Pyloros account password and OAuth tokens are never accepted. A missing, wrong, revoked or expired password is `401` with `WWW-Authenticate: Basic realm="rustdrive"`; too many failures for the key or the client address are `429` with `Retry-After`.
- Verified passwords are cached per node for `access_keys.cache_seconds`, so a mount does not run Argon2id on every request; a revocation evicts them on every node at once.

## Namespace

| URL | What it is |
| --- | --- |
| `/dav/` | The drives the caller can read, as folders |
| `/dav/personal/…` | The caller's own personal drive |
| `/dav/<slug>/…` | A shared drive, by its slug (the [S3 bucket name](s3.md#buckets-and-keys)) |

Other users' personal drives and S3 bucket aliases do not appear. Only nodes the caller can read are listed; trashed nodes are hidden. A path to a node the caller cannot read is `404`, the same answer as for a missing one.

An app password rooted at a folder sees **that folder as `/dav/`**: `/dav/plan.md` is the file `plan.md` in the folder, and nothing outside the folder has a URL. The root itself cannot be deleted or moved (`403`; a namespace rule, not an authorization decision, so it is not audited). A Request-URI whose dot segments (raw or percent-encoded) climb above `/dav/` is `400`; a `COPY` or `MOVE` `Destination` that does is `502` (another namespace, RFC 4918 section 9.8.5). Neither reaches anything outside the folder.

## Methods

The endpoint implements WebDAV Class 1 and 2 (dav-server advertises `DAV: 1,2,3,sabredav-partialupdate`):

| Method | Behaviour |
| --- | --- |
| `OPTIONS`, `PROPFIND` | `Depth: 0` and `1`. `Depth: infinity` is refused with `403` and the `propfind-finite-depth` precondition |
| `GET`, `HEAD` | The current version's plaintext; one `Range` |
| `PUT` | A new file, or a new version of the existing file (its ID is kept). Large or unknown-length bodies stream through an internal resumable session |
| `DELETE` | Moves the file or folder to the trash, restorable from the app or the REST API. A file that is the backup of a [safe save](#safe-saves) takes the saved file into itself instead. Content under a [legal hold](retention.md) is trashed like any other |
| `MKCOL` | Creates a folder; a missing parent is `409` |
| `COPY` | Copies a file, or a folder with its subtree in one step (`Depth: infinity`); a copy reuses the blob. A `Depth: 0` copy of a confidential folder is `403` |
| `MOVE` | Renames or moves; the node keeps its ID, versions and grants |
| `PROPPATCH` | Dead properties (outside the `DAV:` namespace) are stored in the node's `dav.props` metadata namespace and returned by `PROPFIND`; live properties are read-only |
| `LOCK`, `UNLOCK` | Exclusive and shared write locks, depth 0 or infinity, timeouts up to `dav.max_lock_seconds` (default 3600), refresh, `If` header tokens. A `LOCK` on an unmapped URL creates an empty file |

`COPY` and `MOVE` onto an existing destination (`Overwrite: T`) are checked whole first: if anything refuses (another drive, the source's own subtree, a lock, the credential's root), nothing changes; otherwise the destination goes to the trash as one entry.

**Storage quotas.** A `PUT` or `COPY` that would take the organization past its storage limit, or the user past their cap, is `507 Insufficient Storage` with the reason as plain text, naming which one and the free bytes (`your storage cap is reached: 2 of 10 bytes free, 5 needed`). A `PUT` whose length is known (`Content-Length`, or Finder's `X-Expected-Entity-Length`) is refused before any body byte is read; a larger one is refused when its upload session reserves the bytes. `GET`, `PROPFIND`, `MOVE`, `MKCOL`, `DELETE` and locks are never refused for quota, so a full organization can still reorganize and free space. `PROPFIND` answers the RFC 4331 properties on collections: `DAV:quota-used-bytes` and `DAV:quota-available-bytes` for whichever scope leaves the caller less room, the organization's limit or their own cap. Without any limit (or before the organization's usage is first reconciled) only `DAV:quota-used-bytes` is answered, the caller's own bytes, and `DAV:quota-available-bytes` is absent, so clients show no misleading free space.

**Kept content.** Nothing a client sends over WebDAV deletes for good, except the merge of a safe save, which is not made for a file the organization must keep. A request that would still lose such content is `403` with `this content is kept by your organization's retention rules` as plain text, and changes nothing.

**Locks are central.** They live in the database (`dav_locks`), so a lock taken through one node is enforced on every node, and by the REST API and MCP too: a write to a node locked by another user is `423 Locked`, and so is adding to, or moving out of, a folder locked by another user. The lock owner's REST and MCP writes pass (they cannot send an `If` header); WebDAV clients must present the token. Expired locks stop applying at once and the `dav.lock_sweep` worker singleton deletes them.

### Safe saves

Apps that save atomically over WebDAV never write over the file. macOS TextEdit, and any app using Apple's safe save, saves `Acme/notes.md` like this: it writes the new content to a new file in a temporary folder, renames `notes.md` to a backup name (`notes.md.sb-…`), moves the new file to `notes.md`, deletes the temporary folder and deletes the backup. The AppleDouble file `._notes.md` goes through the same steps. Each request is right on its own. But without help, the saved `notes.md` would be a new node: new ID, only the new version. The original, with its version history and everything attached to it (grants, share links, comments, annotations, labels, metadata, stars), would end up in the trash under the backup name.

The DELETE of the backup puts it right. Before trashing a file, the endpoint reads the event log (so it does not matter which nodes served the requests). It merges when all of these hold within `dav.safe_save_window_seconds` (default 30):

1. The file's last placement change was a rename in its folder, from name `N`, by the user who now deletes it.
2. That folder holds a live file named `N` that got there after the rename by being created, moved or renamed there, by the same user.
3. That new file has nothing attached to its own ID: no grants, share links, comments, annotations, labels, metadata documents, stars, IPFS pins, Arweave archives, labelled or kept-forever versions, or WebDAV lock. No other user's lock covers either file. The user can write both. And the new file's content may live in the backup: below a confidential folder, only content stored with a random key qualifies.
4. Neither file is kept by a [legal hold](retention.md), also one lifted less than 7 days ago: the merge deletes the new file for good.

The merge runs as one transaction. The new file's current version becomes the backup's next version and shares its blob (one more reference, like a version restore). The new file is deleted for good, with its versions. Its earlier versions, such as the empty placeholder TextEdit writes first, are dropped. The backup takes the name `N` back. The DELETE answers `204` as before. The events are `file.deleted` for the new file (audited, `reason: dav_safe_save`, `merged_into` naming the original), then `version.created` (`merged_from` naming the new file) and `file.renamed` for the original. So `N` keeps its ID, its whole history plus the new version, and everything attached to it, and the trash holds no copy of either file.

The merge is not made when any condition fails: steps by another user, a backup deleted after the window, a new file restored from the trash, something attached to the new file, a legal hold on either, or folders. Then the DELETE trashes the backup as it always did. The same happens when the app never deletes the backup. File names play no part, so `.sb-` is not special. Only WebDAV DELETE merges; REST, MCP and S3 deletes never do. `dav.safe_save_window_seconds = 0` turns the merge off.

The code is `crates/application/src/usecases/tree/safe_save.rs`. The recorded TextEdit sequence is replayed in `crates/interfaces/webdav/tests/safe_save.rs`.

**Metadata.** `dav.props` is readable by everyone who can read the node (REST `GET /v1/files/{id}/metadata/dav.props`, MCP, search), but only the WebDAV endpoint writes it; the REST API and MCP answer `403`.

## Credential scope

| Request | Read-only password | Folder password |
| --- | --- | --- |
| `PROPFIND`, `GET`, `HEAD` | Allowed | Inside its folder only (it is `/dav/`) |
| `PUT`, `DELETE`, `MKCOL`, `COPY`, `MOVE`, `PROPPATCH`, `LOCK` | `403`, written to the audit log as `authz.denied` | Inside its folder only; its root cannot be deleted or moved |

A refused request changes nothing. A password whose owner may only read a folder cannot write it, whatever the password's scope. The matrix of every method against these scopes is `crates/interfaces/webdav/tests/scope_matrix.rs`.

## Mounting

The examples use `https://dav.example.com/dav/`, a key ID `RDKEXAMPLEEXAMPLEEX` and its app password. Create the password in the web app (Settings → Access keys, kind WebDAV) or with `POST /v1/access-keys` and `"kind": "webdav"`.

### macOS Finder

1. Finder → Go → Connect to Server (⌘K).
2. Server address: `https://dav.example.com/dav/`, then Connect.
3. Connect as Registered User: the key ID as the name, the app password as the password. Optionally remember it in the keychain.

The drives appear as folders. Finder writes `.DS_Store` and `._*` (AppleDouble) files next to what it copies; they are ordinary files in the drive. To avoid `.DS_Store` on network volumes: `defaults write com.apple.desktopservices DSDontWriteNetworkStores -bool true`.

### Windows Explorer

1. This PC → Map network drive (or Add a network location).
2. Folder: `https://dav.example.com/dav/` (or `\\dav.example.com@SSL\dav\`).
3. Enter the key ID and the app password when asked.

The WebClient service must be running (`sc config WebClient start= auto`, then `net start WebClient`). Windows allows Basic authentication over HTTPS only, which is what the endpoint requires. Explorer refuses files above 50 MB by default; raise `FileSizeLimitInBytes` under `HKLM\SYSTEM\CurrentControlSet\Services\WebClient\Parameters` (up to `4294967295`) and restart WebClient.

### Linux (davfs2)

```bash
sudo apt install davfs2
sudo mkdir -p /mnt/rustdrive
echo 'https://dav.example.com/dav/ RDKEXAMPLEEXAMPLEEX <app password>' | sudo tee -a /etc/davfs2/secrets
sudo chmod 600 /etc/davfs2/secrets
sudo mount -t davfs https://dav.example.com/dav/ /mnt/rustdrive -o uid=$(id -u),gid=$(id -g)
```

Or in `/etc/fstab`: `https://dav.example.com/dav/ /mnt/rustdrive davfs user,noauto,uid=1000,gid=1000 0 0`. davfs2 takes WebDAV locks on files it opens for writing (`use_locks 1`, the default), which the endpoint supports; it uploads a file when it is closed.

### rclone

```ini
# ~/.config/rclone/rclone.conf
[rustdrive-dav]
type = webdav
url = https://dav.example.com/dav/
vendor = other
user = RDKEXAMPLEEXAMPLEEX
# The output of: rclone obscure '<app password>'
pass = ...
```

```bash
rclone lsd rustdrive-dav:
rclone copy ./notes rustdrive-dav:personal/notes
rclone mount rustdrive-dav:personal ~/rustdrive --vfs-cache-mode writes   # FUSE (macFUSE on macOS)
```

- Obscure the password yourself and pass it with `--no-obscure` when scripting `rclone config create`: an app password is base32, which rclone may take for an already obscured value and store garbled (every request is then `401`).
- The endpoint offers no checksums over WebDAV, so `rclone check` compares sizes (`--size-only`).
- The endpoint does not keep a client's modification time (`getlastmodified` is the upload time), so rclone compares sizes and times: a changed file of the same size and an older local time is skipped. Use `--ignore-times` (or the S3 remote, which keeps rclone's times in metadata) when that matters.
- The S3 remote is the other choice for bulk transfers ([s3.md](s3.md#rclone)).

### Against the compose stack

Run a node with the s3 and dav roles next to the dev stack as [s3.md](s3.md#against-the-compose-stack) shows (with `RUSTDRIVE_DAV__ALLOW_INSECURE_HTTP=true`, since there is no TLS proxy), create an app password for the seeded member, and use `url = http://127.0.0.1:8082/dav/` in the rclone remote (an S3 key and `endpoint = http://127.0.0.1:8081` for the S3 remote). Finder, Explorer and davfs2 refuse Basic authentication over plain HTTP or warn about it; put a local TLS proxy in front (for example `caddy reverse-proxy --from localhost:8443 --to 127.0.0.1:8082`, with `api.trusted_proxies = ["127.0.0.1/32"]` and without the insecure flag) and connect to `https://localhost:8443/dav/`.

## Client checklist

Run per release against a node behind TLS (or the compose stack, above), with one app password (read-write, no root) and one read-only password. Record the client version, the date and the result of each step.

| # | Step | Expected |
| --- | --- | --- |
| 1 | Mount `/dav/` with the read-write password | The drives appear (`personal` and the shared drives' slugs) |
| 2 | A wrong password | Refused (`401`), the client asks again |
| 3 | Browse into `personal`, open a file | Content as uploaded through the web app |
| 4 | Copy a folder of a few files (one above 100 MB) in | Every file appears in the web app with the same size; a large file arrives whole |
| 5 | Copy a file over an existing one | The web app shows a second version of the same file |
| 6 | Rename a file, move it into another folder | Same file ID and versions in the web app |
| 7 | Create a folder, delete a file and a folder | The folder appears; the deleted items are in the web app's trash |
| 8 | Open a file for editing in an app that takes a WebDAV lock (Word, LibreOffice; TextEdit does not, see the notes below), and write it through the REST API as another user who can edit it meanwhile | That REST write is refused (`423`) while the lock is held (the lock owner's own REST writes pass); the desktop save succeeds |
| 9 | Mount with the read-only password and try to copy a file in | Refused; nothing is created |
| 10 | Revoke the password in the web app, then browse | The next request is refused (`401`) |
| 11 | Unmount | Clean; no lock is left (a web-app edit of a file the client had open succeeds) |

### Results

"Observed" lists only what was seen happen; a step is not counted as passed when its check (a mount, a web-app view) was not made.

Finder notes from that run:

- **TextEdit saves safely.** It writes the new content to a new file in a temporary folder, renames the original to `<name>.sb-<random>`, moves the new file to the original name and deletes the renamed original. The node in that run predates the fix, so each saved file became a new node (new ID, only the new version). The original, with its version history, went to the trash under the `.sb-` name, and shares, links, comments and labels on it stayed on the trashed node. Since change `dav-safe-save-identity`, the DELETE of the renamed original merges the new file into it instead: the file keeps its ID, its history gains the new version, and nothing is left in the trash. The window is `dav.safe_save_window_seconds` (default 30, `0` turns the merge off); see [Safe saves](#safe-saves). The recorded sequence is replayed by `crates/interfaces/webdav/tests/safe_save.rs`. A desktop TextEdit save has not been re-run against the fixed build yet. Other apps that save atomically over WebDAV take the same path.
- **TextEdit takes no lock**, and macOS warns that the volume "does not support permanent version storage" when a document is closed: that is macOS' own local version store, which network volumes never have; Rustdrive keeps versions on the server.
- **A saved password sticks.** Once Finder stores an app password in the login keychain, it reconnects with it silently; to try another password or key, delete the `localhost` network password in Keychain Access (login keychain).
- **A revoked password leaves a dead mount.** Finder does not drop or re-ask on `401` for a mounted volume; eject it (or `diskutil unmount /Volumes/<name>`) and connect again.

| Client | Version | Date | Observed | Not run |
| --- | --- | --- | --- | --- |
| macOS Finder | macOS 27.0 (Golden Gate), MacBook Pro M2 Max | 2026-12-13 and 2026-12-14 | Compose stack, node with `--role api,worker,s3,dav` behind a local Caddy TLS proxy (`https://localhost:8443/dav/`, `api.trusted_proxies = ["127.0.0.1/32"]`, no insecure flag), one read-write and one read-only app password of the seeded member. Results read from the database. 1: mounted; `acme` and `personal` listed. 2: a wrong password was refused and Finder asked again. 3: files opened. 4: folders and files copied in, an 81,106,559-byte video and a 13,503-byte PDF arrived at full size. 5: a file written over got a second version. 6: a rename then a move into another folder kept the file ID and its version. 7: a new folder was created; a deleted file and a deleted folder (with its contents) went to the trash. 8: TextEdit took no lock (`dav_locks` stayed empty while the file was open), so its open file blocks nothing; the lock rule itself was checked with a `LOCK` sent by `curl` as the member on a file shared with the admin: the admin's REST write was `423` while locked and `201` after `UNLOCK`, the member's (lock owner's) was `201` while locked; TextEdit's save succeeded. 9: with the read-only password a copy was refused (Finder's message says "permission to read") and nothing was created. 10: after the revocation the server answered `401`; Finder kept the mount and showed "There was a problem connecting" instead of asking again, until it was unmounted. 11: unmounted cleanly; no lock left | Word or LibreOffice for the desktop half of 8 (an app that does lock) |
| Windows Explorer | — | — | — | Every step: to be run by a person on Windows |
| davfs2 | — | — | — | Every step: to be run by a person on Linux |
| rclone (WebDAV remote) | v1.69.1, macOS arm64 | 2026-12-05 | Compose stack, node with `--role api,worker,s3,dav` over plain HTTP (`dav.allow_insecure_http`), read-write password only. `lsd` listed the drives; `copy` of 3 files (one 120 MB), `ls`, `cat`, `copyto` back (byte-identical), `moveto`, `mkdir`, `rmdirs`, `delete`, `sync`, `check --size-only` and `purge` succeeded. These cover the transfer half of steps 3, 4 and 7 | 1 (no mount: `rclone mount` needs macFUSE, `nfsmount` needs root on macOS), 2, 5 and 6 (the web-app checks), 7's trash check, 8, 9 and 10 (no read-only or revoked password was tried over WebDAV), 11 |
| rclone (S3 remote) | v1.69.1, macOS arm64 | 2026-12-05 | Same node; needs `list_version = 2`. The same commands succeeded; a 120 MB multipart upload (16 MiB parts, 4 in parallel) read back byte-identical (transfer half of 3, 4 and 7); a read-only key's `copyto` was `403 AccessDenied` (9); after revoking the key, the next `ls` was `403 InvalidAccessKeyId` (10) | 1 (no mount, as above), 2, 5 and 6 (the web-app checks), 7's trash check, 8, 11 |

## Configuration

The `dav.*` settings in [operations](operations.md#configuration):

| Key | Default |
| --- | --- |
| `dav.listen` | `0.0.0.0:8082` |
| `dav.allow_insecure_http` | `false` |
| `dav.max_lock_seconds` | `3600` |
| `dav.safe_save_window_seconds` | `30` |

Authentication also uses the `access_keys.*` settings and `api.trusted_proxies`.
