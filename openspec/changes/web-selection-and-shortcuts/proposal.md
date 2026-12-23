# Range selection and keyboard shortcuts in the drive browser

## Why
Selecting twenty files takes twenty ticks, and every rename or trash needs the pointer. File managers have taught people Shift-click, F2 and Delete.

## What changes
- A click on the free part of a row or tile selects the item; Ctrl/Cmd-click adds or removes it; Shift-click selects everything between.
- Keys: arrows move between items, Shift+arrows extend the selection, Ctrl/Cmd+A selects all, Escape clears, F2 renames, Delete (Cmd+Backspace on a Mac) moves to the trash.
- Moving to the trash shows a message with **Undo**, as a move does.
- A "Keyboard shortcuts" list opens from the toolbar, and the menus show the keys.

## Impact
- Specs: `web-drive-browser`. Builds on `web-drag-and-context-menus`.
- Code: web only. No API, server or dependency change.

## Not included
Single-letter shortcuts, changing the keys, cut/copy/paste, a preview on Space, selecting with a drawn box, and shortcuts on other screens.
