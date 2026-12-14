## Context

The run recorded in `docs/webdav.md` (macOS 27, Finder and TextEdit, dav role behind TLS) left this trail in `events` for one save of `Acme/SomeFile.md`, all by one user over one app password:

1. MKCOL `Acme/SomeFile.md.sb-2f95bee3-va4WtZ/` (temporary folder)
2. PUT `temp/SomeFile.md`, 0 bytes, then the 486-byte content: a new file node `A` with two versions
3. PUT `temp/._SomeFile.md` (AppleDouble), several versions
4. MOVE `Acme/SomeFile.md` → `Acme/SomeFile.md.sb-2f95bee3-QiC7kN`: `file.renamed` on the original `B`
5. MOVE `Acme/._SomeFile.md` → `Acme/._SomeFile.md.sb-2f95bee3-QiC7kN`
6. MOVE `temp/SomeFile.md` → `Acme/SomeFile.md`: `file.moved` on `A` (the name is free, so nothing is overwritten)
7. MOVE `temp/._SomeFile.md` → `Acme/._SomeFile.md`
8. DELETE of the temporary folder (trashed)
9. DELETE `Acme/SomeFile.md.sb-2f95bee3-QiC7kN`: `B` to the trash
10. DELETE `Acme/._SomeFile.md.sb-2f95bee3-QiC7kN`

Each request did what it asked. The identity of the file was still lost.

## Decisions

- **S1. Merge at the DELETE of the backup, WebDAV only.** Step 9 is the first moment the intent is certain: the app threw the original away because the new file replaces it. Earlier steps cannot be told apart from an ordinary rename or move. `fs::tree::remove` (the dav-server `remove_file`) calls `usecases::tree::merge_safe_save` before `trash_node`. `remove_dir` passes a zero window. REST, MCP and S3 deletes do not call it.
- **S2. The durable event log is the only state (D9).** No in-memory tracking: the requests of one save may reach different nodes. The use case asks for the events of one node, of the placement kinds (`file.created`, `file.moved`, `file.renamed`, `file.restored`), since `now - window`. The new port method is `EventReader::recent_for_node`. Postgres reads it through the existing `events_by_time` index (`at >= $since`, then tenant, node and kind), so the cost is bounded by the window. No index or migration is added. It reads committed events directly. The watermark is not needed: a client's earlier request has committed before its next one starts.
- **S3. The rule.** With `B` the file being deleted and `ctx.subject` the caller:
  - (a) `B`'s last placement event in the window is `file.renamed` by the caller, whose `name.new` is `B`'s current name. Its `name.old` is `N`. `file.renamed` is only written for a rename in place, so the folder is the same.
  - (b) `B`'s folder has a live child `A` named `N`, a file other than `B`. `A`'s last placement event in the window is later in sequence than (a), was made by the caller, and is not `file.restored`. So `A` was created at `N`, or moved or renamed there, after `B` left. Ordering uses `seq`, which is monotonic per tenant (the change feed relies on it); the window uses `at`.
  - (c) The checks under S5 pass.
  
  File names play no part beyond `N`, so `.sb-` is not special and the AppleDouble pair follows the same rule on its own.
- **S4. One transaction, re-checked under row locks.** Finding the candidate is a read, then rolled back. Authorization comes next and needs Pyloros, so it runs outside any transaction: `authz.node_access` must allow write on both `B` and `A`. No `authz.denied` is written, because the caller asked to delete `B` and was not refused anything. Then one transaction locks both rows in ID order (two merges cannot deadlock), checks that both are still live files in place, runs S5 and S6, and applies S7. Any failed condition rolls back and returns `false`, and the DELETE trashes `B` exactly as before. Storage errors propagate as before (`503`).
- **S5. What blocks the merge.** Things whose loss or bypass would surprise:
  - **Attached to `A`'s ID** (they would go with it): direct grants (`PermissionRepo::list_for_nodes`), share links (revoked ones included), comment threads, annotations, labels, metadata documents (including `dav.props`), stars by anyone (new `StarRepo::starred_by_anyone`), IPFS pins, Arweave archives.
  - **Versions:** a labelled or kept-forever version of `A`, or more than 100 versions. `A`'s other versions are deleted, and keep-forever is the retention marker. There is no legal-hold feature to check.
  - **Locks:** any WebDAV lock on `A` itself, even the caller's (deleting `A` would drop it through the `dav_locks` cascade); another user's lock that a rename of `B`, a removal of `A` or a new version of `B` must pass (`locks::ensure_detachable` on both).
  - **Content:** `A`'s current blob must be `active`. When `B` is below a confidential folder, the blob must have no locator, meaning it was stored with a random key as an upload there would be; a deduplicated blob is refused (shared helper `upload::below_confidential_folder`).
  - **Quarantine** needs no check: a quarantined node is invisible to `find_child`, so it is never a candidate.
