# Termite license record

The reviewed license record of the Termite dependency (decision D-4c.3). `tests/termite_pin.rs` checks that this file, `docs/tui.md` and `Cargo.lock` name the same tag, commit and license.

| Field | Value |
| --- | --- |
| Crate | `termite-tui` 0.2.0 (library name `termite`), at `crates/termite` in the upstream workspace, with `termite-render` 0.2.0 from the same workspace |
| Upstream repository | https://github.com/vanedaltro/termite |
| Tag | `v0.2.0` |
| Commit | `e21df833c4b95da08bbe3c06c5b20b4cd5487ff8` |
| License (SPDX) | `MIT OR Apache-2.0` |
| Evidence | The upstream workspace `license` field, `LICENSE-MIT` ("Copyright (c) 2026 The Termite contributors") and `LICENSE-APACHE` at the repository root and in `crates/termite`; confirmed by the project owner |
| Features used | None beyond the defaults: no `browser`, `devtools`, `web` or `syntax` |
| Reviewed | 2026-12-05 |

## Transitive dependencies

With default features, `cargo tree -p termite-tui -e normal` adds only permissively licensed crates (MIT, Apache-2.0, MIT-0, Unlicense, 0BSD, Zlib, Unicode-3.0, most of them dual-licensed), among them `crossterm`, `pulldown-cmark`, `regex`, `png`, `zune-jpeg`, `fluent-uri` and `csscolorparser`. None is copyleft.

## Upgrading

An upgrade is a pull request of its own that:

1. bumps the tag in `crates/tui/Cargo.toml` and lets `Cargo.lock` resolve the tag's commit;
2. checks that the upstream license is unchanged, and re-checks the transitive licenses above;
3. updates this file and the pinned-revision table of `docs/tui.md` (tag, commit, review date, reason for the bump);
4. reviews the changed replay snapshots; nothing outside `src/runtime.rs` and the `view` functions should need to change.
