# IPFS storage

Rustdrive can pin a file's stored **ciphertext** on IPFS, so the encrypted bytes stay
retrievable by content address (CID) from outside the installation. A pin never carries
plaintext: what reaches IPFS is the exact object in the blob store, encrypted under the file's
DEK and the tenant KEK. Only the `site.publish` path releases plaintext (see the sites
documentation); pins and archives do not.

This page covers the operator setup, the pin lifecycle, the REST routes, remote pinning
services and what an IPFS copy means for privacy. The settings are listed in
[`docs/operations.md`](../operations.md) (`ipfs.*`).

## Setting up a node

`ipfs.mode` picks how workers reach IPFS:

| Mode | Use | Settings |
| --- | --- | --- |
| `off` (default) | No IPFS. The pin routes answer 503 `unavailable` after the usual 401/403/404 answers. | none |
| `sidecar` | One worker with its own Kubo node. | `ipfs.rpc_url` (`http://kubo:5001`) |
| `cluster` | Several workers. Adds and pins go through IPFS Cluster, which replicates the pin set; IPNS (sites) goes through a Kubo peer. | `ipfs.cluster_url`, `ipfs.cluster_token` or `ipfs.cluster_token_file`, `ipfs.rpc_url` |

Kubo's RPC is admin-level: keep it and the Cluster REST API on a private network. Rustdrive
reaches them outside the egress guard, like RustFS, Postgres and Vault (they are operator
infrastructure whose URLs come only from configuration, never from tenants), with its own HTTP
client that ignores proxy variables, follows no redirects and gives up after
`ipfs.timeout_seconds` (300) per call.

A worker in `sidecar` mode fails readiness while another worker was seen within the last
minute, since independent Kubo nodes do not share a pin set; use `cluster` for more than one
worker.

The development stack (`deploy/compose.yaml`) runs Kubo v0.43.2 with the `test` profile (no
public DHT, no bootstrap peers) on `127.0.0.1:25001`, and IPFS Cluster v1.1.6 with
`--profile ipfs-cluster`.

### Announcing to the public network

A production node should announce what it pins to the public DHT (Kubo's default routing):
the content is ciphertext only, and remote pinning services and other peers must be able to
fetch it. An operator who wants a private node sets Kubo's own routing (`Routing.Type = none`,
no bootstrap peers, or a private swarm key); the CIDs are then reachable only through that
node and any remote pinning service it is peered with.

## Who can pin

| Action | Needs |
| --- | --- |
| Pin, unpin | `rustdrive:write`, the `drive.storage.pin_ipfs` permission and write access to the file |
| Storage state | `rustdrive:read` and read access to the file |
| Remote pinning settings | `rustdrive:admin` and the tenant admin role |

The admin role holds `drive.storage.pin_ipfs`; members and guests do not until their
organization grants it (`org_permissions`). A file the caller cannot read is 404; a readable
one without write access or without the permission is 403. An authorization answer the graph
cannot give is 503, never a denial or an allow.

## Pin lifecycle

Pinning a file pins its **current version**. Later versions are not pinned automatically.

1. `POST /v1/files/{fileId}/ipfs/pin` records a `pinning` row for the version, enqueues an
   `ipfs.pin` job and writes `ipfs.pin_requested` (audited), in one transaction, and answers
   202 with the pin. A version that already has a live pin returns that pin; while that pin
   is still `unpinning` the request is 409 (retry once the unpin finishes). A version whose
   content was crypto-shredded is 410 `content_destroyed`.
2. The `ipfs.pin` job streams the stored ciphertext from the blob store through Rustdrive's
   own UnixFS builder, which reproduces `ipfs add --cid-version=1 --raw-leaves` (256 KiB raw
   leaves, balanced layout, 174 links per node) in constant memory, and adds the same bytes to
   the node without pinning.
3. If the node's CID differs from the local one, the pin is `failed` with reason
   `cid_mismatch`, `ipfs.pin_failed` is written and nothing is pinned. Otherwise the CID is
   recorded, the node pins it, the row becomes `pinned` and `ipfs.pinned` (audited, with the
   CID) is written.
4. With a remote pinning service configured, the CID is then submitted there (below).

A worker without IPFS, or a node that is down, retries the job with backoff up to
`jobs.max_attempts`; the row stays `pinning` meanwhile. At most four pin jobs and four unpin
jobs run at once across the cluster; `jobs.kinds."ipfs.pin".max_running` and
`jobs.kinds."ipfs.unpin".max_running` override the caps.

### Unpinning

`DELETE /v1/files/{fileId}/ipfs/pin` ends every live pin of the file, whatever version it
pins: a row whose job has not added anything yet becomes `unpinned` at once; one with a CID
becomes `unpinning` and an `ipfs.unpin` job releases it, then writes `ipfs.unpinned`
(audited). A file with nothing pinned is 409.

