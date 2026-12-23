# Tasks

## 1. View models
- [x] 1.1 Move, copy and trash for given items beside the selection's; a move reports what moved and from where; undo moves back only those. Verify with unit tests, partial failure and undo failure included
- [x] 1.2 Drag state: what is dragged (W1), which folder accepts it (W2, W3), upload into a given folder. Verify with unit tests for the item itself, its parent, a known descendant, foreign drags and read-only drives

## 2. Views
- [x] 2.1 Drag from the list and grid, drop on rows, tiles, tree and breadcrumbs, highlight, tree opening on hover, and the moved message with Undo; verify with component tests
- [x] 2.2 Desktop files dropped on a folder go into it; a drag that is neither items nor files does nothing; verify with component tests
- [x] 2.3 The menu component opens at a point and stays inside the window; item, selection and empty-area menus from one list of actions (W5), Shift and text fields (W6), keyboard and focus (W7); verify with component tests and axe

## 3. Gate
- [x] 3.1 Browser tests: drag a file and a selection into a folder with a real pointer, undo, drop a desktop file on a folder, right-click rename and trash, Shift+F10; in the list and the grid
- [x] 3.2 `web/README.md`; type check, lint, styling budget, complexity, unit tests, build and `openspec validate --all --strict` pass
