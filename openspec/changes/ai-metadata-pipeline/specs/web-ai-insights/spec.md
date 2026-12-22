## ADDED Requirements

### Requirement: Insights panel
For a file that can be described or has insights, the preview SHALL offer an "AI insights" panel with the summary, the text found and the suggested labels, marked "Written by AI. May be wrong." and shown as plain text. The Describe action SHALL say that the file is sent to the organization's AI provider and SHALL be offered only to people who may use it. Labels already attached SHALL NOT be suggested.

#### Scenario: Accept a label
- **WHEN** an editor accepts the suggested label `finance`
- **THEN** the label SHALL appear on the file and leave the suggestions

#### Scenario: Reader without write access
- **WHEN** a viewer opens a file without insights
- **THEN** no Describe action SHALL be shown

#### Scenario: Provider unavailable
- **WHEN** the gateway is down after somebody pressed Describe
- **THEN** the panel SHALL say that the file waits and SHALL NOT block the preview

### Requirement: Consent screen
Admin → AI SHALL show the operator's notice, whether the connection is encrypted, what is and is not sent, and that sent content cannot be recalled, before the admin confirms. It SHALL show use and limits, and SHALL say what is deleted before consent is withdrawn.

#### Scenario: Admin without the permission
- **WHEN** a user without `drive.admin.ai` opens the admin area
- **THEN** the AI screen SHALL NOT be offered

### Requirement: Accessible insights
The panel SHALL be usable by keyboard. The arrival of insights SHALL be announced once, politely, without moving the focus, and each Accept action SHALL name its label.

#### Scenario: Screen reader
- **WHEN** insights arrive while a screen-reader user is elsewhere on the page
- **THEN** one polite announcement SHALL be made and the focus SHALL stay
