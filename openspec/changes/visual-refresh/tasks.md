## 1. Web design system

- [x] 1.1 Tokens and both themes in `web/src/app.css`; a unit test for the token set and AA contrast (V1)
- [x] 1.2 Shared components in `web/src/lib/views/ui/` (Button, IconButton, Icon, Menu, Dialog, Badge, EmptyState, Spinner, Toast) with unit tests for keyboard use (V2)
- [x] 1.3 App shell: sidebar with icons, top bar, collapse below 768 px
- [x] 1.4 Drive browser: file-type icons, label badges, row icon buttons, "More actions" menu, empty and loading states
- [x] 1.5 Restyle dialogs and panels: share and links, labels, versions, preview with comments and metadata, upload, file requests
- [x] 1.6 Restyle search, Shared with me, trash, settings, access keys, webhooks, hooks, sites, storage and the public link pages
- [ ] 1.7 `npm run check`, lint, vitest, build; the stack suite passes against compose; no new CSP violation

## 2. CLI on Termite

- [x] 2.1 `termite-tui` in `crates/cli` at the pinned tag; `pretty/ansi.rs` frame encoder with unit tests (V4)
- [x] 2.2 Style detection (`--color`, `NO_COLOR`, `TERM=dumb`, terminal checks) with tests
- [x] 2.3 Tables, panels and status words for the human printers of every client command (`ls -l` and the share, link and file-request lists as tables; `ls` as colored names; `admin ...` stays plain); snapshot tests with color forced on
- [x] 2.4 Termite progress for `cp` and `sync`; `indicatif` removed
- [x] 2.5 Plain output unchanged: the e2e suite passes unmodified; start-up stays within 50 ms, checked in a release build by the `styling-budget` job of `cli.yml` (V4)

## 3. Architecture, CI and docs

- [x] 3.1 D10 rewritten in `docs/architecture.md` (decision table, layout comment, risk row); `ROADMAP.md` phase-4 row
- [x] 3.2 `termite-free` job in `cli.yml` checks the server and client crates (V5)
- [x] 3.3 `docs/cli.md`: colors, `--color`, `NO_COLOR`
- [ ] 3.4 New README screenshots of the web app and the CLI
