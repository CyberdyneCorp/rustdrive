## ADDED Requirements

### Requirement: Design tokens and themes
The web app SHALL define its colors, spacing, radii, shadows and type scale as CSS custom properties in one sheet, with a light and a dark theme chosen by `prefers-color-scheme`. Components SHALL use the tokens, not literal colors. Body text and accent colors SHALL meet WCAG AA contrast (4.5:1) on the background of both themes.

#### Scenario: Dark system theme
- **WHEN** the operating system prefers a dark color scheme
- **THEN** the app SHALL render with the dark theme's tokens

#### Scenario: Contrast check
- **WHEN** the token test runs
- **THEN** it SHALL fail if text or accent contrast on either theme's background is below 4.5:1

### Requirement: App shell layout
The signed-in app SHALL show a sidebar (drives, Shared with me, Trash, and the admin pages the user may open, each with an icon) and a top bar (search, the user and sign out). Below 768 px the sidebar SHALL collapse behind a labelled menu button. The styles SHALL need no inline `style` attributes and no external fonts, so the CSP `style-src 'self'; font-src 'self'` holds.

#### Scenario: Narrow screen
- **WHEN** the viewport is 600 px wide
- **THEN** the sidebar SHALL be hidden until the "Open navigation" button is pressed

### Requirement: Accessible shared components
Shared Button, IconButton, Menu and Dialog components SHALL be keyboard operable: every IconButton SHALL have an accessible name; a Menu SHALL open with Enter or Space, move with the arrow keys, close with Escape and return focus to its button; a Dialog SHALL be modal, labelled by its title and closable with Escape.

#### Scenario: Menu keyboard use
- **WHEN** a user focuses a row's "More actions" button, presses Enter, then Escape
- **THEN** the menu SHALL open, then close, and focus SHALL return to the button
