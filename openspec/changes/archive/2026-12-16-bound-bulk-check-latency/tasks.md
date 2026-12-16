## 1. Bulk checks of a rating

- [x] 1.1 Measure `check/bulk` on Pyloros v0.1.0 by item count, chunk size, concurrency and concurrent callers, and the edge lookup's plans on a replica (design.md)
- [x] 1.2 `RebacAuthz::rate` sends bulk checks of 25 items, at most 4 at a time, with 8 extra lanes shared by all ratings
- [x] 1.3 Regression tests over a graph that takes time per item: 200 nodes in order, within the budget and the request timeout (fails with the old code); the bound on requests in flight (fails with the old code); a failed or undecided item anywhere fails the rating
- [x] 1.4 Tests that count calls follow the new chunk size (`rebac_authz.rs`, `tree/read.rs`, `listing_perf.rs`)
- [x] 1.5 Docs: `docs/authz.md`, `docs/pyloros.md`, `docs/architecture.md`

## 2. Candidates of a search page

- [x] 2.1 `search::pages::collect` confirms the page's candidates first, then the rest of the batch
- [x] 2.2 Tests: an owner's page costs one bulk check for 130 matches (fails with the old code); unreadable candidates at the head of a batch do not end the page
- [x] 2.3 Docs: `docs/api/search.md`, `docs/ci.md`, the ROADMAP follow-up

## 3. Exit checks

- [x] 3.1 `search_perf` and `listing_perf` on a local live Pyloros stay within their budgets
- [x] 3.2 `cargo fmt`, `cargo clippy -D warnings`, the tests of the changed crates and `openspec validate --all --strict` pass
- [x] 3.3 The `contract` job of `pyloros.yml` passes, with the broad caller's cold pages under 500 ms in its log
