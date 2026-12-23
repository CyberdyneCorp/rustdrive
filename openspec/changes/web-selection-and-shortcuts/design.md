# Design

### K1. Clicking
Links, buttons and checkboxes keep what they do: a click on a name opens it, and Ctrl/Cmd-click on a name opens a tab. A click on the rest of a row or tile selects only that item, and with Ctrl/Cmd adds or removes it. Shift-click works anywhere on the item except its buttons, the name and the checkbox included, because that is where people click; it gives up the browser's "open in a new window" for names. It must not select page text. The second click of a double-click does nothing: on a narrow screen the selection bar grows and moves the items.

The selection bar's place is always there, showing how many items are listed until something is selected, so that selecting the first item does not move the list under the pointer.

### K2. The range
The range runs from the last item selected without Shift to the clicked one, in the order shown, and replaces the selection; with Ctrl/Cmd it adds to it. Without such an item, or when it is no longer listed, Shift-click selects the clicked item. It covers loaded items only, and so does Ctrl/Cmd+A, as "Select all" does today. An item taken out of the selection is no starting item.

### K3. Moving with the keys
Up and Down move the focus between the items' names in the list; in the grid all four arrows do, by what is above, below and beside. An arrow stays where nothing lies that way, so Right does not go on to the next line. Home and End go to the first and last. Shift with them extends the range: from its end when the focus is there, else a new range starts at the focused item. After a click the focus is on the clicked item's name, so the keys go on from there. Enter opens, as links do. Tab order stays as it is.

### K4. What a key acts on
As with the right-click menu: the focused item alone when it is not selected, otherwise the selection; the selection too when no item has the focus. An item's checkbox does not count as the item having the focus: it selects, and Delete right after unticking an item would otherwise trash that very item instead of the selection. For the same reason a Ctrl/Cmd-click that removes an item does not give it the focus. F2 needs one item. The keys work while the focus is in the folder's contents or nowhere, and never in a text field, an open menu or a dialog, nor while an operation runs. A held Delete acts once. In search results there is no selection by click or key and no Delete; arrows and F2 work.

### K5. After an operation
The focus must not fall back to the page: after a trash it goes to the item that took the place, else the one before, else the folder; the same after a move through the folder picker. With several items the place is that of the focused one, else of the first. After a rename or its cancel, by button or Escape, it goes to the item's name. The rename form starts with the name selected without its extension, so typing keeps the extension.

### K6. Undo of a trash
Delete is one key away from a mistake, so every move to the trash, from a key, menu or button, reports what it trashed with **Undo**, which restores only the items that were trashed. It shares the place and rules of the move's message: one at a time, gone with the next operation. Deleting for good never gets a key.

### K7. Finding the keys
The menus show the key beside the action, and items carry `aria-keyshortcuts` in the menus. A toolbar button opens the list in a dialog. Keys are written for the user's system (Cmd on a Mac). No single-letter keys: they fire by accident with speech input (WCAG 2.1.4).
