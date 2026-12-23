## Why

A user who signs in with Google sees only an initial next to their name. Pyloros already puts the Google account picture in the ID token's `picture` claim; the web app ignores it, and its content security policy would block the picture.

## What Changes

- The top bar shows the picture from the ID token, and the initials when there is none or it does not load.
- `img-src` allows one outside host, `https://lh3.googleusercontent.com`. Pictures from any other host are ignored.

## Capabilities

### Modified Capabilities
- `web-app-shell`: the user's picture in the top bar, and the image hosts the policy allows.

## Impact

- `web/`: the user built from the ID token, and `SessionBar`.
- `deploy/web/Caddyfile`: `img-src`. No API, database or Pyloros change.
- The browser of a user with a Google picture requests it from Google, without a referrer.
