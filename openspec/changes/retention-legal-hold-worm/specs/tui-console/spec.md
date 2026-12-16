## ADDED Requirements

### Requirement: Retention administration
The console SHALL show an Admin → Retention screen where callers with `drive.admin.retention` view policies, preview and confirm changes and cancel pending ones, and callers with `drive.admin.legal_hold` list, place and lift holds. Lifting a hold SHALL require typing its name.

#### Scenario: Lift a hold
- **WHEN** an authorized admin types the hold's name and a reason
- **THEN** the hold SHALL be lifted

#### Scenario: No permission (denied)
- **WHEN** an admin holds neither permission
- **THEN** the screen SHALL be hidden and no retention or hold request SHALL be sent
