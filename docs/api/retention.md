# Retention policies and legal holds

How long deleted files and old versions are kept, and content that nobody may delete for good. What the rules mean, what a hold covers and what is guaranteed is in [retention and legal hold](../retention.md). The code is in `crates/interfaces/http/src/routes/retention.rs` and `legal_holds.rs`. The Rust client (`crates/client`) wraps every route.

## Policies

Every route needs the scope `rustdrive:admin` and the permission `drive.admin.retention`, which the admin role holds. Those that change something also need `rustdrive:write`.

| Request | Use |
| --- | --- |
| `GET /v1/admin/retention/policies` | Every scope with a policy in force or waiting. The organization's own is first, always |
| `GET /v1/admin/retention/policies/{scope}` | One scope, also one without a policy |
| `POST /v1/admin/retention/policies/preview` | What a change would do. Changes nothing |
| `PUT /v1/admin/retention/policies/{scope}` | Replace the scope's rules |
| `DELETE /v1/admin/retention/policies/{scope}/pending` | Cancel the change that waits for its time; answers the cancelled revision, **404** when none waits |

A **scope** is `tenant` or a folder's ID. A drive is its root folder. A folder of another organization is **404**; a file or any other text is **400**.

```json
GET /v1/admin/retention/policies/tenant
{
  "scope": "tenant",
  "inForce": {
    "revision": 2,
    "rules": {"trashDays": 60, "versionKeepLast": 10, "versionKeepDays": null},
    "effectiveAt": "2026-12-01T09:00:00Z",
    "createdBy": "user-1",
    "createdAt": "2026-12-01T09:00:00Z"
  },
  "pending": null,
  "effective": {
    "trashDays": {"value": 60, "source": "tenant"},
    "versionKeepLast": {"value": 10, "source": "tenant"},
    "versionKeepDays": null
  }
}
```

- `rules` are the scope's own. `trashDays` is 1 to 3650 or `"forever"`, `versionKeepLast` at least 1, `versionKeepDays` 1 to 36500. `null` inherits the rule.
- `inForce` is `null` for a scope that never had a policy; its rules are all `null` once the policy was removed. `pending` is the change that waits until its `effectiveAt`.
- `effective` is what applies in the scope now. `source` is `tenant`, a folder's ID, or `installation` for the configured trash period. A version rule is `null` when nothing sets it.

### Changing a policy

`PUT` replaces **all** the scope's rules: a rule left out is inherited from then on, and leaving all of them out removes the policy. A member the server does not know is **400**, so a misspelled rule is never read as "inherit".

A change that only keeps content longer applies at once. One that could delete something sooner needs a preview first:

```json
POST /v1/admin/retention/policies/preview
{"scope": "tenant", "rules": {"trashDays": 7, "versionKeepLast": 10}}

200
{
  "current": {"scope": "tenant", "...": "..."},
  "shortens": true,
  "effectiveAt": "2026-12-19T12:00:00Z",
  "due": {"trashedItems": 14, "trashedBytes": 52428800, "versions": 0, "versionBytes": 0},
  "confirmationToken": "…",
  "expiresAt": "2026-12-16T12:10:00Z"
}
```

`due` is what the new rules would make due at this moment. It is an upper bound: content the organization must keep counts too, although it stays. Without a shortening there is no token.

```json
PUT /v1/admin/retention/policies/tenant
{"rules": {"trashDays": 7, "versionKeepLast": 10}, "confirmationToken": "…"}
```

The answer is the scope, with the change as `pending` until `effectiveAt` (`retention.shorten_delay_hours` later). The token confirms this change only: one use, the same person, the same scope and rules, until any policy of the organization changes or `expiresAt`. Without a valid one the answer is **409** `confirmation_invalid` and nothing changes. A change made at the same time by somebody else is **409** `conflict`.

## Legal holds

Every route needs the scope `rustdrive:admin` and the permission `drive.admin.legal_hold`. The admin role does not imply it: only a token whose `org_permissions` name it passes ([authz](../authz.md#separating-legal-holds-from-administration)). `GET /v1/me` lists it when the caller has it.

| Request | Use |
| --- | --- |
| `GET /v1/admin/legal-holds?state=` | Holds, newest first, in pages. `state` is `active` (default) or `all` |
| `POST /v1/admin/legal-holds` | Place a hold: **201** |
| `GET /v1/admin/legal-holds/{holdId}` | One hold, active or lifted |
| `GET /v1/admin/legal-holds/{holdId}/targets` | What it is on, oldest first, in pages |
| `POST /v1/admin/legal-holds/{holdId}/targets` | Put it on more |
| `POST /v1/admin/legal-holds/{holdId}/release` | Lift it |

```json
POST /v1/admin/legal-holds
{
  "name": "Case 2026-114",
  "reason": "Litigation, letter of 2026-12-10",
  "targets": [
    {"nodeId": "0193…"},
    {"driveId": "0192…"},
    {"user": "user-7"}
  ]
}

201
{
  "hold": {
    "id": "0194…", "name": "Case 2026-114", "reason": "Litigation, letter of 2026-12-10",
    "placedBy": "user-1", "placedAt": "2026-12-16T12:00:00Z", "release": null,
    "targets": 3, "derivedTargets": 0
  },
  "added": [
    {"kind": "folder", "nodeId": "0193…"},
    {"kind": "drive", "nodeId": "0190…"},
    {"kind": "user", "user": "user-7"}
  ],
  "partlyDeleted": []
}
```

- A target in a request has exactly one of `nodeId` (a file or folder, live or in the trash), `driveId` or `user`. A hold takes 1 to 1000. An unknown file, folder or drive is **404**, a user who never signed in to the organization **422** `invalid_subject`, a shortcut **400**; nothing is placed then.
- Answers name targets by kind and ID, never by name. A drive is named by its root folder, which can be sent back as `nodeId`.
- The targets are covered when the request answers. `partlyDeleted` lists those whose permanent deletion had already started: part of their content is gone and the rest is kept.
- `derivedTargets` counts what moves out of a held folder added. In the list of targets these have `derived: true`; they do not count toward the 1000.

Lifting needs a reason and the hold's name as it is:

```json
POST /v1/admin/legal-holds/{holdId}/release
{"reason": "Settled", "confirmName": "Case 2026-114"}
```

A wrong name is **400**. A hold that is lifted already is **409** `conflict`, as is adding targets to one: place a new one instead.

## What other callers see

Nothing. A hold shows in no file, listing, search, change feed, event stream or webhook, and the kinds `legal_hold.*` and `retention.*` cannot be asked for in either. In the audit log a caller without `drive.admin.legal_hold` gets the entries about holds as `restricted` ([audit](../audit.md#api)).

A deletion that would lose kept content is refused whole, and the refusal names neither the hold nor its reason:

```json
DELETE /v1/files/{fileId}

409
{"type": "about:blank", "title": "Conflict", "status": 409, "code": "retained",
 "detail": "this content is kept by your organization's retention rules"}
```

| Request | With kept content |
| --- | --- |
| `DELETE /v1/files/{fileId}` | **409** `retained`; nothing in the folder is deleted |
| `DELETE /v1/files/{fileId}/versions/{versionId}` | **409** `retained` |
| `POST /v1/admin/keys/shred` | **409** `retained` |
| `DELETE /v1/trash?driveId=` | **200** `{"deleted": 8, "kept": 2}`: the rest is deleted |
| `POST /v1/files/{fileId}/trash`, moves, edits, uploads | Work as always |

Up to the release before this one, `DELETE /v1/trash` answered **204** without a body.
