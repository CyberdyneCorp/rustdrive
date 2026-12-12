## Why

Rustdrive works, but it does not look like a product. The web app is almost unstyled: browser-default buttons, underlined blue links and a table with six buttons on every row. The CLI prints plain text with no color or structure. The owner wants both to look good, and wants the CLI to use Termite, the owner's terminal UI library, already used by `rustdrive tui`.

## What Changes

- **Web app:** a design system and a restyle of every view.
  - Design tokens (color, spacing, radius, shadow, type scale) as CSS custom properties, in light and dark themes that follow the system setting.
  - A small set of shared components: Button, IconButton, Icon (inline SVG), Menu, Dialog, Badge, EmptyState, Spinner, Toast.
  - An app shell with a sidebar and a top bar.
  - A file list with file-type icons, the row actions in a menu, and selection and hover states.
  - Restyled dialogs, forms, the preview panel, search, sharing, admin pages and public link pages.
- **CLI:**
  - Human output is rendered with Termite: tables, key-value panels, colored status words, a header line, and progress bars on stderr.
  - `--json`, a pipe or `NO_COLOR` keep today's plain text, byte for byte, where scripts rely on it.
- **BREAKING (architecture):**
  - Decision D10 ("the plain CLI uses clap only") is reversed: `rustdrive-cli` depends on Termite unconditionally.
  - The CI job `termite-free` instead checks that no server crate (domain, application, adapters, interfaces, client) depends on Termite.

## Capabilities

### New Capabilities
- (none)

### Modified Capabilities
- `cli`: styled human output with Termite; the requirement "No TUI dependency" is replaced by "Termite stays out of the server crates".
- `web-app-shell`: a design system with themes, and an accessible app shell.
- `web-drive-browser`: file-type icons, row actions in a menu, empty and loading states.

## Impact

- **Web:**
  - `web/src/app.css` becomes the token sheet.
  - New `web/src/lib/views/ui/` components.
  - Every view under `web/src/lib/views/**` changes its markup and styles. ViewModels and models do not change.
  - Unit tests change where they query by markup.
  - The stack suite's selectors are kept stable through accessible names and roles.
- **CLI:**
  - New `crates/cli/src/pretty/` module.
  - `crates/cli/src/output.rs` and the human printers of each command change.
  - `indicatif` is replaced by Termite's progress rendering.
  - `crates/cli/Cargo.toml` gains `termite-tui`, at the tag `crates/tui` already pins.
- **Docs and CI:**
  - `docs/architecture.md` (D10, the layout comment, the risk row), `ROADMAP.md` (phase 4 row), `docs/cli.md` (output and colors), `.github/workflows/cli.yml` (`termite-free`), `README.md` screenshots.
- No API, database or server behavior changes.
