# Tasks

## 1. View models
- [x] 1.1 Range selection with its starting item (K1, K2); verify with unit tests: both directions, repeated Shift-click, after sorting, a starting item no longer listed, Ctrl/Cmd
- [x] 1.2 A trash reports what it trashed and can be undone, sharing the move's log (K6); verify with unit tests, partial failure and undo failure included

## 2. Views
- [x] 2.1 Clicks on rows and tiles (K1), without breaking drag, right-click, links and checkboxes; verify with component tests
- [x] 2.2 Keys in the list, the grid and search results (K3, K4) and the focus afterwards (K5); verify with component tests, text fields, menus and dialogs included
- [x] 2.3 Keys shown in the menus, and the list dialog (K7); verify with component tests and axe

## 3. Gate
- [x] 3.1 Browser tests in the list and the grid: Shift-click range, drag of that range, arrows with Shift, F2, Delete and Undo, typing in the rename form
- [x] 3.2 `web/README.md`; type check, lint, design tokens, complexity, unit tests, build and `openspec validate --all --strict` pass
- [x] 3.3 A step of the stack test (`tests/stack/drive-flows.spec.ts`) for Delete and Undo; verify with the stack job of `web.yml`
