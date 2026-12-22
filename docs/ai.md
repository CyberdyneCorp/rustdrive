# AI insights: what is sent, what is kept, what ends it

Rustdrive can have a model describe a file: a short summary, the text found in a picture, and suggestions from the organization's labels. The model runs behind a **gateway**, a server that the operator of the installation chooses and that somebody else may run. To be described, a file's content leaves Rustdrive unencrypted, so nothing is sent unless three people each agreed. This page describes who decides, what leaves, what is kept and for how long. The design is `openspec/changes/ai-metadata-pipeline/design.md`.

The routes are in [api/insights.md](api/insights.md). In the web app people ask for insights in a file's preview, and an administrator consents in Admin → AI ([below](#in-the-web-app)). In a terminal, `rustdrive insights` reads them and, with `--request`, asks for them ([cli.md](cli.md#ai-insights)); the TUI's preview shows the summary and never asks ([tui.md](tui.md#preview-and-sharing)).

## Who decides

| Who | Decides | How |
| --- | --- | --- |
| The operator | Whether there is a gateway, and which | `ai.enabled` and the other `ai.*` [settings](operations.md); off by default |
| An administrator of the organization, with `drive.admin.ai` | Whether the organization's files may go there | A consent to the provider and its notice, as shown. Audited |
| A person with write access to the file | That this file is sent | Asking for its insights. Nothing is sent on upload, on viewing or in the background |

A consent is for one provider and one notice, byte for byte. If the operator changes either, the consent **lapses**: nothing more is sent and stored insights are hidden until an administrator consents again. Insights of a lapsed consent are deleted after 30 days.

Withdrawing works at any time, also while the operator has the feature off. Reading, sending and storing stop at once, whatever is under way, and `ai.sweep` deletes the organization's insights within about a minute. Consenting again brings nothing back. Labels that people accepted stay.

`ai.enabled = false` hides insights and stops sending, but deletes nothing.

## What is sent

| Content | Sent |
| --- | --- |
| A text: a UTF-8 file, up to `ai.max_text_bytes` (200,000 bytes); the rest is cut and the insights say so | Yes, once |
| A picture: JPEG, PNG, WebP or GIF, redrawn as a JPEG of at most 2,048 pixels a side by the [thumbnail decoder](thumbnails.md#the-larger-picture), without EXIF, GPS position or other metadata | Yes, twice: for its text, then for its description |
| Names of up to 200 of the organization's labels, the most used first | Yes, to choose from |
| The file's name, its path, owner, comments, metadata, other files | Never |
| Names or identifiers of the organization or of a person | Never |
| Files below a confidential folder, in quarantine, in the trash or shredded; versions that are not current | Never |
| Anything else (PDF, Office, video) | Not yet |

The type is decided from the bytes, not from the name. Pictures need a build with the decoder module, but not `thumbnails.enabled`; the limits `thumbnails.max_pixels`, `memory_bytes`, `max_source_bytes` and `timeout_ms` apply.

An unusable answer is asked for once more, so a file can be sent twice as often as the table says. So can a file whose answer was under way when a [fenced move](#when-the-organization-moves-to-another-shard) began.

### Checked before every request

Immediately before **each** request the worker asks whether the person who asked still has write access to the file. Then it checks all of this in one transaction, and commits an audit entry in the same transaction. If the entry cannot be written, nothing is sent.

1. The consent is in force for the configured provider, and is the one the job started under.
2. The file exists, is not in quarantine or in the trash, and its current version is the one asked for.
3. No folder above it is confidential.
4. The content is live and its key is not shredded.

The entry, `ai.content_sent`, names the file, the version, the person who asked, the provider, the operation and the number of bytes, never content. It is hidden from the change feed and webhooks ([audit.md](audit.md)).

**The person's access** is checked when they ask and again before each request, because a file may wait for days, or for months while `ai.enabled` is off:

- **Lost** (removed from the drive, reduced to reading, a share revoked): nothing is sent, and the file no longer waits. Somebody with write access must ask again.
- **Undecided**, because the authorization backend does not answer: nothing is sent, and the file waits as in an outage of the gateway.

The question goes to the authorization backend without the [decision cache](authz.md#decision-cache). A revocation counts once it is delivered there; one that commits after the answer does not stop the request that follows it.

The check follows drives, folders and shares, the only things that give write access to a file, and never a role: an administrator's role gives none either. It does not notice that somebody **left the organization**. While that person still owns a personal drive, or is still a member of a shared one, a file they asked for before leaving can be sent. Remove them from shared drives when they leave.

### What cannot be taken back

Withdrawing, deleting and [crypto-shredding](keys.md#crypto-shredding) end what Rustdrive keeps. They do not reach what a gateway received before. A shred that commits while a request is under way does not stop that request; its answer is thrown away.

## Before turning it on: ask the gateway's operator

Rustdrive can neither see nor delete what a gateway stores. Get these answers in writing, and repeat them in `ai.provider_notice`, which administrators read before they consent:

- [ ] Prompts and answers are neither stored nor logged, and response caching is off.
- [ ] Who has access to the machines and to the gateway's administration.
- [ ] The connection is HTTPS. `ai.allow_http` is for a private network only, and is shown to administrators.
- [ ] They tell the installation before a model changes.

Turn `ai.enabled` on once every node runs this release ([upgrades](ops/upgrades.md#ai-insights-shard-migration-1600)).

## Asking, reading, deleting

| Action | Needs | Otherwise |
| --- | --- | --- |
| Any of them | the feature on and a consent in force | `ai_off` |
| Ask | write access | 404 without read access, 403 with read access only, both audited |
| | a file that may be sent | `ai_not_allowed` (confidential, unsupported type), 409 (in the trash), 410 `content_destroyed` |
| | the limits below | 429 |
| Read | read access, checked as a download is | 404 or 410 as for a download; `no_insights` when nobody asked, or below a confidential folder |
| Delete | write access | as for asking; confidential and trashed files' insights may be deleted. 409 `conflict` while they are being made, and nothing is deleted |

Files in the API carry `canDescribe`: whether the caller may ask for this one ([api/insights.md](api/insights.md#which-files)).

Insights belong to the content, as [thumbnails](thumbnails.md#when-a-thumbnail-is-made) do: copies, restored versions and identical uploads share them, one job serves everybody who asks, and deleting them deletes them for all these files. Somebody who uploads a copy and finds insights at once learns that the organization already had that content. Content of confidential folders is never shared this way.

A deletion and a job for the same content exclude each other: both take a lock on the content, so a deletion either finds the job and answers 409, or is complete before the job can be queued. Insights never come back after a 204 unless somebody asks again. A file that waits for the gateway has no job; deleting ends the wait.

**What a model writes is not to be trusted.** A file can contain instructions, and no prompt reliably stops a model from following them. So the model gets no tools and no other file, its answer is checked (length, form, control characters), suggested labels must exist in the catalog, and none is attached until a person accepts it. A wrong summary remains possible.

## In the web app

**AI insights**, beside a file's preview, shows when the file has insights, or when the person may ask for them (`canDescribe`).

- **Describe** says next to the button that the content goes to the organization's provider and cannot be called back. While the insights are made, or the file waits for the gateway, the panel says which; the preview works as usual, and the person can leave the page.
- The summary, the text of a picture (with **Copy text**) and the suggested labels are marked "Written by AI. May be wrong." and shown as plain text. **Accept** attaches one label; nothing is attached without it.
- **Delete insights** is there for people who may ask, but not while insights are being made or waited for. To have insights made again, delete them and choose **Describe**.
- Insights are kept in the page's memory only: not in browser storage, URLs or the browser's cache.

**Admin → AI** (`drive.admin.ai`) shows the provider, the whole notice, a warning when the connection is not encrypted, what is sent, the consent, and the use of the last 30 days. If the operator changed the provider or the notice after the page was opened, consenting allows nothing: the page shows the current notice and asks again. Withdrawing says what is deleted and asks for a confirmation. While the operator has the feature off, a consent given before can still be withdrawn there.

A page that is already open does not notice that a consent was given or withdrawn. Opening the file again does; no reload is needed.

## Limits

| Limit | Default | Setting |
| --- | --- | --- |
| Files per organization and UTC day | 500 | `ai.daily_files_per_tenant`; beyond it `429 ai_limit` until midnight UTC |
| Files per person and minute | 20 | fixed; `429 rate_limited` |
| Files at once, per shard | 1 | `jobs.kinds."ai.process".max_running` |
| Bytes of a text | 200,000 | `ai.max_text_bytes` |

A file counts once, also when it then waits for the gateway. Reading existing insights and asking for a file whose job is queued already cost nothing. Tokens are counted per organization and day; they limit nothing. Insights are not charged to anyone's [storage quota](quotas.md).

Such a job mostly waits, but holds one of the worker's `jobs.concurrency` slots (4 by default). Raise both together ([in the environment](ops/coolify.md#10-ai-insights-optional)).

## How a job ends

| What happened | Result |
| --- | --- |
| Insights | Stored, encrypted |
| The file's fault: no text, not UTF-8, damaged, too large | `refused`. Not tried again before a release with a newer pipeline |
| An unusable answer, twice; a request the gateway rejects | `failed`. May be asked for again after an hour |
| The gateway is unreachable, slow, busy (429), failing (5xx) or refuses the key | The file **waits**, 5 minutes or as long as the gateway says (`Retry-After`). `ai.sweep` queues it again. Nothing is dead-lettered |
| Storage or the decoder fails, or the worker dies | Retried; the third attempt sends nothing and records the failure |
| The person who asked lost write access | Nothing is sent, and the file no longer waits. It must be asked for again |
| The authorization backend cannot say whether they still have it | The file **waits** 5 minutes, as for the gateway |
| The consent, the file or its content ended meanwhile | Nothing is stored, and the unfinished object is deleted |

### When the gateway is down

After five outages in a row, or one refused key (401 or 403), a worker stops sending files. It then sends a built-in sample, never a file, at most once a minute while files wait, and starts again when the sample is answered. The alerts are `RustdriveAiGatewayDown` (files have waited for 15 minutes) and `RustdriveAiKeyRefused`.

- **Down or busy:** nothing to do in Rustdrive. The files that wait are described once the gateway answers.
- **Key refused:** fix `ai.api_key`, and restart the workers.
- **To stop waiting:** set `ai.enabled = false`. Files that wait are kept for when it is on again.

## Operator commands

They use the server's configuration and need no running server. None prints the gateway's key or address.

| Command | What it does |
| --- | --- |
| `rustdrive admin ai status` | Whether the feature is on, the provider, whether the connection is encrypted, the models, missing settings, the files that wait on each shard, and each tenant's consent and use of the last 30 days. Sends nothing |
| `rustdrive admin ai check` | Sends every configured model a built-in sample, never a file, and prints whether it answered and how long it took. Exits 1 if one failed. Embeddings are "not configured" in this release |
| `rustdrive admin ai purge [--tenant <org>]` | Deletes the insights of one tenant, or of every tenant on every configured shard, in audited batches of 500 contents (`ai.purged`). The files stay. If it breaks off, what is deleted stays deleted; run it again to finish |

`check` needs `ai.enabled`, the key and the models. To try a gateway before turning the feature on, set `RUSTDRIVE_AI__ENABLED=true` for that one command. A purge does not stop anybody from asking again: set `ai.enabled = false` first to end it for good.

## Storage and lifetime

The summary, the text and the suggested labels' IDs are one JSON document in a blob of its own: a random key wrapped by the organization's KEK, a random object name, no dedup locator. Key rotation re-wraps it. The table `ai_insights` holds the state, model names and token counts, never content, and the text is not in the search index.

One function, `drop_derived` in `crates/application/src/content/accounting.rs`, ends a content's thumbnails and insights in the transaction that ends the content:

| When | Insights |
| --- | --- |
| The content's key is shredded | Unreadable in the same transaction. A tenant shred destroys the KEKs that wrap the documents' keys |
| Blob GC deletes the content | Unreadable in the same transaction; the object is collected after the grace period |
| A person deletes them, an operator purges, a consent is withdrawn, or lapsed 30 days ago | Unreadable, in batches of 500 contents, each with an audited `ai.purged` |
| No eligible file holds the content: deleted, or below a confidential folder | Hidden from readers at once; deleted by `ai.sweep`, which looks every hour |

Insights are derived copies, not evidence, so a [legal hold](retention.md) keeps the file and not its insights. Backups of the database hold the wrapped keys until they expire, as for every file ([privacy.md](privacy.md)).

## `ai.sweep`

A singleton that runs every minute, with the feature on or off:

1. dates consents that lapsed;
2. deletes insights whose consent was withdrawn, or lapsed 30 days ago;
3. once an hour, and when a node takes over, deletes insights of contents without an eligible file;
4. while the feature is on, queues files whose wait is over, and forgets those that may not be sent any more. The job, not the sweep, checks the access of the person who asked.

It leaves an organization alone while it is being moved to another shard.

## When the organization moves to another shard

The consent, the days' use, the insights and the files that wait move with the organization ([tenant moves](ops/sharding/moves.md)). Nothing is made again: the destination serves the insights without asking the gateway, and today's use still counts there.

- **During the fence** insights can be read. Asking, deleting and withdrawing answer 503 `tenant_moving`; try again after the move.
- **Files that wait, or whose job is queued,** are sent by the destination only, once. The source sends nothing after the fence.
- **A file whose answer is under way:** an online move waits for the answer before its fence, and the insights move along. A fenced move starts with the fence, so the answer cannot be stored: the file is sent again, by the destination, with an audit entry of its own.

Every shard's workers need the same `ai.*` settings. With another provider or notice the consent would lapse.

## Records and metrics

Logs, job rows, events and errors hold identifiers, reasons, sizes and times. They never hold a file's text, a prompt, an answer or the gateway's error text.

| Metric | Labels | |
| --- | --- | --- |
| `rustdrive_ai_requests_total` | `operation`, `outcome` | Requests to the gateway; `operation="probe"` is the sample |
| `rustdrive_ai_request_duration_seconds` | `operation` | |
| `rustdrive_ai_tokens_total` | `operation`, `direction` | As the gateway counts them |
| `rustdrive_ai_waiting` | | Files that wait, set by the node that runs `ai.sweep` |
| `rustdrive_ai_gateway_up` | | 1 while this worker sends files, 0 while it holds them back |

The Workers dashboard has an AI insights row ([observability](ops/observability.md#dashboards)).

## Testing

Every test uses a fake gateway; none needs the real one.

```sh
# Fakes: consent, who may ask, what a request contains, every way a job ends, each end between
# two requests and before the commit, access lost while a file waits, outages, limits, the
# sweep, the purge.
cargo test -p rustdrive-application usecases::ai
# The routes, `canDescribe`, the consent, and nothing of it through a link or the feed.
cargo test -p rustdrive-http --test insights
# PostgreSQL: shreds, delete with GC, a withdrawal and a confidential folder before, during and
# after the job and at the same time; every deletion path against held content; and a marker in
# a file and its answers, looked for in every table, log line and error.
RUSTDRIVE_TEST_DATABASE_URL=... cargo test -p rustdrive-postgres \
  --test ai_races --test deletion_paths --test ai_markers --test ai
# Tenant moves, fenced: insights, consent, use and files that wait arrive and go on. With the
# logical pair (scripts/pg_logical_pair.sh) also online.
RUSTDRIVE_TEST_DATABASE_URL=... cargo test -p rustdrive --test tenant_move_online insights::
# The operator commands, against a gateway of the test's own.
RUSTDRIVE_TEST_DATABASE_URL=... cargo test -p rustdrive --test ai_admin
# The web panel and Admin → AI: polling with fake timers, markup that stays text, axe.
(cd web && npx vitest run src/lib/models/ai src/lib/viewmodels/ai src/lib/views/ai)
# Consent, describe, accept and withdraw, the text in a picture, and a file that waits while the
# gateway refuses, in a browser, on the stack of web/README.md.
(cd web && npm run test:stack -- insights)
```

Raise `PIPELINE_VERSION` (`crates/application/src/usecases/ai/mod.rs`) with every change to the prompts, to what is read of a file, or to the checks of an answer.
