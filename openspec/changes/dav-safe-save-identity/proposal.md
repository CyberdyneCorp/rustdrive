## Why

A real macOS 27 Finder run against the dav role showed that a TextEdit save replaces the file with a new node. TextEdit saves safely, and so does any app that uses Apple's safe save over WebDAV. It writes the new content to a new file in a temporary folder, renames the original `N` to a backup name, moves the new file to `N`, and deletes the temporary folder and the backup. Each request is handled correctly in isolation. The result is still wrong: `N` is a new node with a new ID and only the new versions. The original, with its version history and everything keyed by its ID (grants, share links, comments, annotations, labels, metadata, stars), sits in the trash under the backup name.

This is a phase 4a (S3 + WebDAV, [ROADMAP.md](../../../ROADMAP.md)) bug fix. It extends that phase without a new roadmap row, like the other post-phase-9 changes.

## What Changes

- A WebDAV DELETE of a file checks the durable event log for the safe-save pattern before trashing. The pattern: the file was renamed away from `N` within its folder; a new file then arrived at `N` (created there, or moved or renamed in); and the same user did both and now sends the DELETE, all within `dav.safe_save_window_seconds`. When nothing else stands in the way, the new file is merged into the backup in one transaction. Its current version becomes the backup's next version, sharing the blob. The new file is deleted permanently. The backup takes `N` back. The DELETE still answers `204`.
- The merge is refused, and the DELETE trashes as before, when anything would be lost or bypassed: something attached to the new file's own ID, a lock (another user's lock on either file, or any lock on the new file), missing write access to either file, a labelled or kept-forever version of the new file, an inactive blob, or a deduplicated blob landing below a confidential folder.
- New setting `dav.safe_save_window_seconds`: default `30`, `0` turns the merge off, range `0` to `600`. Env form `RUSTDRIVE_DAV__SAFE_SAVE_WINDOW_SECONDS`.
- Two new port reads: `EventReader::recent_for_node` (the events of one node of given kinds since a time) and `StarRepo::starred_by_anyone`. Both have Postgres and fake implementations and `.sqlx` entries.
- `docs/webdav.md` gains a "Safe saves" section and corrects the Finder note. `docs/operations.md` documents the setting.

## Capabilities

### Modified Capabilities
- `webdav-api`: "Class 1 operations" names the DELETE exception. New requirement "Safe saves keep the file's identity".

## Non-goals

- Matching on file names: the `.sb-` pattern is not special. The rule is the rename-away, new-file-in-place, delete-backup triple, bounded by the same user and the window.
- REST, MCP and S3 deletes: they never merge.
- Saves where the backup is never deleted: nothing happens, as today.
- Folders, and saves where the new file already has its own grants, links, comments or other attachments: no merge. Moving those over is a different, riskier feature.
- Keeping the new file's earlier versions (such as TextEdit's empty placeholder): only its current version moves to the backup.
- Running upload hooks again on the merged version: the content already passed them when it was uploaded (see design).
- Re-running the desktop TextEdit check against the fixed build: the recorded sequence is replayed in tests. A person with macOS still has to repeat a TextEdit save on a mounted drive; that is the open task 4.1 of this change.

## Impact

- `crates/application/src/usecases/tree/safe_save.rs` (new use case `merge_safe_save`), `usecases/upload/target.rs` (shared confidential-ancestor check), the ports `event_reader.rs` and `star_repo.rs`, and their fakes.
- `crates/adapters/postgres/src/{events_read,stars}.rs`, plus two `.sqlx` query files.
- `crates/interfaces/webdav/src/{handler.rs,fs.rs,fs/tree.rs}`: `DavSettings::safe_save_window_seconds`, and DELETE calls the merge.
- `crates/bin/rustdrive/src/config{.rs,/dav.rs}`: the setting and its bound.
- No migration, no API, OpenAPI or web change.
