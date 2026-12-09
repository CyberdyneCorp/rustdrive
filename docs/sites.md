# Published sites

A folder can be published as a static website (phase 6, spec `site-publishing`, decisions C15 to C19 of `openspec/changes/archive/2026-12-09-phase-6-decentralized-publishing/streams.md`). Publishing is the one way plaintext leaves Rustdrive: everything else Rustdrive stores, pins or archives is ciphertext.

> **Publishing makes the folder's files public.** Anyone with the URL can read every file of the snapshot, search engines may index it, and visitors may keep copies. Publish only what you would hand to a stranger. **A site published to Arweave is permanent**: its plaintext stays on the network forever and cannot be unpublished, erased or crypto-shredded. Unpublishing an Arweave site removes only Rustdrive's record of it. An IPFS site stops being announced by Rustdrive when unpublished, but any peer that fetched it may keep serving it.

The code:

- `crates/application/src/usecases/sites/`: the preview and confirmed publish, unpublish and the snapshot (`publish.rs`, `unpublish.rs`, `snapshot.rs`), the IPFS and Arweave builds (`build.rs`, `ipns.rs`), and the lookups of the `sites` role (`serve.rs`).
- `crates/interfaces/sites/`: the `sites` role's router (host to slug, the security headers, ranges, the startup check). It never depends on the REST API crate: sites share no cookies, routes or middleware with the app.
- `crates/bin/rustdrive/src/sites.rs`: `rustdrive serve --role sites`.

## Publishing

`POST /v1/folders/{folderId}/site` without a confirmation token answers a preview: the target, the URL, the number of files and bytes, the files skipped (trashed, quarantined or infected files and shortcuts are never published), a public notice, and for Arweave the permanence notice and the cost. Calling it again with the preview's token publishes. The caller needs the `rustdrive:write` scope, the `drive.site.publish` permission (held by the admin role by default; organizations grant it to members through their permissions) and manage access to the folder. The token is single-use, expires after `publishing.confirmation_ttl_seconds` and is bound to the caller, the folder and the previewed parameters, so a folder that changed between preview and confirmation is refused with 409 `confirmation_invalid`.

A publish takes a **snapshot**: the folder's live files at confirmation time, each pinned to its version. Later edits do not change the site; publishing again takes a new snapshot. `GET /v1/folders/{folderId}/site` shows the site and `DELETE` unpublishes it. Every publish, republish and unpublish writes an audit entry and a `site.published`/`site.unpublished` event.

| Target | Where | Unpublish |
|---|---|---|
| `rustdrive` | The `sites` role at `https://<slug>.<sites.domain>` | Stops serving within `sites.cache_seconds` (60 s at most) on every node |
| `ipfs` | A UnixFS directory pinned on the installation's IPFS node behind a per-site IPNS name; a custom domain gets a DNSLink record | The IPNS name points at an empty directory and the pin is removed; the old record may resolve until it expires (`ipfs.ipns_lifetime_hours`) |
| `arweave` | Plaintext data items and a path manifest, paid from the tenant's credits | **Impossible**: the content stays on Arweave permanently |

## The `sites` role

