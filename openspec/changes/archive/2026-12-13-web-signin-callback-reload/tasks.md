## 1. Implementation

- [x] 1.1 `TransactionStore` gains `markSpent`/`takeSpent` (sessionStorage key `rustdrive.signin.spent`, shape-checked like the transaction; `save` forgets it); the in-memory store too
- [x] 1.2 `PylorosAuthService.completeSignIn` marks the sign-in spent before the exchange, restarts a matching reloaded callback with the same route and admin scope, and returns `null` then; forgets the marker on success or on an answer from Pyloros
- [x] 1.3 `AuthCallbackVM` shows no failure and does not navigate when a new sign-in started

## 2. Tests

- [x] 2.1 Unit: a reload after the first page's exchange was aborted starts a new sign-in (new state, admin kept, the spent code sent once) and that sign-in completes; a finished sign-in leaves no entry and its reload is refused; a forged state on a reload is refused and navigates nowhere; the store keeps, forgets and validates the entry
- [x] 2.2 Browser (e2e harness): reloading `/auth/callback` while its token request is held signs in and returns to the requested route, with no alert and exactly two token requests; fails on the previous build
- [x] 2.3 `npm run check`, lint, vitest and the e2e suite pass; `openspec validate --all --strict` passes

## 3. Docs

- [x] 3.1 `web/README.md` describes the spent entry and the reload behavior
