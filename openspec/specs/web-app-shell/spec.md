# web-app-shell Specification

## Purpose
Provide the SvelteKit single-page app shell: sign-in through Pyloros with in-memory tokens, a strict CSP, error presentation and the MVVM structure every screen follows.

## Requirements

### Requirement: Sign-in with Pyloros
The web app SHALL sign users in with the authorization code flow with PKCE against Pyloros as a public client, and SHALL sign out by clearing its session and ending the Pyloros session.

#### Scenario: Unauthenticated visit
- **WHEN** a visitor without a session opens any app route
- **THEN** the app SHALL redirect to Pyloros sign-in and return to the requested route afterwards

#### Scenario: Sign-in cancelled
- **WHEN** the user cancels at Pyloros or the callback state does not match
- **THEN** the app SHALL show a sign-in error and SHALL NOT store any token

#### Scenario: Callback reloaded during the code exchange
- **WHEN** the callback page is reloaded after it took the tab's pending sign-in but before its code exchange ended, and the reloaded callback carries that sign-in's state
- **THEN** the app SHALL start a new sign-in to the same route with the same scopes instead of showing an error
- **AND** it SHALL NOT send the spent authorization code again
- **AND** the tab SHALL keep, for this, only that sign-in's state, return route and admin flag, never its PKCE verifier, nonce or any token, and SHALL remove them once signed in, once Pyloros answered the exchange, or when a new sign-in starts

#### Scenario: Reloaded callback from elsewhere
- **WHEN** a callback arrives with no pending sign-in in the tab and a state that is not the tab's spent sign-in
- **THEN** the app SHALL show the sign-in error and SHALL NOT start a sign-in

### Requirement: Token handling in the browser
The access token SHALL be held in memory only and refreshed with rotating refresh tokens. The app SHALL NOT write tokens to localStorage, sessionStorage, IndexedDB or cookies readable by scripts.

#### Scenario: Inspect browser storage
- **WHEN** a signed-in user's browser storage is inspected
- **THEN** no access or refresh token SHALL be present in web storage

#### Scenario: Refresh token rejected
- **WHEN** a refresh fails because the refresh token was revoked
- **THEN** the app SHALL return the user to sign-in

### Requirement: Strict content security policy
The app SHALL be served as static files from the app domain with a strict Content-Security-Policy that forbids inline scripts and restricts connections to the Rustdrive API and Pyloros origins. User content SHALL never be rendered as HTML on the app domain.

#### Scenario: Injected script
- **WHEN** a file name containing a script tag is displayed
- **THEN** it SHALL render as text and no script SHALL execute

### Requirement: MVVM structure
Each screen SHALL consist of a view that only renders and binds, and a view model that holds screen state and commands, receives services through injected interfaces and has no DOM access. The API client SHALL be generated from the Rustdrive OpenAPI document, and a breaking API change SHALL fail the web build.

#### Scenario: View model tested without a browser
- **WHEN** the unit test suite runs
- **THEN** every view model SHALL be exercised with fake services and no DOM

### Requirement: Error presentation
API errors SHALL be shown to the user using the problem+json `title`, without exposing internal details, and transient failures SHALL offer a retry.

#### Scenario: Server error
- **WHEN** an API call returns 503
- **THEN** the screen SHALL show an error with a retry action and keep its previous state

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