The node pin is per CID, while pin rows are per file version. Identical content in one tenant
is stored once (convergent encryption), so two files can name the same CID: the unpin job
releases the node pin only when no other `pinning` or `pinned` row of the tenant names the CID.
Rows being unpinned do not hold it, so unpins of one CID that run at the same time never all
keep it.

Unpinning removes Rustdrive's pin only. Other IPFS nodes that fetched the content may keep it;
Rustdrive never promises removal from the network. Crypto-shredding is the erasure answer: once
the version's DEK or the tenant KEK is destroyed, every copy of the ciphertext is unreadable.

### Purged versions

Pin rows have no foreign keys, so purging a version (trash expiry, version deletion) leaves its
live pin behind. The `ipfs.orphan_sweep` singleton runs hourly on a worker, ends up to 500 such
rows per tick the way an unpin request would, and the `ipfs.unpin` jobs release the CIDs no
other `pinning` or `pinned` row names. Orphans already `unpinning` (their job is still pending
or was dead-lettered) are picked after the others and get their job queued again, so a backlog
of them never stops newer orphans from being ended. Its events have no actor.

## Storage state

`GET /v1/files/{fileId}/storage` returns the current version, its RustFS copy (`present`,
`shredded`), the file's IPFS pins (the live ones and the newest ended one per version, newest
first, each with its CID, state, failure reason and remote state) and its Arweave archives.
`shredded` is derived at read time: a version whose blob or tenant KEK was destroyed cannot be
decrypted anywhere, so its pinned ciphertext is reported `shredded` while the pin itself stays
recorded.

The web app's storage panel listens to the change feed for `ipfs.pin_requested`,
`ipfs.pinned`, `ipfs.pin_failed` and `ipfs.unpinned` on the file, so a pin shows its CID
without a reload. Events never carry file content.

## Remote pinning services

A tenant admin can add a [Pinning Service API](https://ipfs.github.io/pinning-services-api-spec/)
endpoint (Pinata, Filebase, a self-hosted service) so pinned CIDs are also kept elsewhere:

```http
PUT /v1/admin/ipfs/remote-pinning
{"endpoint": "https://api.pinata.cloud/psa", "token": "…", "enabled": true}
```

- The endpoint must be `https` and pass the egress guard with the tenant allowlist
  (`/v1/admin/egress-allowlist`), checked without connecting: a private, loopback,
  link-local or metadata address, an unresolvable host or a host off the allowlist is 422
  `egress_blocked`; a guard that cannot decide is 503. Every later call to the service goes
  through the same guard (pinned connections, no redirects, no proxies, bounded time and
  response size).
- The token is sealed under the tenant's active KEK and never returned; `GET` reports only
  `tokenSet`. A `PUT` without `token` keeps the stored one (required the first time), but
  only when the endpoint keeps the stored one's origin (scheme, host and port, compared as
  written): changing the host or port without a new token is 400, so the token is never sent
  to a host it was not given for.
- Each change writes the hidden, audited `tenant.remote_pinning_updated` with `endpointHost`,
  `enabled` and `tokenChanged`, never the token.

After a local pin completes, the `ipfs.pin` job submits the CID (named by the pin's ID, never
the file name) and records the service's status as the pin's `remoteState`: `queued`,
`pinning`, `pinned` or `failed`. While the service is still working, follow-up polls run once a
minute for up to an hour. A failing or refusing service never fails the local pin; the remote
state says `failed`. Unpinning asks the service to remove its pin too, best effort.

## Privacy

- IPFS content is public to anyone who has the CID and can reach a node holding it. Rustdrive
  pins only ciphertext; without the tenant's keys it reveals the object's size and nothing of
  its content.
- Convergent encryption makes identical files in one tenant one blob, so one CID: someone who
  sees two CIDs can tell that two files of a tenant are identical, as inside RustFS. Files in
  confidential folders use random DEKs and share nothing.
- A shredded version stays on IPFS as unreadable ciphertext until every node holding it drops
  it.

## Checking CIDs against Kubo

The builder's CIDs for 0 B to 100 MiB fixtures (one chunk, one full node of 174 chunks, two
tree levels) are recorded in its unit tests from the pinned Kubo CLI (v0.43.2).
`.github/workflows/decentral.yml` downloads that CLI (checked by SHA-256) into `.compat/` and
re-checks them (`ipfs_kubo_unixfs_matches_the_cli`); the 100 MiB fixture is generated at test
time, never committed. Every pin is checked against the node anyway: a node built with other
add defaults gives `cid_mismatch` instead of a wrong record.
