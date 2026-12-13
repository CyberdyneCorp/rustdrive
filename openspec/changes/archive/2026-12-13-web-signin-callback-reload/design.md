## Context

`completeSignIn` takes the pending transaction (state, nonce, verifier, return route) and only then exchanges the code. If the page is left during the exchange, the reloaded callback has no transaction and fails `state_mismatch`.

## Decisions

- **Keep the replay guard.** Delaying `take()` until after the exchange would let a reload re-send the same code. Pyloros refuses a reused code anyway, so the user would just get a different error. The transaction is still taken first.
- **A spent marker, not the transaction.** After taking it, the page writes `{state, returnTo, admin}` under its own key. It holds no secret: no verifier, no nonce, no token. It can only start a fresh authorization request to the configured issuer, which any visit to a guarded route already does.
- **Match on state.** The restart happens only when the callback's `state` equals the marker's. A forged or foreign callback can't trigger it, because it doesn't know a state that was never in its URL.
- **When the marker goes.** It is removed on success, on any answer from Pyloros, when a new sign-in is saved, and when a reload uses it. It stays only when the request got no answer (`TypeError` or `AbortError`): Chrome rejects the aborted fetch while the old page unloads, and that runs before the new page reads storage. A first version cleared it in a `finally`, and the browser test showed that this removed it too early.
- **No loop.** The restart creates a new transaction with a new state, so the old URL can't match again. Each restart needs a user reload.

## Risks

- After a network outage during the exchange, a reload restarts sign-in instead of showing "Sign-in failed". That is the outcome the user wanted.
