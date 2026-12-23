# Search

`GET /v1/files?q=<filter>` finds files and folders by name, type, dates, size, labels, stars, the trash and metadata, in every drive the caller reads and every subtree shared with them. The filter language is parsed in `crates/domain/src/search/`, compiled to SQL with bound parameters only in `crates/adapters/postgres/src/search/`, and run by the use case in `crates/application/src/usecases/search/`; the route is `listFiles` in `crates/interfaces/http/src/routes/files.rs`. The spec is `search` (phase 3). The Rust client (`crates/client`) wraps it.

| Request | Who | Use |
| --- | --- | --- |
| `GET /v1/files?q=...` | `rustdrive:read` | One page of the readable nodes the filter matches |
| `GET /v1/files?q=...&fields=id,name,labels` | `rustdrive:read` | The same, with each result's labels |

A request sends exactly one of `parentId` (list a folder, [files](files.md)) and `q`; both or neither answer **400** `invalid_request`. The folder-listing parameters `trashed` and `foldersFirst` answer **400** with `q`: use the `trashed` term, and `parent = "<folder id>"` to search one folder.

## The filter language

A filter combines terms with `AND`, `OR`, `NOT` (upper case) and parentheses. `NOT` binds tighter than `AND`, and `AND` tighter than `OR`.

```text
query   = or
or      = and { "OR" and }
and     = unary { "AND" unary }
unary   = "NOT" unary | "(" or ")" | term
term    = label:<name> | starred | trashed
        | field op value | field "in" "[" value { "," value } "]" | metadata-field "exists"
value   = "string" | number | true | false
```

Strings are double-quoted; inside them `\"` is a quote and `\\` a backslash. Numbers are JSON numbers. Times are RFC 3339 strings with an offset (`"2026-10-01T00:00:00Z"`); node IDs are UUID strings.

| Field | Values | Operators | Matches |
| --- | --- | --- | --- |
| `name` | string | `=` `!=` `~` `in` | The file or folder name. `~` is a case-insensitive substring; `=` compares exactly |
| `mime` | string | `=` `!=` `~` `in` | The MIME type of the current version; folders have none |
| `owner` | string | `=` `!=` `in` | The user who created the node |
| `parent` | node ID | `=` | Direct children of the folder |
| `under` | node ID | `=` | Anything below the folder, at any depth |
| `created` | time | `=` `!=` `<` `<=` `>` `>=` | When the node was created |
| `modified` | time | `=` `!=` `<` `<=` `>` `>=` | When the node last changed |
| `size` | number | `=` `!=` `<` `<=` `>` `>=` | Size of the current version in bytes |
| `label:<name>` | none | none | Carries the label; the name compares ignoring case |
| `starred` | none | none | Starred by the caller |
| `trashed` | none | none | In the trash. Without this term trashed nodes are left out |
| `metadata.<namespace>.<key path>` | string, number, boolean | `=` `!=` `<` `<=` `>` `>=` `in` `exists` | A value in a [metadata](metadata.md) document. The first two segments are the namespace; the key path is one or more `[a-z0-9_]+` segments into nested objects |

