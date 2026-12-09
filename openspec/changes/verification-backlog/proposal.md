## Why

Phases 4a, 4b, 5 and 6 are done in `ROADMAP.md` and their changes are archived, but a few of their
verification tasks need something CI or the repository does not have yet: the `PYLOROS_READ_TOKEN`
secret (the pinned Pyloros image and the Playwright stack), a person running desktop WebDAV clients,
or a nightly fuzz job. This change keeps those tasks tracked after the archive, word for word, each
with the task it came from, so none is lost or ticked without its verification.

## What Changes

- No behaviour change. Tasks only: the open verification tasks of the archived phase changes.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

None. The specs these tasks verify were merged into `openspec/specs/` when their phases were archived.

## Impact

- `openspec/changes/verification-backlog/tasks.md` only. A task here is ticked when its verification
  has run; then this change is archived with `--skip-specs`.