`rustdrive serve --role sites` listens on `sites.listen` (default `0.0.0.0:8090`) and serves the `rustdrive`-target sites. It needs `database.*`, `blob.*` and `kms.*` (files are decrypted on the fly) but no identity or authorization settings; it serves only snapshots, which were authorized when they were published. Configuration is in [operations.md](operations.md#sites).

- **Host to site.** A request for `<slug>.<sites.domain>` (one label under the domain, any port) is served from the slug's published site; any other host is 404, and `sites.domain` itself answers a fixed page. Sites of the `ipfs` and `arweave` targets, and sites being built, failed or unpublished, are 404 here.
- **Paths.** A path is percent-decoded once and normalised; `..`, encoded separators (`%2F`, `%5C`), backslashes and control characters are 404, so no request leaves the snapshot. A directory serves its `index.html`; asked for without its trailing slash it redirects (308) to it, so the index's relative links work. A directory without an index is 404 unless the site enables listings. A listing reads at most 10,000 files under the directory (by path); a larger directory's listing says that it is incomplete. With the SPA fallback on, a path that is neither a file nor a directory serves the root `index.html` with 200. `/healthz` and `/readyz` are the role's health routes on every host, so a site file at either path is not reachable.
- **Files.** Each file is decrypted and streamed through the download path's segment reader (RustFS holds only ciphertext, so there are no presigned URLs). A file whose content was crypto-shredded answers 410. `Content-Type` is the version's media type. `ETag` is the snapshot ID and a hash of the path, `Cache-Control: public, max-age=60`. `If-None-Match` answers 304, and one byte range (`Range`, `If-Range` with the current strong `ETag`) answers 206, or 416 with `Content-Range: bytes */size`, as downloads do. Only `GET` and `HEAD` are served; `HEAD` reads no blob storage.
- **Headers on every response.** No `Set-Cookie`, ever; the site's `Content-Security-Policy` (`sites.default_csp`, `default-src 'self'`, when the site sets none); `X-Content-Type-Options: nosniff`; `Referrer-Policy: no-referrer`; `Cross-Origin-Resource-Policy: same-site`. Errors carry `Cache-Control: no-store`.
- **Cache.** A node caches each slug's site (and unknown slugs) for `sites.cache_seconds` (default 30, at most 60): an unpublished site or a republished snapshot is visible on every node within that delay. It holds at most 10,000 slugs; when full it drops expired entries, then unknown slugs, so requests for random slugs cannot push the served sites out. Browsers and proxies may keep a file for another 60 s (`max-age`).

### A separate registrable domain

Browsers share cookies across a registrable domain (`example.com` for both `app.example.com` and `blog.sites.example.com`). Published sites run arbitrary JavaScript written by whoever published them, so they must never share the app's registrable domain: a site could otherwise read or overwrite the app's cookies. At startup the role compares the registrable domain of `sites.domain` (public suffix list) with the hosts of `links.public_base_url`, `file_requests.public_base_url`, `identity.resource_url`, `mcp.resource_url` and every `api.cors_allowed_origins` entry, and refuses to start, naming the setting, when one matches. `sites.domain = sites.example.com` next to `links.public_base_url = https://app.example.com` is refused; `sites.domain = rustdrive-sites.example` next to `https://drive.example.com` is accepted. Development and CI use `sites.localhost` next to `http://localhost:5173`: browsers resolve every `*.localhost` name to the loopback address, and `sites.localhost` is another registrable domain than `localhost`.

The same rule applies between sites. Every site is a subdomain of `sites.domain`, so until browsers treat `sites.domain` as a public suffix, one site's scripts can set cookies for `.rustdrive-sites.example` that every other site receives (cookie tossing), and `Cross-Origin-Resource-Policy: same-site` lets any site embed another site's files. Submit `sites.domain` to the private section of the [Public Suffix List](https://publicsuffix.org/) before production, as `github.io` is (step 1 below). Until the entry ships in browsers, sites must not rely on cookies for anything security-relevant.

### DNS and TLS

The documentation and the production sample use the placeholder `rustdrive-sites.example`; choosing and registering the real domain is a ROADMAP follow-up that blocks the first production deployment of the role.

1. Register a domain of its own for sites (not a subdomain of the app's domain), and submit it to the private section of the Public Suffix List so that browsers isolate the sites from each other (see above). Inclusion takes weeks; start it before the first production deployment.
2. Create a wildcard DNS record pointing at the reverse proxy in front of the role, and one for the apex:

   ```
   *.rustdrive-sites.example.  300  IN  A     203.0.113.10
   rustdrive-sites.example.    300  IN  A     203.0.113.10
   ```

3. Obtain a wildcard certificate for `*.rustdrive-sites.example` (and the apex). Wildcards need the ACME DNS-01 challenge, so the certificate tool needs API access to the DNS zone.
4. Terminate TLS at the proxy and forward every `*.rustdrive-sites.example` request to `sites.listen` with its `Host` header unchanged. The role speaks plain HTTP and sets no HSTS header; set `Strict-Transport-Security` at the proxy.
5. Set `sites.domain = "rustdrive-sites.example"` on the sites nodes, and keep `/healthz` and `/readyz` reachable from the orchestrator only.

Custom domains are accepted for the IPFS target only, through the DNSLink record the publish answer returns (`_dnslink.<domain> TXT "dnslink=/ipns/<name>"`); the `rustdrive` target serves only `<slug>.<sites.domain>`, since each custom domain would need its own certificate.
