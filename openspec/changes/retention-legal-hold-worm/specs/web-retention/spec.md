## ADDED Requirements

### Requirement: Retention policy screen
The web app SHALL show Admin → Retention to callers with `drive.admin.retention` or `drive.admin.legal_hold`, and SHALL request only what the caller's permissions cover. With `drive.admin.retention` it SHALL show each policy with the values that apply and where each comes from, and SHALL ask the server for a preview before every change.

#### Scenario: Shorten the trash period
- **WHEN** an admin previews a shorter trash period and confirms it
- **THEN** the app SHALL first show how many items and bytes would be due and when the change applies, and afterwards show the change as pending, with a way to cancel it

#### Scenario: The preview is no longer valid
- **WHEN** the server refuses the confirmation
- **THEN** the app SHALL drop the preview and ask for a new one, changing nothing

#### Scenario: No permission (denied)
- **WHEN** an admin holds neither permission
- **THEN** the screen SHALL be hidden and no policy or hold request SHALL be sent

### Requirement: Legal hold screen
With `drive.admin.legal_hold` the web app SHALL list holds and their targets, place holds, add targets, and lift a hold after a reason and its typed name. It SHALL show targets by kind and ID, and SHALL say which targets a permanent delete had already started on.

#### Scenario: Lift a hold
- **WHEN** an authorized admin types the hold's name and a reason
- **THEN** the hold SHALL be lifted

#### Scenario: The typed name does not match
- **WHEN** the typed name is not the hold's
- **THEN** the app SHALL not send the request

### Requirement: Refused deletion message
When content is kept, the web app SHALL say that the organization's retention rules keep it, without naming or suggesting a legal hold. After emptying the trash it SHALL say how many items were not deleted.

#### Scenario: Delete kept content for good
- **WHEN** a member deletes a kept file or version for good
- **THEN** the app SHALL show that the retention rules keep it, and the item SHALL stay listed

#### Scenario: Empty a trash with kept items
- **WHEN** a manager empties a trash in which two items are kept
- **THEN** the app SHALL show that two items were not deleted
