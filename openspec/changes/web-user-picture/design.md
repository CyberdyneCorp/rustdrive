## Context

The policy allows images from the app itself, `data:` and `blob:` only. Google serves account pictures from `lh3.googleusercontent.com`.

## Decisions

- **One exact host in `img-src`, not a wildcard or `https:`.** Any wider rule would let injected markup send data to other hosts through image addresses.
- **The model checks the address too** (`models/auth/picture.ts`): https, that host, no user info. Another provider's picture then falls back to the initials instead of causing a policy violation. A test compares the host with the Caddyfile.
- **The browser loads the picture directly.** A proxy in the API would hide the user's address from Google, but adds an endpoint that fetches outside URLs. These users have just signed in with Google, and `no-referrer` keeps the app's address out of the request.

## Risks / Trade-offs

- Google may move pictures to another host: the initials show until the host is updated.
