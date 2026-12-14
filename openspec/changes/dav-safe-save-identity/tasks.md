## 1. Detection and merge (application)

- [x] 1.1 `EventReader::recent_for_node` (events of one node, of given kinds, since a time, in sequence order) in the port, the fake and Postgres (by `events_by_time`), with its `.sqlx` entry; Postgres test: window, kinds, node and tenant filters and order
- [x] 1.2 `StarRepo::starred_by_anyone` in the port, the fake and Postgres, with its `.sqlx` entry; Postgres test in the stars test
- [x] 1.3 `usecases::tree::merge_safe_save`: candidate from the event log (rename away by the caller, then a create, move or rename into the old name by the caller, both within the window), write access on both files without `authz.denied`, one transaction that locks both rows in ID order and checks them again, refuses on any attachment, lock, kept or labelled version, inactive blob or deduplicated blob below a confidential folder, then adds the version over the shared blob, deletes the saved file with `remove_part`, renames the backup back and appends `file.deleted`, `version.created` and `file.renamed`
- [x] 1.4 `upload::below_confidential_folder` shared with the upload path
- [x] 1.5 Unit tests over the fakes: the merge shares the blob, keeps every reference count equal to its versions and records the three events in order; a star by another user, a kept-forever version, a lock on the saved file (even the caller's) and a deduplicated blob below a confidential folder block it; content uploaded below the confidential folder merges; another caller's DELETE and a later rename of the backup do not merge
- [x] 1.6 Postgres test through `PgUnitOfWork`: the merge keeps the backup's ID, names, versions and blob reference counts, deletes the saved file and leaves nothing in the trash

## 2. WebDAV DELETE and the setting

- [x] 2.1 `DavSettings::safe_save_window_seconds`; `NodeFs` passes it to DELETE of a file (`remove_file`), and `remove_dir` passes zero
- [x] 2.2 `dav.safe_save_window_seconds` in `DavConfig` (default 30, `0` off, 0 to 600 checked at startup, env `RUSTDRIVE_DAV__SAFE_SAVE_WINDOW_SECONDS`); config test for the default, the bound and `0`
- [x] 2.3 Regression test replaying the recorded TextEdit sequence over the WebDAV router (MKCOL temp, PUT temp/N twice, PUTs of the AppleDouble file, MOVE N and `._N` to the backups, MOVE both new files into place, DELETE temp, DELETE both backups): `N` and `._N` keep the original IDs, all old versions plus the new content as the latest, the grant, share link and comment stay on the original, the backup path is 404, the trash holds only the temporary folder, the saved nodes are gone. It fails without the merge (verified by disabling the call)
- [x] 2.4 Negative tests over the router: another user renames, saves or deletes; the window passed; a zero window; the file under the old name came back from the trash; the saved file has its own comment; folders
- [x] 2.5 `cargo test -p rustdrive-webdav` passes with `RUSTDRIVE_TEST_AUTHZ` unset and `rebac`

## 3. Docs

- [x] 3.1 `docs/webdav.md`: "Safe saves" section, the DELETE row, the Finder note in Results and the configuration table
- [x] 3.2 `docs/operations.md`: `dav.safe_save_window_seconds`

## 4. Exit checks

- [ ] 4.1 Save a file with TextEdit on a Finder mount of the fixed build and confirm from the database that it keeps its node ID and gains a version, with nothing left in the trash but the temporary folder (needs a person with macOS)
- [x] 4.2 Phase 4a exit gate: litmus passes in the compat workflow (not run locally: it serves a built binary outside `cargo test`)
- [x] 4.3 `cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings` (cognitive complexity at most 15), the tests of the changed crates and `openspec validate --all --strict` pass
