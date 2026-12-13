## MODIFIED Requirements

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
