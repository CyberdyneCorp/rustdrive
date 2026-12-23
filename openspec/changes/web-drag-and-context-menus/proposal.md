# Drag items into folders, and right-click menus

## Why
Moving a file in the web app takes four steps: tick it, choose Move, find the folder in a dialog, confirm. People expect to drag it there and to right-click it. Files dropped from the desktop always go into the open folder, even when dropped on a folder in the list.

## What changes
- Items can be dragged onto a folder in the list, the grid, the folder tree or the breadcrumbs. This moves them, the whole selection when a selected item is dragged. The app then says what moved and offers **Undo**.
- Files and folders from the desktop can be dropped onto a folder, and are uploaded into it.
- A right-click on an item opens a menu of its actions; on a selected item of several, the actions for the selection; on the empty area, New folder and Upload.
- **Move**, **Copy** and **Trash** for a single item join its "More actions" menu, which holds the same actions as the right-click menu.

## Impact
- Specs: `web-drive-browser`.
- Code: web only (`DriveItems`, `DriveBrowserView`, `DriveFolderTree`, `DriveBreadcrumbs`, `Menu`, `DriveOperationsVM`). No API, server or dependency change.

## Not included
Dragging out of search results or "Shared with me", moves between drives, dragging to copy, drag on touch screens (the menus do the same), and range selection with Shift.
