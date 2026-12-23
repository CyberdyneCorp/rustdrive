# Tasks

## 1. View models
- [ ] 1.1 Range selection with its starting item (K1, K2); verify with unit tests: both directions, repeated Shift-click, after sorting, a starting item no longer listed, Ctrl/Cmd
- [ ] 1.2 A trash reports what it trashed and can be undone, sharing the move's log (K6); verify with unit tests, partial failure and undo failure included

## 2. Views
- [ ] 2.1 Clicks on rows and tiles (K1), without breaking drag, right-click, links and checkboxes; verify with component tests
- [ ] 2.2 Keys in the list, the grid and search results (K3, K4) and the focus afterwards (K5); verify with component tests, text fields, menus and dialogs included
- [ ] 2.3 Keys shown in the menus, and the list dialog (K7); verify with component tests and axe

## 3. Gate
- [ ] 3.1 Browser tests in the list and the grid: Shift-click range, drag of that range, arrows with Shift, F2, Delete and Undo, typing in the rename form; a step of the stack test for trash and Undo
- [ ] 3.2 `web/README.md`; type check, lint, styling budget, complexity, unit tests, build and `openspec validate --all --strict` pass
