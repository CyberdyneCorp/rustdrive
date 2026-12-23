## ADDED Requirements

### Requirement: Select a range of items
In a folder, a click on an item outside its name and controls SHALL select only that item, and with Ctrl or Cmd SHALL add or remove it. Shift-click SHALL select every listed item from the last one selected without Shift to the clicked one, in the order shown. Clicking a name without Shift SHALL still open it.

#### Scenario: Shift-click
- **WHEN** a user selects the second item and Shift-clicks the fifth
- **THEN** the second to the fifth items SHALL be selected, and no others

#### Scenario: Shift-click again
- **WHEN** the user then Shift-clicks the third item
- **THEN** only the second and third items SHALL be selected

#### Scenario: Shift-click upwards after sorting
- **WHEN** a user selects an item, sorts the list, and Shift-clicks an item above it
- **THEN** the items between them in the new order SHALL be selected

#### Scenario: The list stays in place
- **WHEN** a user selects the first item on a wide screen
- **THEN** no item SHALL move, and the selection's actions SHALL show above the list

#### Scenario: Open a name
- **WHEN** a user clicks a file's name without Shift
- **THEN** the file SHALL open

### Requirement: Keyboard shortcuts
The drive browser SHALL offer: arrows, Home and End to move between items, with Shift to extend the selection; Ctrl/Cmd+A to select all listed items; Escape to clear the selection; F2 to rename; Delete, and Cmd+Backspace on a Mac, to move to the trash. They SHALL act on the selection, or on the focused item alone when it is not selected. They SHALL do nothing in a text field, a menu or a dialog, or while an operation runs. The app SHALL list them in a dialog opened from the toolbar.

#### Scenario: Delete the selection
- **WHEN** three items are selected and the user presses Delete
- **THEN** all three SHALL go to the trash, the app SHALL offer Undo, and the focus SHALL be on an item or the folder

#### Scenario: Delete a focused item outside the selection
- **WHEN** two items are selected, a third has the focus, and the user presses Delete
- **THEN** only the third SHALL go to the trash

#### Scenario: Delete after unticking an item
- **WHEN** three items are ticked, the user unticks one of them, and presses Delete
- **THEN** only the other two SHALL go to the trash

#### Scenario: Typing
- **WHEN** a user presses Delete, Ctrl+A or an arrow in the rename form or the search box
- **THEN** only the text SHALL change

#### Scenario: Rename from the keyboard
- **WHEN** a user presses F2 on a focused item, types a name and presses Enter
- **THEN** the item SHALL be renamed and its name SHALL have the focus

#### Scenario: Give up a rename
- **WHEN** a user presses Escape in the rename form
- **THEN** the form SHALL close, the name and the selection SHALL stay as they were, and the item's name SHALL have the focus

#### Scenario: Extend with the arrows
- **WHEN** a user presses Shift+Down twice on a selected item
- **THEN** that item and the next two SHALL be selected

### Requirement: Undo a move to the trash
After items go to the trash from the drive browser, the app SHALL say so and offer Undo, which SHALL restore the items that were trashed and no others.

#### Scenario: Undo
- **WHEN** a user trashes two items and chooses Undo
- **THEN** both SHALL be back in their folder

#### Scenario: One item could not be trashed
- **WHEN** one of three items is refused
- **THEN** it SHALL be listed as failed, and Undo SHALL restore the other two
