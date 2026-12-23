# Design

### K1. Clicking
Links, buttons and checkboxes keep what they do: a click on a name opens it, and Ctrl/Cmd-click on a name opens a tab. A click on the rest of a row or tile selects only that item, and with Ctrl/Cmd adds or removes it. Shift-click works anywhere on the item except its buttons, the name and the checkbox included, because that is where people click; it gives up the browser's "open in a new window" for names. It must not select page text.

### K2. The range
The range runs from the last item selected without Shift to the clicked one, in the order shown, and replaces the selection; with Ctrl/Cmd it adds to it. Without such an item, or when it is no longer listed, Shift-click selects the clicked item. It covers loaded items only, and so does Ctrl/Cmd+A, as "Select all" does today.

### K3. Moving with the keys
Up and Down move the focus between the items' names in the list; in the grid all four arrows do, by what is above, below and beside. Home and End go to the first and last. Shift with them extends the range. Enter opens, as links do. Tab order stays as it is.

### K4. What a key acts on
As with the right-click menu: the focused item alone when it is not selected, otherwise the selection; the selection too when no item has the focus. F2 needs one item. The keys work while the focus is in the folder's contents or nowhere, and never in a text field, an open menu or a dialog, nor while an operation runs. A held Delete acts once. In search results there is no selection by click or key and no Delete; arrows and F2 work.

### K5. After an operation
The focus must not fall back to the page: after a trash it goes to the item that took the place, else the one before, else the folder; after a rename or its cancel, to the item's name.

### K6. Undo of a trash
Delete is one key away from a mistake, so every move to the trash, from a key, menu or button, reports what it trashed with **Undo**, which restores only the items that were trashed. It shares the place and rules of the move's message: one at a time, gone with the next operation. Deleting for good never gets a key.

### K7. Finding the keys
The menus show the key beside the action, and items carry `aria-keyshortcuts` in the menus. A toolbar button opens the list in a dialog. Keys are written for the user's system (Cmd on a Mac). No single-letter keys: they fire by accident with speech input (WCAG 2.1.4).
