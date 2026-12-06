# Outbound requests (egress)

Webhook deliveries and hook `http-fetch` calls are the only requests Rustdrive makes to URLs that a tenant chooses. Both go through one component, the egress guard (`crates/adapters/egress`, the adapter behind the `EgressClient` port; phase 5, decisions C5 and C6). This page lists its rules, the tenant allowlist, and how the rules are tested.

The guard prevents server-side request forgery (SSRF). A tenant must not be able to use the server to reach an address the tenant itself cannot reach: the cluster network, the host's loopback interface, or a cloud metadata service.

## Rules

The guard checks every request in this order. The first rule that fails stops the request before anything is sent.

| # | Rule | Refusal (`BlockClass`) |
| --- | --- | --- |
| 1 | The URL parses as a WHATWG URL of at most 8 KiB. | `url` |
| 2 | The scheme is `https`. | `scheme` |
| 3 | The URL carries no user information (`user@`, `user:password@`). | `url` |
| 4 | The host is on the tenant's allowlist (below). This check runs before any DNS lookup, so a refused host is never resolved. | `not_allowlisted` |
| 5 | The host resolves to at least one address. An IP literal is not resolved; it is checked as it is. | `unresolvable` |
| 6 | No resolved address is in a blocked range (below). One blocked address refuses the host, even if every other address is public. | `private_address` |

The URL parser normalizes the host before rules 4–6 run. It lowercases the host and converts internationalized names to punycode. It also turns other IPv4 spellings into the dotted form: `https://0x7f.1/`, `https://2130706433/` and `https://127.1/` all become `127.0.0.1`, so the range check applies to them.

A request that passes these rules is sent like this:

- **Pinned connection.** The guard resolves the host once, through its injected `Resolver`, and gives the HTTP client exactly the checked addresses (`resolve_to_addrs`). The client's own resolver refuses every name. A second DNS answer therefore cannot redirect the connection (DNS rebinding). Each request is resolved and checked again: a webhook target checked at creation, which later resolves to a private address, is refused at delivery.
- **TLS on the host name.** The connection goes to the pinned IP address, but TLS sends the host name as SNI and verifies the certificate against that name, using the platform's trusted roots.
- **No proxy.** `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and their lowercase forms are ignored.
- **No redirects.** A 3xx answer is returned to the caller as it is. Its `Location` is never requested. Webhooks count a 3xx as a failed attempt.
- **Timeout.** The whole exchange (DNS resolution, connect, TLS, request and body) must finish within `egress.timeout_seconds` (10 s by default). Otherwise it fails with `timeout`. The same budget bounds the target check run when a webhook subscription is created, so a name server that never answers cannot stall that request either. A system lookup that is abandoned this way still occupies a blocking-pool thread until the operating system's resolver gives up.
- **Size cap.** The guard reads at most `egress.max_response_bytes` of the body (1 MiB by default). A larger `Content-Length`, or more bytes than the cap, fails with `too_large`. A `HEAD` answer has no body, so its `Content-Length` is not judged.
- **One client per request.** Each request builds its own pinned HTTP client, so no connection is reused across requests or tenants. This costs a fresh TLS configuration per request; if webhook dispatch volume makes that visible, measure before adding a short-lived client cache keyed by host and pinned addresses.
- **Reserved headers.** The guard sets `Host`, `Content-Length`, `Transfer-Encoding`, `Connection`, `Upgrade` and `Proxy-Authorization` itself, so a caller's values for these are dropped. A header name or value that HTTP does not allow refuses the request as `url`.
- **No decompression.** The client is built without gzip, brotli or deflate support. The size cap therefore applies to the bytes on the wire.

Errors name only their class: `Blocked(class)`, `Timeout`, `TooLarge` or `Network` (connection, TLS or protocol failure). A resolved address is never returned to a tenant, never stored on a webhook attempt, and never included in an error message.

## Blocked ranges

| Range | What it is |
| --- | --- |
| `0.0.0.0/8` | "This network" |
| `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16` | Private networks (RFC 1918) |
| `100.64.0.0/10` | Carrier-grade NAT (RFC 6598) |
| `127.0.0.0/8` | Loopback |
| `169.254.0.0/16` | Link-local, including the cloud metadata address `169.254.169.254` |
| `192.0.0.0/24` | IETF protocol assignments |
| `192.88.99.0/24` | Deprecated 6to4 relay anycast |
| `198.18.0.0/15` | Benchmarking |
| `224.0.0.0/4` | Multicast |
| `240.0.0.0/4`, `255.255.255.255` | Reserved, broadcast |
| `::`, `::1` | Unspecified, loopback |
| `fc00::/7` | Unique local addresses, including the AWS metadata address `fd00:ec2::254` |
| `fe80::/10` | Link-local |
| `ff00::/8` | Multicast |
| `64:ff9b::/96`, `64:ff9b:1::/48` | NAT64 (RFC 6052, RFC 8215), blocked whatever IPv4 address they embed |
| `::ffff:0:0:0/96` | IPv4-translated addresses (RFC 2765) |
| `2001::/32` | Teredo (embeds an IPv4 address) |
| `2002::/16` | 6to4 (embeds an IPv4 address, e.g. `2002:a9fe:a9fe::` carries `169.254.169.254`) |
| `100::/64` | Discard-only (RFC 6666) |
| `fec0::/10` | Site-local (deprecated, still routable inside some networks) |

IPv4-mapped (`::ffff:a.b.c.d`) and IPv4-compatible (`::a.b.c.d`) IPv6 addresses are judged as the IPv4 address they carry. For example, `::ffff:127.0.0.1` and `::169.254.169.254` are refused.

`192.88.99.0/24`, `64:ff9b:1::/48`, `::ffff:0:0:0/96`, `2001::/32` and `2002::/16` are not in decision C5's list. The guard blocks them because they carry or reach IPv4 addresses through translation, as the C5 NAT64 prefix does. `100::/64` and `fec0::/10` are blocked because no public service lives there.

## Tenant allowlist

An administrator can narrow the set of public hosts the tenant reaches. The allowlist never widens it: private and internal addresses stay blocked whatever the allowlist says.

```http
GET /v1/admin/egress-allowlist
PUT /v1/admin/egress-allowlist
Content-Type: application/json

