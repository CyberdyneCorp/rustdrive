## Why

A drive owner's first, uncached search can answer 503 "the authorization service is unavailable", or take 0.6-1.5 s against the 500 ms p95 budget (`pyloros.yml` runs 49561864416, 49574354076 and 49637762846). One 100-item `check/bulk` takes Pyloros about 200 ms on a healthy CI runner and 0.7 s to over 1 s when its database plans are stale, and past `authz.pyloros.request_timeout_ms` (1 s) the answer is a 503. A search page sent two of them, one after the other, to show 50 results.

## What Changes

- `RebacAuthz` sends a rating's items in bulk checks of 25 instead of 100, up to 4 at a time, with a bound on the extra requests of all ratings together.
- A search confirms as many candidates as the page still needs first, and the rest of the batch only if some of those were unreadable.
- Answers, their order, tenant scoping and failing closed do not change: any failed, partial or undetermined bulk check fails the whole rating with 503.

This is a fix to phases 2 and 3 ([ROADMAP.md](../../../ROADMAP.md), the follow-up on `check/bulk` chunks).

## Non-goals

- Raising the request timeout, loosening the 500 ms budget, retrying, or leaving cold runs out of the measurement.
- Changing Pyloros: evaluating a bulk check's items as a set, or keeping its statements from being planned as sequential scans, belongs upstream (ROADMAP follow-up).
- Other callers' checks: `readers_among` still sends one check per mentioned user.

## Impact

- Specs: `access-control` (Filtered listings, a new requirement on bulk checks), `search` (Search latency).
- Code: `crates/application/src/authz/rebac_authz.rs`, `crates/application/src/usecases/search/pages.rs`.
- Pyloros: more, shorter requests. A listing page of 100 candidates is 4 requests instead of 1; an owner's search page is 2 requests for 50 items instead of 2 for 200.
- No API, configuration or data change.
