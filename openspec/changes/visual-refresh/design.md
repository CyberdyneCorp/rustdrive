## Context

The web app is SvelteKit with MVVM (models, viewmodels, views, `di.ts`). Views use component `<style>` blocks. The CSP is `style-src 'self'`, so no inline `style` attributes, and `font-src 'self'`, so no font CDNs. There are 70 style blocks and a 19-line `app.css`, with no tokens and no shared components.

The CLI (`crates/cli`) prints human output through `Output::print` and per-command printers, with `indicatif` progress on stderr. Termite (`termite-tui`, pinned at tag `v0.2.0` by `crates/tui`) offers `Session::headless(size, theme)` plus `draw() -> Frame`: a styled cell grid with no terminal I/O. It also has `termite-render` (`RichText`, `CellBuffer`, progress indicators). It has no ANSI serializer for a frame.

## Goals / Non-Goals

**Goals**
- A coherent, modern look in both themes, at WCAG AA contrast.
- Keyboard and screen-reader use at least as good as today.
- CLI output that is easy to scan on a terminal and unchanged for scripts.

**Non-Goals**
- No new features and no changes to ViewModels, the API or the server.
- No component library or Tailwind (owner's choice: own tokens and components).
- No web fonts: the system font stack, with a monospace stack for IDs and code.
- No interactive CLI views. `rustdrive tui` stays the interactive client.

## Decisions

### V1 Tokens in `app.css`, themes by `prefers-color-scheme`
`app.css` defines CSS custom properties:
- `--color-bg`, `--color-surface`, `--color-surface-raised`, `--color-border`, `--color-text`, `--color-text-muted`;
- `--color-accent`, `--color-accent-contrast`, `--color-danger`, `--color-success`, `--color-warning`;
- `--space-1..8`, `--radius-sm/md/lg`, `--shadow-sm/md`, `--font-sans`, `--font-mono`, `--text-xs..xl`.

The dark theme overrides the color tokens under `@media (prefers-color-scheme: dark)`. One accent, indigo, at AA contrast on both backgrounds. Components use only the tokens. A unit test reads `app.css` and fails when a color token is missing from either theme.

Alternative considered: a theme toggle stored in local storage. Rejected for now: the system setting is enough, and it needs no state.

### V2 Shared components in `web/src/lib/views/ui/`
`Button` (variants: primary, secondary, ghost, danger; sizes sm and md), `IconButton` (needs an `label` for `aria-label`), `Icon` (inline SVG paths in one module, `aria-hidden`), `Menu`, `Dialog`, `Badge`, `EmptyState`, `Spinner` and `Toast`.
- **Menu:** a button with `aria-haspopup="menu"` and items with `role="menuitem"`. Arrow keys move, Escape closes and focus returns to the button.
- **Dialog:** the native `<dialog>` with `showModal()`, a labelled title and focus trap from the browser, closing on Escape.

Icons are a small hand-picked set of SVG paths (folder, file, file types, share, link, star, trash, more, search, upload, download, close, check, chevron, settings, sites, hooks). They are drawn in-house as simple outline icons, so no license questions arise.

### V3 Views keep their accessible names
The stack suite and unit tests find elements by role and accessible name ("Share", "Rename", "Create link", ...). Every action keeps its accessible name when it becomes an IconButton or a menu item. Row actions move into a "More actions for <name>" menu. Star, Share and Download stay as visible icon buttons with labels. Tests that clicked a row button open the menu first. Tests change only where the markup has to.

### V4 CLI styling through a headless Termite frame
`crates/cli/src/pretty/` builds a Termite `Node` tree for a result (a table, a key-value panel or a status line). It renders it with `Session::headless` at the result's natural width (the widest line, or the sum of the table's column widths) and the needed height, then encodes the `Frame` as text with SGR escape sequences (16- and 256-color, bold, dim). Nothing is clipped: on a narrower terminal a wide table wraps, as the plain output does. The encoder is about 100 lines in `pretty/ansi.rs`, with unit tests on fixed frames. Progress bars use Termite's progress indicator, redrawn in place on stderr with `\r`, at most 10 times a second. The bar is narrowed to the terminal's width less one column (its track first, then its byte counts are dropped), so the redraw never wraps; when the width is unknown it takes its widest form, a 40-cell track and percentage.

Only the client commands are styled. The operator commands (`serve`, `migrate`, `admin ...`, including `admin keys` and the shard reports) live in the binary, load the server configuration and keep their plain output, documented in `docs/keys.md` and `docs/operations.md`.

Styled output is used only when all of these hold:
- stdout (or stderr, for progress) is a terminal;
- `--json` is off;
- `NO_COLOR` is unset;
- `TERM` is not `dumb`.

`--color always|never|auto` overrides the check; `auto` is the default. Otherwise the CLI prints exactly what it prints today. The existing e2e tests, which run in process and are not terminals, keep passing unchanged. New tests render each printer with color forced on and compare snapshots.

Alternative considered: `termite-render` only, without a session. Rejected: tables and panels would need their own layout, and the headless session gives Termite's layout and theme. Revisit if start-up cost shows: `ls` must stay under 50 ms of added time, measured in a test. Termite does no work before a printer runs, so the added time is the rendering: a release-build test styles a 200-entry folder both ways under 50 ms (about 10 ms measured on 2026-12-12), run by the `styling-budget` job of `cli.yml`; debug runs only check it finishes within a second.

### V5 D10 reversed, CI check narrowed
`rustdrive-cli` depends on `termite-tui`, at the same tag and commit as `crates/tui`, with the license already recorded in `docs/licenses.md` (or wherever D-4c.3 recorded it). The `termite-free` job checks that these crates have no Termite in their normal and build tree:
- `rustdrive-domain`, `rustdrive-application`, `rustdrive-api-types`, `rustdrive-crypto`;
- every adapter and interface crate;
- `rustdrive-client`.

The `rustdrive` binary always includes Termite through the CLI. The `tui` feature still gates the full-screen client.

## Risks / Trade-offs

| Risk | Mitigation |
| --- | --- |
| Termite is young and a git dependency | Already pinned for the TUI. The CLI falls back to plain output whenever styling is off, and plain output is the tested contract. |
| Markup changes break stack tests | Accessible names are kept (V3). The stack suite runs before merge. |
| Larger binary, slower start | Measured. `ls` stays within 50 ms of today. |
| Dark theme contrast | The token test checks AA contrast of text and accent on both backgrounds. |
