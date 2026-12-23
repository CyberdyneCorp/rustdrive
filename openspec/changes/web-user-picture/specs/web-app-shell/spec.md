## ADDED Requirements

### Requirement: User picture
The top bar SHALL show the picture named by the ID token's `picture` claim when it is an `https` address on the one outside host the content security policy allows for images, `lh3.googleusercontent.com`, and SHALL request it without a referrer. Otherwise it SHALL show the user's initials. The policy SHALL NOT allow images from any other outside host.

#### Scenario: Signed in with Google
- **WHEN** the ID token has a Google account picture
- **THEN** the top bar SHALL show it beside the user's name

#### Scenario: No usable picture
- **WHEN** the claim is missing or names another host, or the picture does not load
- **THEN** the top bar SHALL show the user's initials
