## ADDED Requirements

### Requirement: Summary in the preview
The terminal preview of a file that has insights SHALL show their summary as plain text, marked as written by AI, with control sequences removed. It SHALL NOT request insights.

#### Scenario: Escape sequences in a summary
- **WHEN** a summary contains a terminal escape sequence
- **THEN** the preview SHALL show it without the sequence and the terminal SHALL be unaffected

#### Scenario: No insights
- **WHEN** the user previews a file without insights
- **THEN** the preview SHALL be as before and nothing SHALL be sent
