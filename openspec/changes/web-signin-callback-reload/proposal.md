## Why

The web app keeps its session in memory, so every full page load goes through Pyloros and back to `/auth/callback`. The callback page takes the tab's pending sign-in from `sessionStorage` before it exchanges the code; that is the replay guard. A user who reloads while that exchange runs (slow network, impatient F5) reloads a callback whose sign-in is already gone, and lands on "This sign-in response does not belong to this browser tab. Please sign in again." They did nothing wrong. The same race made the web stack suite flaky (#76).

## What Changes

- While a callback page exchanges its code, the tab keeps what is left of that sign-in: its state, return route and admin flag. It never keeps the PKCE verifier or nonce, so the entry cannot finish the spent sign-in.
- A reloaded callback with no pending sign-in, whose state equals that entry's state, starts a new sign-in to the same route (with the same admin scope) instead of failing. The spent code is never sent again.
- The entry is removed once signed in, once Pyloros answered the exchange (cancelled, or the code rejected), and when a new sign-in starts. It is kept only when the exchange got no answer: leaving the page aborts the request, and that abort runs before the reloaded page looks.
- A callback whose state matches neither the pending sign-in nor that entry (forged, or another tab's) is still refused with the same error.

## Capabilities

### Modified Capabilities
- `web-app-shell`: "Sign-in with Pyloros" gains the reloaded-callback scenario.

## Impact

- `web/src/lib/models/auth/` (`transactionStore.ts`, `PylorosAuthService.ts`, `AuthService.ts`), `AuthCallbackVM`.
- `AuthService.completeSignIn` returns `null` when it has started a new sign-in.
- No API, token storage or server change; tokens still never touch web storage.