{"hosts": ["hooks.example.com", "*.example.org"]}
```

- Both calls need the `rustdrive:admin` scope and the tenant admin role. Without the scope the answer is 403 `insufficient_scope`. Without the role it is 403 `forbidden`, and the denial is recorded as `authz.denied`.
- `"hosts": null` (the default) allows every public host. `"hosts": []` allows none, so every webhook delivery and hook `http-fetch` is refused as `not_allowlisted`.
- `hosts` is required in a `PUT` body and no other field is accepted. A body without it (`{}`) or with a misspelled field (`{"host": [...]}`) is 400 and changes nothing; only an explicit `null` allows every public host.
- An entry is an exact host name (`api.example.com`) or a suffix pattern (`*.example.com`). A suffix pattern matches every subdomain of the suffix but not the suffix itself. Matching ignores case and a trailing dot.
- Entries are stored lowercase without a trailing dot, and `PUT` returns them in that form. A list of more than 200 entries, or an entry that is not a host name or `*.suffix`, is refused with 400 `invalid_request`. Examples of refused entries: a URL, a port, a CIDR range, an IPv6 literal, or `*` on its own. Nothing is stored when the list is refused.
- Each successful `PUT` writes one `tenant.egress_updated` event to the audit log. The event records the old and new lists (`hosts.old`, `hosts.new`). It never appears in the change feed.

The list is stored in `tenant_egress`, behind the `EgressSettingsRepo` port. Webhook deliveries and hook runs read it when they send, so a change applies to the next request.

## Development overrides

Two settings relax the rules for local work. Both default to `false`, and the roles log a warning at startup while either is set ([operations.md](../operations.md)):

| Setting | Effect |
| --- | --- |
| `egress.allow_private_targets` | Skips the address-range check, so a local webhook receiver or a Playwright receiver on `127.0.0.1` can be reached |
| `egress.allow_http` | Allows `http://` URLs |

The other rules still apply with these settings on, including the allowlist, pinning, no redirects, the timeout and the size cap. Never set either override in production: together they open the SSRF path this page describes.

## Tests

Every test of a refusal is named `ssrf_*`. `.github/workflows/ssrf.yml` runs `cargo test --workspace ssrf_` with both overrides explicitly set to `false`. It also fails if fewer of the egress guard's own `ssrf_*` tests ran than expected. Another crate adds tests to the suite by naming them `ssrf_*`; the workflow does not change.

The egress guard's suite (`crates/adapters/egress/src`) needs no outside service. One rebinding test dials `203.0.113.1` (TEST-NET-3, unroutable) and expects the attempt to fail:

- **Ranges.** One address inside, and the first address outside, each blocked range. IPv4-mapped, IPv4-compatible and IPv4-translated IPv6, NAT64, 6to4, Teredo, site-local, discard-only, and `fd00:ec2::254`.
- **Before DNS.** Non-HTTPS URLs, user information, malformed URLs, and hosts outside the allowlist. A counting resolver proves that no lookup happened.
- **After DNS.** A host resolving into any blocked range. One private address among public ones. IP literals checked without DNS. An unresolvable host. A name server that never answers times out at 10 s, for a request and for a target check (paused clock).
- **Rebinding.** A resolver double answers a public address first and `127.0.0.1` next. The guard resolves once and never connects to the loopback server, even with loopback exempted. Separately, a target checked as public and then rebound to loopback is refused at send time.
- **Transport.** These tests use a local TLS server with a test CA (`testdata/`). The SNI is the host name. A certificate for another name is refused, and so is a certificate from an untrusted CA. A 302 is returned and its `Location` is never requested. Answers over 1 MiB are refused, with or without `Content-Length`. A stalled server times out, and with the default settings a request fails at exactly 10 s (paused clock; under it the budget may run out during the handshake, which proves the same budget). Proxy variables are ignored: a child process runs with the proxy variables set, and the proxy sees no connection.

To reach its local server with both overrides off, the suite exempts exactly `127.0.0.1` through `EgressGuard::exempt_for_tests`. That method exists only in the crate's unit-test build, so no configuration can turn it on.
