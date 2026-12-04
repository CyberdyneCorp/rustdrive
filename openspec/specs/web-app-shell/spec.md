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
