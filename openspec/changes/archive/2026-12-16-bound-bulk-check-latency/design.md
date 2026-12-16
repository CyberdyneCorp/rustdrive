## Context

`RebacAuthz` (the `AuthzPort` over the `RebacPort`, D5) rates nodes with Pyloros' `check/bulk`. A search reads 200 candidates and confirmed all of them, in chunks of 100 one after another, before showing 50. The Pyloros adapter bounds each request to 1 s and maps a timeout to `Unavailable` (503).

## Measurements

Pyloros v0.1.0 (`7b0b5ffa`) in the dev stack, on a 12-core machine. Graph: a drive the caller organizes, its root, 100 folders, 1,000 files.

**A bulk check is linear in its items, cold or warm.** `src/profile/rebac/bulk.rs` evaluates the items one after another in one transaction. An owner's `read` on a file walks file, folder, root and drive: 6 statements on each of the first three (direct relations, organization links, four relations to other objects) and 1 on the drive, 19 in all, 12 of them edge lookups.

| Items (owner, `read`) | 1 | 10 | 25 | 50 | 100 |
| --- | --- | --- | --- | --- | --- |
| p50 | 2.6 ms | 14 ms | 32 ms | 61 ms | 120 ms |

Six repeats of the same 100 items on a fresh connection took 115-130 ms: there is no cold penalty inside Pyloros. "Cold" only means that Rustdrive's decision cache is empty. 100 files with a direct grant take 8 ms, since the first statement decides each.

**CI has two states.** The passing run 49610103057 took about 2 ms per item (394 ms for the first query's 200 candidates). The failing run 49574354076 logged 742, 743, 870 and 925 ms for single requests, 7-9 ms per item, while the narrow caller's pages were as fast as in the passing run. A slow runner does not explain that, and neither does a count of round trips alone.

**The slow state matches a stale cached plan.** Pyloros' connections keep prepared statements. Once PostgreSQL has switched one to a generic plan, it stays until the table is next vacuumed or analyzed. On a replica of the relationship tables, planned while the analyzed table held 0 to 200 rows and then filled with 10,000, the edge lookup stays a sequential scan:

| Edge lookup on 10,000 rows | Time |
| --- | --- |
| Generic plan from the near-empty table | 0.56-0.75 ms (seq scan) |
| Plan made after `ANALYZE`, or with no statistics at all | 0.02-0.06 ms (primary key) |

Twelve lookups per item add 7-9 ms, the rate in the failing run. Replaying the 1,900 statements of a 100-item check over `psql` took 1,273 ms in the first state and 510 ms in the same sessions after `ANALYZE` (the client's round trips are included in both). The contract job creates this state: earlier tests write and delete relationships, autovacuum may analyze the almost empty table, and `search_perf` then writes 10,000 rows within seconds. A new install that imports many files can be in it too, until autovacuum runs (every minute by default). Statistics that are stale but planned afresh do not reproduce it, which is why an earlier check of the statistics found nothing.

This last step is an inference: the replica has the rate and the conditions of the failing runs, but the plans inside a failing CI run were not captured, and the dev database already holds enough rows to stay out of that state.

**Splitting and concurrency.** 200 items on the live, healthy Pyloros, p50:

| Items per request | 1 at a time | 2 | 4 | 8 | Slowest request at 4 |
| --- | --- | --- | --- | --- | --- |
| 100 | 234 ms | 135 ms | 128 ms | 129 ms | 135 ms |
| 50 | 241 ms | 129 ms | 84 ms | 78 ms | 85 ms |
| 25 | 251 ms | 131 ms | 78 ms | 57 ms | 40 ms |
| 10 | 268 ms | 141 ms | 84 ms | 61 ms | 20 ms |

Sending 100-item chunks in parallel leaves each request as slow as before, so it cannot prevent the timeout.

**Under load.** N callers each rating at once, over the live Pyloros (15 database connections by default): p95 of a rating, and the slowest single request.

| Callers | Before: 200 items, 100 x 1 | 200 items, 25 x 4 | After: 50 items, 25 x 4 |
| --- | --- | --- | --- |
| 1 | 243 / 128 ms | 85 / 47 ms | 35 / 35 ms |
| 10 | 471 / 243 ms | 628 / 145 ms | 146 / 144 ms |
| 20 | 828 / 559 ms | 989 / 154 ms | 295 / 153 ms |
| 40 | 1,789 / 921 ms | 1,805 / 310 ms | 451 / 292 ms |

Splitting alone keeps requests off the timeout but not a busy server's pages inside the budget. Asking for fewer checks does both.

**Result.** `search_perf` on the live Pyloros, 10,000 nodes, three runs each:

| Caller | p95 before | p95 after | Cold pages before | Cold pages after |
| --- | --- | --- | --- | --- |
| broad | 211-218 ms | 43-47 ms | 94-229 ms | 24-60 ms |
| narrow | 31-36 ms | 27-30 ms | 8-58 ms | 11-33 ms |

At the failing run's 9 ms per item, the owner's page is two concurrent requests of 25 items: about 230 ms if they run in parallel, 460 ms if the runner serializes them, against 1.8 s before.

## Decisions

**1. Bulk checks of 25 items.** At 9 ms per item a request takes about 230 ms, a quarter of the timeout, so it survives a fourfold slowdown on top. Sending them one after another costs 7% more than chunks of 100. Smaller chunks gain little and multiply the requests.

**2. Up to 4 at a time per rating, and 8 extra over all ratings of one `RebacAuthz`.** Every rating always has one lane, as before. It takes up to 3 more from a shared pool of 8 without waiting, and gives them back when it ends or is cancelled. So N ratings have at most N + 8 requests in flight, where they had N. A semaphore that ratings wait on was rejected: with a stuck Pyloros, ratings would queue behind each other's timeouts instead of failing after their own. A node has one pool per shard, so its extra requests are at most 8 per shard.

**3. The page's candidates first.** A search confirms as many candidates of a batch as the page still needs, then the rest of the batch only when some were unreadable. Batches, the batch cap and the cursor (the last candidate examined) do not change. A batch costs at most one more round. Candidates after the one that fills the page are no longer checked, so a graph failure on one of those does not fail the page; nothing about them is shown or implied.

**4. Failing closed.** The answers are collected in order and the first error ends the rating: a failed request, an answer with a missing item and an undetermined item are each `Unavailable`. No level is returned from a rating with one of them.

## Alternatives

- Deciding an owner's results from the drive's own level: fewest checks, but it replaces the graph's answer per node with an inference from PostgreSQL's tree, which is a wider change to the authorization model.
- Checking parent folders first in `readable_nodes`: a search's candidates are spread over folders, so it saves little there.

## Risks

- "ReBAC call volume and latency on listings" (risk register): requests per listing page grow from 1 to 4 for a caller without read on the folder. Items, which carry Pyloros' work, do not grow. Mitigation: decision 2's bound, and the decision cache.
- A runner slower than the failing one can still miss the 500 ms budget: the per-item cost is Pyloros'. The ROADMAP follow-up asks for set-based evaluation upstream.