- **S6. Blob reuse, not a copy.** A blob's DEK is per blob, wrapped by the tenant KEK (D3, D8), and blobs are reference-counted per tenant. Version restore and COPY already point new versions of other nodes at an existing blob. So `B`'s new version references `A`'s current blob, with `add_refs(+1)` written before `A` is deleted. Deleting `A`'s versions then releases one reference each (`-1`), through the same `remove_part` the permanent delete uses. The counts stay exact, and blob GC still collects only blobs at zero. No byte is read or written in the blob store.
- **S7. `A` is deleted permanently, not trashed.** Trashing `A` would leave a second `SomeFile.md` with the new content in the trash: the confusing duplicate this change removes. Nothing is lost by purging: the content now lives in `B`'s new version, and S5 guarantees nothing else hangs on `A`. Only `A`'s earlier versions go (TextEdit's empty placeholder, earlier AppleDouble writes), all written by the caller within the window. The delete reuses `tree::parts::remove_part` with a part size of 1. That deletes the node, its versions and stars, releases the blob references and enqueues the `parent` relationship delete through the outbox, as a permanent delete does. A permanent delete normally needs manage access. Here write access on `A` is enough: `A` is the caller's own new file from seconds ago, and the user-visible operation is replacing `B`'s content, which needs write.
- **S8. The effect and its events (D9).** In order:
  1. A new version of `B` with `A`'s current version's blob, size and MIME type (number `next_number`, no label, not kept forever, created by the caller now).
  2. `A` deleted.
  3. `B` renamed back to `N` (`ensure_name_free` after `A` is gone), touched once.

  The events, appended last: `file.deleted` for `A` (audited as the kind always is, `nodes: 1`, `reason: dav_safe_save`, `merged_into: B`); `version.created` for `B` (`version`, `number`, `size`, `mime_type`, `merged_from: A`); `file.renamed` for `B` (`name` old and new). These are what the version-restore, delete and rename use cases write, so the change feed, webhooks, the audit log and decision-cache invalidation stay coherent.
- **S8a. What a WebDAV client sees.** Every path holds after the merge the same current content as without it: `N` has the saved bytes and the backup path is gone. What differs is identity and history, plus `B`'s dead properties (`dav.props`, metadata of `B`), which now show at `N`. They are the original's, as after a PUT over it. `A` can have none (S5).
- **S9. Hooks are not run again.** The merged version is the content of an upload that already passed the pre-commit hooks of its target (inside `B`'s folder for TextEdit) and enqueued its post-commit hooks. Version restore does not run hooks either. A hook that writes metadata onto `A` blocks the merge by S5. That is the safe side: the save then behaves as it did before this change.
- **S10. The setting.** `dav.safe_save_window_seconds` lives in `DavConfig` and `DavSettings`, not the application `Settings`: only the WebDAV interface uses it, and it passes the window to the use case. Default 30 seconds (the recorded save took a few). Bounded to 0..600 at startup: a longer window only widens what a DELETE may take for a save. `0` turns the merge off.

## Ports and adapters

| Port | Method | Adapters |
| --- | --- | --- |
| `EventReader` | `recent_for_node(tenant, node, kinds, since)` | `PgTx` (`events_read.rs`), `FakeTx` |
| `StarRepo` | `starred_by_anyone(tenant, node)` | `PgTx` (`stars.rs`), `FakeTx` |

Everything else the use case reads or writes goes through existing ports: `TreeRepo`, `VersionHistory`, `VersionWriter`, `BlobRepo`, `PermissionRepo`, `ShareLinkRepo`, `CommentRepo`, `AnnotationRepo`, `LabelRepo`, `MetadataRepo`, `IpfsPinRepo`, `ArweaveArchiveRepo`, `DavLockRepo`, `EventWriter` and `AuthzPort`. The `.sqlx` offline cache gains the two new queries. They were produced with `cargo sqlx prepare --workspace` against a throwaway, freshly migrated database, and no other entry changed.

## Risks

| Risk | Mitigation |
| --- | --- |
| A deliberate "rename away, put a new file in place, delete the old one" by one user within 30 s is merged, though the user wanted a new identity | That is the same intent as a safe save, and nothing is lost: the content and the history survive on one node. `0` turns it off. |
| Data attached to the new file is lost | Every attachment kind blocks the merge (S5), and the merge only removes what S7 lists |
| Blob reference counts drift and GC deletes live content | `+1` before the delete's `-1`, in one transaction; covered by fake and Postgres tests that compare counts with versions |
| A lock is bypassed | The same `ensure_detachable` checks as rename and delete, plus any lock on the new file blocking |
| Confidential content is stored outside its rules | A deduplicated blob never becomes a version below a confidential folder |
| An extra query on every WebDAV DELETE of a file | One indexed time-range read of a few seconds of events. Folders and a zero window skip it |
| Concurrent change between the read and the transaction | Both rows locked and every condition checked again inside the transaction |
| Node clock versus database clock | The window is compared with the database's event time; a skew of seconds only shifts a 30-second window |

The phase 4 risk commitment (WebDAV over TLS only, scoped and revocable app passwords) is unchanged.
