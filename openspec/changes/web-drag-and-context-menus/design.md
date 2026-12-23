# Design

### W1. What is dragged
Dragging a selected item drags the whole selection; dragging another item drags only that one and leaves the selection alone. A picture of the drag shows the name, or "3 items". Only users who may write in the drive can drag. The rename form and form controls are not drag handles, and a long press on a touch screen opens the menu instead of dragging.

### W2. Where it can be dropped
Folder rows and tiles, folders of the tree, and breadcrumbs except the open folder. A target is highlighted only when the drop would do something: never a dragged item itself, nor the folder the items are already in. A folder below a dragged one is refused where the tree knows it, else by the server, whose error is listed like any failed move. Hovering a closed tree folder for 700 ms opens it.

### W3. Telling items from files
The browser hides a drag's content until it is dropped, so the view model keeps what is being dragged, and the drag carries the type `application/x-rustdrive-items` without names or IDs. Desktop drops are known by the type `Files`. Any other drag, such as selected text or a link, is ignored; today it starts an empty upload.

Dropped files follow the Upload buttons, which everyone sees: a folder shared for editing opens as a read-only drive, so the app cannot tell that its user may not upload, and the API decides. Files dropped beside every target are ignored; the browser would leave the app to open them.

### W4. Undo
A dropped move is easy to make by mistake, so its message has **Undo**, which moves back only the items that did move. The message is a polite status, stays until dismissed or until the next operation, and is not shown when nothing moved. It also stays while the user opens other folders, so that one can look into the target before undoing. A move through the folder picker shows it too: that is how people move without a pointer (W7). An undo that fails lists its failures as usual.

### W5. One list of actions
The "More actions" menu and the right-click menu are built by the same function and drawn by the same menu component, opened at a button or at a point and kept inside the window. The right-click menu also has Open, Star, Share and Download, which are buttons on the row. Trash asks nothing, as the selection bar does today, because it can be restored.

### W6. The browser's own menu stays reachable
Shift with a right-click, and a right-click in a text field, keep the browser's menu. Folder and file links stay links, so middle-click and Ctrl/Cmd-click still open a tab.

### W7. Keyboard and screen readers
Dragging needs a pointer, so everything it does is also in the menus. The Menu key and Shift+F10 on a focused row open the right-click menu at the row; Escape closes it and gives focus back.