The OpenAPI document lists the same catalog, with an example per field, under the root extension `x-filter-fields` (generated from the parser's table, so it never drifts). Clients build their suggestions from it.

How terms compare:

- A comparison other than `exists` matches only nodes that have the value: a folder (no MIME type) matches neither `mime = "x"` nor `mime != "x"`, and a document without the key matches no comparison of it. Use `NOT` to negate a whole term.
- Metadata values compare by JSON type. A number literal matches only JSON numbers, numerically; a string literal only strings, in byte order for `<` and `>` (so ISO 8601 dates written in one form order chronologically); `true` and `false` only booleans, with `=` and `!=`. A value of another type is no match, never an error.
- Equality on metadata (`=`, `in`) uses the GIN index on the documents and `name ~` the trigram index on names, when the text has three letters or digits in a row; range terms on metadata read the documents of the nodes in scope.
- In the default order, by last change, a search looks at the 20,000 most recently changed nodes first and at the rest only when those do not fill the page. The results are the same; a frequent match is found sooner.

Limits: a filter is at most 2,000 characters, 20 terms, 32 levels of `AND`, `OR` and `NOT`, and 100 values in one `in` list.

### Examples

Every line of this block is a filter the parser accepts (`crates/interfaces/http/tests/search_doc.rs` parses each one):

<!-- search:examples:begin -->
```text
name ~ "q4"
name ~ "q4" AND mime = "application/pdf" AND modified >= "2026-10-01T00:00:00Z" AND size < 1048576
metadata.legal.contract.value > 10000 AND metadata.legal.contract.party exists AND metadata.legal.contract.status in ["signed","archived"]
metadata.legal.contract.status = "signed" AND label:finance
under = "0190a5e0-0000-7000-8000-000000000001" AND mime ~ "image/"
parent = "0190a5e0-0000-7000-8000-000000000001" AND NOT label:draft
(label:finance OR label:legal) AND starred
trashed AND owner = "alice"
created < "2026-01-01T00:00:00+01:00" OR size >= 1e9
metadata.ai.summary.reviewed = true AND NOT metadata.hook.exif.camera exists
name = "x' OR 1=1 --"
name = "a \"quoted\" name"
```
<!-- search:examples:end -->

The last but one finds only a node named exactly `x' OR 1=1 --`: values never become SQL.

These are refused with **400** `invalid_query` (the same test checks that each one fails):

<!-- search:errors:begin -->
```text
label:finance AND (name ~ "q4"
name ~ 4
size ~ "big"
color = "red"
metadata.legal.status = "x"
under = "not-an-id"
```
<!-- search:errors:end -->

## Errors

A filter that does not parse, names an unknown field, uses an operator the field does not take, or compares a value of the wrong type answers **400** `invalid_query`. The problem carries a `detail` and the character `offset` (counted in Unicode characters from 0) the error points at, so a client can mark the position. An unclosed parenthesis points at the `(`: `label:finance AND (name ~ "q4"` answers `"detail": "unclosed parenthesis"` with `"offset": 18`.

## Order and pages

Results are ordered by `orderBy`, ties broken by ID in the same direction: `modifiedTime` (the default), `name` (byte order), `createdTime` or `size`. Without `orderBy` the order is newest change first; with `orderBy` it is ascending unless `descending=true`. `pageSize` is 1 to 100, default 50 (larger values are clamped).

`nextPageToken` continues the search: send it back as `pageToken` with the same `q`, `orderBy` and `descending`. The token is signed and bound to those three, so a token used with another query or order answers **400** `invalid_request`; like every page token it expires after a while (**410** `cursor_expired`).

A page can be short, even empty, while `nextPageToken` is present: one request examines a bounded number of candidates (below). Only a missing `nextPageToken` ends a search. No total is returned, so a search never tells how many matches the caller cannot read.

## Who finds what

A search returns only nodes the caller can read, of the caller's tenant (design D-3.4, decision C8):

1. **Scope.** Before any candidate is read, the use case collects the drives the caller reads and the nodes shared with the caller, with their groups and with their organization (the newest `search.max_share_roots` share rows, as for Shared with me), leaving out those inside a readable drive. A caller with nothing gets an empty page at once.
2. **Candidates.** The database returns the nodes the filter matches in that scope, `search.batch_size` (200) at a time, in the requested order. A drive's root folder is never a result (it stands for the drive), nor is a quarantined upload (until its scan releases it), nor a trashed node unless the filter names `trashed`.
3. **Confirmation.** Candidates are checked with the authorization graph before they are shown: first as many as the page still needs, then the rest of the batch if some of those were unreadable. So a share revoked a moment ago hides its nodes even if the scope still had them. If the graph cannot decide (Pyloros unavailable, an undetermined answer), the search answers **503** `unavailable`: it never guesses.
4. **Cap.** A page stops when it is full, when the candidates run out, or after `search.max_batches` (5) batches. In the last case it carries a `nextPageToken` after the last candidate examined, so a narrow-access caller searching a large tenant pages on instead of waiting.

The three settings are in the `search` section of the configuration ([operations](../operations.md)). Every result is readable, so the results carry the same properties as a folder listing, with the caller's own `starred`.

## Expansions

`fields` selects properties ([conventions](conventions.md)) and also names two expansions, returned only when named (never for an absent `fields` or `*`):

- `labels`: each node's labels (`id`, `name`, `color`, `createdBy`, `createdAt`), by name. It works on `GET /v1/files/{fileId}`, on folder listings and on search, with one read for the whole page.
- `metadata`: every stored metadata document of the node, by namespace (`{"legal.contract": {...}}`), on `GET /v1/files/{fileId}` only. Reading the node is what reading its documents needs, so every stored namespace is returned; `system.labels` is never stored and never appears.

A metadata write does not change the node, so the node's `etag` property stays the same. The `ETag` header of a `GET /v1/files/{fileId}` that embeds documents or labels also covers them: it changes when an embedded document is written or a label is attached, detached, renamed or recolored. Use it to revalidate the response; to update the file, send the `etag` property in `If-Match`.

## Example

Alice files two reports and a note in a new folder, labels one report, records a contract status on it, and searches. `RUSTDRIVE_TOKEN` is a member's token. `scripts/smoke/search.sh` runs exactly this block against a server and checks that it prints the output below; the CI `smoke` job runs it on every pull request.

<!-- smoke:search:begin -->
```bash
API=${RUSTDRIVE_URL:-http://127.0.0.1:8080}
AUTH="Authorization: Bearer $RUSTDRIVE_TOKEN"
JSON="Content-Type: application/json"
search() { curl -fsS -G -H "$AUTH" "$API/v1/files" --data-urlencode "q=$1" "${@:2}"; }

# 1. A folder with three files, and a label on one of them.
root=$(curl -fsS -H "$AUTH" "$API/v1/drives" | jq -r '.drives[] | select(.kind == "personal") | .rootId')
folder=$(curl -fsS -H "$AUTH" -H "$JSON" "$API/v1/files" \
  -d "{\"kind\":\"folder\",\"parentId\":\"$root\",\"name\":\"search-$$\"}" | jq -r .id)
for name in q3-report.pdf q4-report.pdf notes.txt; do
  printf '%s' "$name" | curl -fsS -H "$AUTH" -H "Content-Type: application/pdf" --data-binary @- \
    "$API/v1/files?uploadType=media&parentId=$folder&name=$name" | jq -r .id > "$name.id"
done
label=$(curl -fsS -H "$AUTH" -H "$JSON" "$API/v1/labels" \
  -d "{\"name\":\"finance-$$\",\"color\":\"#2e7d32\"}" | jq -r .id)
q4=$(cat q4-report.pdf.id)
curl -fsS -X PUT -H "$AUTH" "$API/v1/files/$q4/labels/$label"
curl -fsS -X PUT -H "$AUTH" -H "$JSON" "$API/v1/files/$q4/metadata/legal.contract" \
  -d '{"status":"signed","value":25000}' > /dev/null

# 2. Search the folder by name, newest change first, one result per page.
search "under = \"$folder\" AND name ~ \"REPORT\"" | jq -c '[.files[].name]'
search "under = \"$folder\" AND name ~ \"report\"" -d pageSize=1 | jq -c '{n: [.files[].name], more: has("nextPageToken")}'

# 3. Metadata and labels; the labels expansion.
search "under = \"$folder\" AND metadata.legal.contract.value > 10000 AND label:finance-$$" \
  -d fields=name,labels | jq -c '.files[] | {name, labels: (.labels | length)}'

# 4. The metadata expansion, and a syntax error with its offset.
curl -fsS -H "$AUTH" "$API/v1/files/$q4?fields=name,metadata" | jq -c "{name, metadata}"
curl -sS -G -H "$AUTH" "$API/v1/files" --data-urlencode 'q=label:finance AND (name ~ "q4"' \
  | jq -c '{code, offset}'
```
<!-- smoke:search:end -->

It prints:

<!-- smoke:search-output:begin -->
```text
["q4-report.pdf","q3-report.pdf"]
{"n":["q4-report.pdf"],"more":true}
{"name":"q4-report.pdf","labels":1}
{"name":"q4-report.pdf","metadata":{"legal.contract":{"status":"signed","value":25000}}}
{"code":"invalid_query","offset":18}
```
<!-- smoke:search-output:end -->

The first search is newest first because the label and the metadata do not change the node: `q4-report.pdf` is first only because it was uploaded after `q3-report.pdf`.
