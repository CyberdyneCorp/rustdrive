# AI insights

A file's insights are what a model wrote about it: a short summary, the text found in a picture, and suggestions from the organization's labels. Who decides that a file is sent, what is sent and how long insights are kept is in [ai.md](../ai.md). The code is in `crates/application/src/usecases/ai/`, `crates/interfaces/http/src/routes/insights.rs` and `routes/admin_ai.rs`. The Rust client (`crates/client`) wraps every route.

| Request | Who | Use |
| --- | --- | --- |
| `GET /v1/files/{fileId}/insights` | `rustdrive:read`, read access | Read them. Asks for nothing |
| `POST /v1/files/{fileId}/insights` | `rustdrive:write`, write access | Ask for them, which **sends the file** to the organization's provider unless they exist |
| `DELETE /v1/files/{fileId}/insights` | `rustdrive:write`, write access | Delete them, for every file with the same content |
| `GET /v1/admin/ai` | `rustdrive:admin`, `drive.admin.ai` | The provider, its notice, the consent and its use |
| `PUT /v1/admin/ai` | `rustdrive:admin`, `drive.admin.ai` | Consent, or withdraw |

While the operator has the feature off, or the organization has no consent in force, the three file routes answer **404** `ai_off` for every file, also for one that does not exist.

Share links, file requests, published sites, S3, WebDAV, MCP, the change feed and webhooks show nothing of insights.

## Which files

Every file carries `canDescribe`, in `GET /v1/files/{fileId}`, listings, search results and the other answers holding a file. It is true when a `POST` by this caller with this token would be accepted: the feature is on, the consent is in force, the caller has write access and the write scope, and the file's declared type and size qualify, it is not in the trash or quarantine, and no folder above it is confidential. It promises an attempt, not insights, and says nothing about the limits. Offer the action only where it is true.

`canDescribe` is not part of the file's `ETag`, like `starred`: a revalidated copy (**304**) can show an earlier value, for example from before a consent.

## Reading and asking

Every answer, errors included, has `Cache-Control: private, no-store`.

| Answer | When |
| --- | --- |
| **200** | The insights. To a `POST` too when they exist already: nothing is sent |
| **202** | Not there yet. `{"state": "making"}` with `Retry-After: 2`: a job is queued or running. `{"state": "waiting"}` with `Retry-After: 60`: the model gateway did not answer, and the file is sent when it does, which can take hours. Read again after `Retry-After` |
| **403** `insufficient_scope` | The token lacks the scope |
| **403** `forbidden` | `POST` or `DELETE` by somebody who may only read the file. Audited |
| **404** `ai_off` | See above |
| **404** `not_found` | No such file, or the caller may not read it. Audited, like a download |
| **404** `no_insights` | A readable file without insights. After an attempt that made none, `reason` says why; `Retry-After` is there while it may not be asked for again yet |
| **409** `ai_not_allowed` | `POST`: a type that cannot be described, or a file below a confidential folder |
| **409** `conflict` | `POST`: the file is in the trash. `DELETE`: the insights are being made |
| **410** `content_destroyed` | The content's key was shredded |
| **429** `rate_limited`, `ai_limit` | `POST`: more than 20 files a minute by one person, or the organization's files of the day are used up. `Retry-After` says how long |

```json
GET /v1/files/0198f0a2-…/insights
{
  "fileId": "0198f0a2-…",
  "versionId": "0198f0a3-…",
  "summary": "An invoice from Ann for May.",
  "language": "en",
  "text": "INVOICE 12 …",
  "suggestedLabels": [
    {"id": "0198e111-…", "name": "finance", "color": "#2e7d32", "createdBy": "ann", "createdAt": "2026-05-04T09:00:00Z"}
  ],
  "truncated": false,
  "outdated": false,
  "models": ["chat-v1"],
  "provider": "example",
  "madeAt": "2026-12-22T10:00:00Z"
}
```

`text` is there only for a picture with text. `truncated`: the file was longer than what was sent. `outdated`: an older release made them. Suggested labels are attached by nobody until a person does it, with the [label routes](labels.md).

**`summary`, `text` and `language` are untrusted.** A file can make a model write anything. Show them as plain text, never as HTML or Markdown, and never act on them. In a terminal, remove control characters and escape sequences first (`rustdrive_client::plain_text`).

`reason` with `no_insights` is one of `unsupported`, `damaged`, `too_large`, `no_text`, `memory`, `crashed` (not tried again by this release) and `timeout`, `bad_answer`, `error` (may be asked for again after `Retry-After`).

A `POST` takes no body and is idempotent by itself: one job per content, however many ask. An `Idempotency-Key` is ignored, because a stored response would keep insights that a shred, a deletion or a withdrawn consent has ended.

## Deleting

**204**: the insights are unreadable, for every file with the same content. **404** `no_insights` when there are none. **409** `conflict` while a job for them is queued or running, and then nothing is deleted: ask again when they are there. A file that waits for the gateway can be deleted: it is not sent any more.

## The organization's consent

```json
GET /v1/admin/ai
{
  "state": "none",
  "provider": {
    "id": "example",
    "notice": "Run by Example Org in Lisbon. Nothing is stored or logged.",
    "noticeSha256": "5f2c…",
    "encryptedTransport": true
  },
  "dailyFiles": 500,
  "usage": []
}
```

`state` is `none`, `in_force`, `lapsed` (the operator changed the provider or the notice since) or `withdrawn`. `consent` says who gave it, when, and who withdrew it. `usage` has the files and tokens of each of the last 30 days on which there were any. When `encryptedTransport` is false, files travel to the gateway unencrypted: tell the administrator.

To consent, send back the provider and the hash of the notice **as they were shown**:

```json
PUT /v1/admin/ai
{"enabled": true, "providerId": "example", "noticeSha256": "5f2c…"}
```

To withdraw, send `{"enabled": false}`. Both answer **200** with the same body as `GET`, and are audited (`ai.consent_changed`). A withdrawal ends every insight of the organization ([ai.md](../ai.md#who-decides)).

| Answer | When |
| --- | --- |
| **400** `invalid_request` | `enabled: true` without `providerId` or `noticeSha256`, or a hash that is not 64 hexadecimal digits |
| **403** `insufficient_scope`, `forbidden` | The token lacks `rustdrive:admin`, or the caller lacks `drive.admin.ai` (audited) |
| **404** `ai_off` | The operator has the feature off. A consent given before can still be withdrawn: that `PUT` answers **200**, without `provider` |
| **409** `conflict` | The operator changed the provider or the notice after it was shown. Read it again |
