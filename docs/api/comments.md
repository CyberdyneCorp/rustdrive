# Comments

Comments are threaded discussions on a file, optionally anchored to a place in it. The code is in `crates/application/src/usecases/comments/`, `crates/adapters/postgres/src/comments.rs` and `crates/interfaces/http/src/routes/comments.rs`; the spec is `comments` (phase 3, design D-3.5 and decisions C6, C7 and C16 of `openspec/changes/archive/2026-12-13-phase-3-metadata-search/design.md`). The Rust client (`crates/client`) wraps every route.

| Request | Who | Use |
| --- | --- | --- |
| `GET /v1/files/{fileId}/comments` | `rustdrive:read`, `read` on the file | The file's threads, newest first, each with its replies |
| `POST /v1/files/{fileId}/comments` | `rustdrive:write`, `comment` on the file | Start a thread, or reply with `parentId` |
| `GET /v1/files/{fileId}/comments/{commentId}` | `rustdrive:read`, `read` on the file | One comment |
| `PATCH /v1/files/{fileId}/comments/{commentId}` | `rustdrive:write`, `comment` on the file | Edit the body (author only), resolve or reopen a thread |
| `DELETE /v1/files/{fileId}/comments/{commentId}` | `rustdrive:write`, `comment` for the author, `manage` for anyone else | Delete a comment |

Access follows the usual rule ([authz](../authz.md)): without `read` on the file the answer is **404**, with `read` but not the access the row names it is **403**. Comments attach to files only: a folder or a shortcut answers **400** `invalid_request`. A trashed file's comments can be read but not changed (**409** `conflict`) until it is restored; deleting the file for good deletes its comments. When the authorization graph cannot answer (Pyloros down or over its limits) the answer is **503**, never an allow or a denial.

## Threads and replies

`POST /v1/files/{fileId}/comments` takes:

| Field | Meaning |
| --- | --- |
| `body` | Markdown, 1 to 10,000 characters, not only whitespace (**400** otherwise). Stored and returned as given: clients render it as untrusted Markdown, without raw HTML |
| `anchor` | Optional: where the comment points, in the form annotations use (`text_range`, `bbox` or `time_range`, see [annotations](annotations.md)). An invalid anchor is **422** `invalid_anchor` |
| `parentId` | Optional: the comment to reply to. A reply to a reply joins the root's thread, so threads are one level deep and every reply names the root as `parentId` and `threadId`. An ID that is no comment of this file is **400** `invalid_request` |

The answer is **201** with the comment: `id`, `fileId`, `threadId` (a root names itself), `parentId` (replies only), `author`, `body`, `anchor`, `mentions`, `createdAt`, `editedAt`, `deletedAt` and, on a root, `resolution` (`resolvedBy`, `resolvedAt`).

`GET /v1/files/{fileId}/comments` answers `{"threads": [{"root": ..., "replies": [...]}], "nextPageToken": ...}`: threads newest root first, each with all its replies oldest first. `?resolved=true` keeps resolved threads only, `?resolved=false` open ones; `pageSize` (1 to 1000, default 100) and `pageToken` page the threads, and a page token only continues the listing (file and `resolved` filter) that issued it.

## Edit, resolve, reopen and delete

`PATCH` takes `body`, `resolved` or both; absent members stay as they are, and a patch with neither is **400**.

- **Body.** Only the author edits a comment (**403** for anyone else, even a manager). The new body's mentions are checked like a new comment's. `editedAt` is set.
- **Resolution.** Any user with `comment` resolves (`"resolved": true`) or reopens (`false`) a thread, through its root; on a reply the answer is **400**. Resolving a resolved thread, or reopening an open one, changes nothing and writes no event.

`DELETE` answers **204**. The author deletes their comment with `comment` on the file, anyone else needs `manage`. Deleting a thread's root that has replies keeps the root for them as deleted: it lists with `deletedAt` and without `body` or mentions, it can still be resolved and replied to, but its body can no longer be edited (**409**) and deleting it again is **404**. Deleting the last reply of such a root deletes the root too. A reply sent while its root is being deleted either arrives first (and the root is kept for it) or fails with **409** `conflict`; it is never lost with the root.

## Mentions

A body mentions a user as `@` followed by their user ID (`[A-Za-z0-9._:-]`, 1 to 255 characters); an `@` inside a word (`bob@example.com`) is no mention, and a trailing `.` or `:` ends the sentence, not the ID. A comment mentions at most 20 distinct users (**400** beyond). Each mentioned user must have signed in to the tenant and hold `read` on the file; the check runs before anything is written, one authorization check per mentioned user. Any other mention answers **422** `invalid_mention` with `users`, the users that cannot be mentioned, and stores nothing: a mention never shares a file. The comment's `mentions` lists the mentioned users, sorted.

## Events

Every change writes an event naming the file (`fileId`, `driveId`), the actor, and in `fields` the `thread_id`, the `comment_id` and the `mentions` (the users the comment mentions, or mentioned before its deletion). No event carries a body.

| Kind | When | Audited |
| --- | --- | --- |
| `comment.created` | A thread or reply is created | Like `file.updated` |
| `comment.updated` | The author changed the body | Like `file.updated` |
| `comment.resolved`, `comment.reopened` | A thread's resolution changed | Like `file.updated` |
| `comment.deleted` | A comment was deleted | Always |

They are in the [change feed](changes.md) for every user who can read the file, so a client shows new comments live and a mentioned user learns of a mention.

## Example

Comment on a file, reply twice (the reply to the reply joins the thread), mention yourself, see a mention of a user who cannot read the file refused, resolve the thread, delete its root and see the replies stay, and read the change feed. `scripts/smoke/comments.sh` runs exactly this block against a server and checks that it prints the output below; the CI `smoke` job runs it on every pull request.

<!-- smoke:comments:begin -->
```bash
API=${RUSTDRIVE_URL:-http://127.0.0.1:8080}
AUTH="Authorization: Bearer $RUSTDRIVE_TOKEN"
JSON="Content-Type: application/json"

# 1. A file in the personal drive, and the current end of the change feed.
root=$(curl -fsS -H "$AUTH" "$API/v1/drives" | jq -r '.drives[] | select(.kind == "personal") | .rootId')
file=$(printf 'Q3 numbers' | curl -fsS -H "$AUTH" --data-binary @- \
  "$API/v1/files?uploadType=media&parentId=$root&name=comments-demo-$$.txt" | jq -r .id)
cursor=$(curl -fsS -H "$AUTH" "$API/v1/changes/start-cursor" | jq -r .cursor)

# 2. A thread anchored to characters 0-2, a reply, and a reply to that reply.
thread=$(curl -fsS -H "$AUTH" -H "$JSON" "$API/v1/files/$file/comments" \
  -d '{"body":"Is Q3 final?","anchor":{"type":"text_range","start":0,"end":2}}')
id=$(echo "$thread" | jq -r .id)
me=$(echo "$thread" | jq -r .author)
reply=$(curl -fsS -H "$AUTH" -H "$JSON" "$API/v1/files/$file/comments" \
  -d "{\"body\":\"Not yet\",\"parentId\":\"$id\"}" | jq -r .id)
curl -fsS -H "$AUTH" -H "$JSON" "$API/v1/files/$file/comments" \
  -d "{\"body\":\"Friday, then\",\"parentId\":\"$reply\"}" \
  | jq -c --arg id "$id" '{joinsTheRoot: (.threadId == $id and .parentId == $id)}'

# 3. Mention yourself; a user who cannot read the file is refused and nothing is stored.
curl -fsS -H "$AUTH" -H "$JSON" "$API/v1/files/$file/comments" \
  -d "{\"body\":\"Noted, @$me.\",\"parentId\":\"$id\"}" | jq -c --arg me "$me" '{mentionsMe: (.mentions == [$me])}'
curl -sS -H "$AUTH" -H "$JSON" "$API/v1/files/$file/comments" \
  -d '{"body":"@nobody-here have a look"}' | jq -c '{code, users}'

# 4. Resolve the thread, then list resolved threads.
curl -fsS -X PATCH -H "$AUTH" -H "$JSON" "$API/v1/files/$file/comments/$id" \
  -d '{"resolved":true}' | jq -c '{resolved: (.resolution != null)}'
curl -fsS -H "$AUTH" "$API/v1/files/$file/comments?resolved=true" \
  | jq -c '[.threads[] | {body: .root.body, replies: (.replies | length)}]'

# 5. Delete the root: it stays, deleted and without a body, for its three replies.
curl -fsS -X DELETE -H "$AUTH" "$API/v1/files/$file/comments/$id"
curl -fsS -H "$AUTH" "$API/v1/files/$file/comments" \
  | jq -c '.threads[] | {body: .root.body, deleted: (.root.deletedAt != null), replies: (.replies | length)}'

# 6. The change feed: one change per comment change, without bodies.
curl -fsS -H "$AUTH" "$API/v1/changes?cursor=$cursor" | jq -r '.changes[].kind'
```
<!-- smoke:comments:end -->

It prints:

<!-- smoke:comments-output:begin -->
```text
{"joinsTheRoot":true}
{"mentionsMe":true}
{"code":"invalid_mention","users":["nobody-here"]}
{"resolved":true}
[{"body":"Is Q3 final?","replies":3}]
{"body":null,"deleted":true,"replies":3}
comment.created
comment.created
comment.created
comment.created
comment.resolved
comment.deleted
```
<!-- smoke:comments-output:end -->
