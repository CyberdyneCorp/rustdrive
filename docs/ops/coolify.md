# Deploying on Coolify

Two Coolify applications on one server: **Pyloros** (sign-in and permissions), then **Rustdrive** (`deploy/compose.coolify.yaml`: the server, the web app, PostgreSQL, RustFS and ClamAV). This suits a trial or a small team. For several nodes or a managed KMS, use the [Helm chart](helm.md).

Do the steps in order: Rustdrive needs client IDs that only exist once Pyloros runs.

## 1. Choose the domains

| Host (example) | Serves | Coolify application, service and port |
| --- | --- | --- |
| `api.pyloros.example.com` | Pyloros API, the token issuer | Pyloros, `app`, 8000 |
| `console.pyloros.example.com` | Pyloros login page and console | Pyloros, `console`, 3001 |
| `drive.example.com` | Web app | Rustdrive, `web`, 8080 |
| `api.drive.example.com` | REST API | Rustdrive, `server`, 8080 |
| `s3.drive.example.com` | S3 API | Rustdrive, `server`, 8081 |
| `dav.drive.example.com` | WebDAV (Finder, Explorer) | Rustdrive, `server`, 8082 |

Create a DNS A record for each, pointing at the Coolify server.

All of them can share a parent domain with other applications, a CyberdyneAuth included. CyberdyneAuth names its cookies `access_token`, `refresh_token` and `csrf`, and its `COOKIE_DOMAIN` may cover the Pyloros hosts, so Pyloros needs names of its own. Its Coolify compose file sets them (`pyloros_access`, `pyloros_refresh`, `pyloros_csrf`).

> **Use Pyloros 0.3.0 or later.** Version 0.1.0 ignores those names: a browser signed in to both services then gets 401 or 403 from Pyloros. Version 0.2.0 has no page for entering a device code, which `rustdrive login` needs.

The Pyloros API host is the token issuer. Changing it later means registering every client again.

## 2. Deploy Pyloros

Follow `docs/deploy-coolify.md` in the Pyloros repository. For Rustdrive, check these as well:

1. `COOKIE_DOMAIN` is the closest parent of the two Pyloros hosts, for example `.pyloros.example.com`, so its cookies reach no other application.
2. `OAUTH_DEVICE_GRANT_ENABLED=true`, which `rustdrive login` and the TUI need. The page where the user enters the code is built in since 0.3.0. The web app, S3 and WebDAV don't use it.
3. SMTP works. The first administrator is confirmed by email.

Then register and verify the first administrator as that guide shows. Check:

```sh
curl -fsS https://api.pyloros.example.com/api/v1/health/ready
curl -fsS https://api.pyloros.example.com/.well-known/openid-configuration | grep -o '"issuer":"[^"]*"'
```

## 3. Register Rustdrive in Pyloros

On your machine, from a Rustdrive checkout. It needs Python 3.9 or later and the `cyberauth` CLI (`cargo install --path <pyloros checkout>/cli --locked`).

```sh
umask 077
export PYLOROS_ADMIN_EMAIL=admin@example.com
export PYLOROS_ADMIN_PASSWORD_FILE=$HOME/.pyloros-admin-password   # the password, on one line

deploy/pyloros/setup.sh \
  --env-file "$HOME/rustdrive-coolify.env" \
  --pyloros-url https://api.pyloros.example.com \
  --public-url https://api.drive.example.com \
  --web-redirect-uri https://drive.example.com/auth/callback
```

It creates the clients, roles, permissions and the permission model, and writes the client IDs and the service secret to `rustdrive-coolify.env`. Keep that file: it has the only copy of the secret. A second run prints `setup: no changes`.

Next, let the web app call Pyloros from the browser, and create the first organization. In Rustdrive an organization is a tenant, and a user without one cannot use it.

```sh
export CYBERAUTH_BASE_URL=https://api.pyloros.example.com
cyberauth auth login --email "$PYLOROS_ADMIN_EMAIL"
cyberauth origins create https://drive.example.com

cyberauth orgs create --name "Example" --short-name example      # prints the organization ID
cyberauth users list --search "$PYLOROS_ADMIN_EMAIL"             # prints your user ID
cyberauth users orgs add USER_ID --org ORG_ID
cyberauth users orgs set-primary USER_ID --org ORG_ID
cyberauth users roles grant USER_ID --org ORG_ID --role admin \
  --client "$(sed -n 's/^RUSTDRIVE_PYLOROS_SERVICE_CLIENT_ID=//p' "$HOME/rustdrive-coolify.env")"
```

Repeat the last three commands for each person, with the role `admin`, `member` or `guest`. Turn on MFA with an authenticator app for the administrator: `setup.sh` then asks for the code (or reads `PYLOROS_ADMIN_OTP` when there is no terminal).

## 4. Publish the images

A release build of the server needs several GB of memory, so GitHub builds the images and Coolify pulls them:

```sh
gh workflow run images.yml --ref main
```

The run's summary prints `RUSTDRIVE_IMAGE` and `RUSTDRIVE_WEB_IMAGE` for step 5. The images are `linux/amd64`. New GHCR packages are private: run `docker login ghcr.io` on the server with a `read:packages` token, as for Pyloros.

## 5. Create the Rustdrive application

In Coolify: **New resource → Docker Compose**, this repository, branch `main`, compose location `/deploy/compose.coolify.yaml`. Turn automatic deployment off.

**Domains.** The port tells Coolify's proxy where to connect; it is not part of the public URL. Give the other services none.

| Service | Domains |
| --- | --- |
| `web` | `https://drive.example.com:8080` |
| `server` | `https://api.drive.example.com:8080,https://s3.drive.example.com:8081,https://dav.drive.example.com:8082` |

**Variables**

| Variable | Value |
| --- | --- |
| `RUSTDRIVE_IMAGE`, `RUSTDRIVE_WEB_IMAGE` | From step 4 |
| `PYLOROS_ORIGIN` | `https://api.pyloros.example.com`, exactly as Pyloros' issuer |
| `WEB_ORIGIN` | `https://drive.example.com` |
| `API_ORIGIN` | `https://api.drive.example.com` |
| `S3_ORIGIN` | `https://s3.drive.example.com` |
| `DAV_URL` | `https://dav.drive.example.com/dav/` |
| `PYLOROS_SERVICE_CLIENT_ID` | `RUSTDRIVE_PYLOROS_SERVICE_CLIENT_ID` in `rustdrive-coolify.env` |
| `PYLOROS_SERVICE_CLIENT_SECRET` | `RUSTDRIVE_PYLOROS_SERVICE_CLIENT_SECRET` there |
| `PYLOROS_WEB_CLIENT_ID` | `RUSTDRIVE_PYLOROS_WEB_CLIENT_ID` there |
| `PYLOROS_CLI_CLIENT_ID` | `RUSTDRIVE_PYLOROS_CLI_CLIENT_ID` there |
| `DB_OWNER_PASSWORD`, `DB_APP_PASSWORD`, `DB_AUDIT_PASSWORD`, `BLOB_SECRET_KEY` | `openssl rand -hex 24`, a new one for each |
| `API_SIGNING_KEY` | `openssl rand -hex 32` |
| `RUSTDRIVE_MASTER_KEY` | `openssl rand -hex 32` |

Origins have no port and no trailing slash. Use hex for the passwords, because they are also part of connection URLs.

> **Keep a copy of `RUSTDRIVE_MASTER_KEY` outside Coolify.** It encrypts every file. If it is lost, no backup can be read. Never change it: the deployment stops if it differs from the key in use.

Deploy. `migrate`, `db-roles`, `bucket` and `master-key` run once and exit with status 0; that is expected. ClamAV downloads its signatures on the first start, which takes a few minutes.

## 6. Check it

```sh
curl -fsS https://api.drive.example.com/readyz     # {"status":"ready",...}
curl -fsS https://drive.example.com/config.json
curl -s -o /dev/null -w '%{http_code}\n' -X OPTIONS https://dav.drive.example.com/dav/   # 401
```

The warning "the catalog has no installation ID yet" in the `server` log is harmless with a single database.

`/readyz` names whatever is failing; the reason is in the `server` log. Then:

1. Open `https://drive.example.com`, sign in and upload a file. Download it again.
2. Share it with a second user, and open it as that user.
3. In Settings → Access keys, create an app password. In Finder, press ⌘K and connect to `https://dav.drive.example.com/dav/` ([WebDAV](../webdav.md)).
4. Run `rustdrive login --server https://api.drive.example.com`.

| Symptom | Cause |
| --- | --- |
| `readyz` fails `identity_provider` | `PYLOROS_ORIGIN` is not exactly the issuer, or the server cannot reach that host |
| Pyloros says "no login URL is configured" | `OIDC_LOGIN_URL` is unset in Pyloros |
| Sign-in returns to the app, then fails with a CORS error | The `cyberauth origins create` command was skipped |
| Pyloros answers 401 or 403 in one browser only | The cookie clash of step 1: check the Pyloros version and its cookie names |
| `rustdrive login` shows a link that answers 503 | Pyloros is older than 0.3.0 and has no device page |
| Signed in, but no drives | The user has no primary organization or no role |
| Every file request answers 503 | The service client's ID or secret is wrong |
| WebDAV answers 403 | The request did not come through the proxy over HTTPS |
| A large S3 or WebDAV upload stops after 60 s | The proxy's read timeout, below |

### Large uploads

Coolify's Traefik may close a request whose body takes longer than 60 s to arrive. The web app and the CLI upload large files in parts and are normally not affected, but a big file sent by Finder or in one S3 `PUT` can be. To allow longer uploads, add this to the proxy's command (Server → Proxy) and restart the proxy:

```yaml
- '--entrypoints.https.transport.respondingTimeouts.readTimeout=3600s'
```

This applies to every application on the server, and restarting the proxy interrupts them all for a moment.

## 7. Free the space of deleted files

By default Rustdrive only reports what it could delete: files removed from the trash stay on the disk. After a few days, compare the `blob.gc pass` lines in the `server` log with what was deleted ([blob GC](gc.md)), then set `GC_MODE=enforce` and deploy. Space is freed 7 days after a file's last version is gone.

## 8. Storage limits (optional)

Usage is always counted, but nothing is limited until a plan exists ([quotas](../quotas.md)). To add plans, put their sizes in the `server` service's environment in `deploy/compose.coolify.yaml` and deploy:

```yaml
RUSTDRIVE_QUOTAS__PLANS__FREE__STORAGE_BYTES: "10737418240"     # 10 GiB; the default plan
RUSTDRIVE_QUOTAS__PLANS__TEAM__STORAGE_BYTES: "1099511627776"   # 1 TiB
```

Then give an organization its plan, on the Coolify server:

```sh
docker exec SERVER_CONTAINER rustdrive admin quota plan --tenant ORG_ID --plan team
```

The first plan you configure limits every organization: one without a plan of its own gets `free`.

## 9. Thumbnails and memory

Thumbnails are on by default. The `server` container makes them in its worker, in a sandbox ([thumbnails](../thumbnails.md)), the first time somebody opens a folder of photos; nothing happens at upload. At most two decodes run at once, and one needs at most 256 MiB.

Measured with this file unchanged, the image built with the decoder (`linux/arm64`), on an Apple M2 Max laptop (Docker Desktop, 12 CPUs and 7.7 GiB for its VM), 19 December 2026:

| Service | Memory |
| --- | --- |
| `server`, idle, thumbnails on | 110 to 135 MiB just after a start, 45 to 55 MiB once settled |
| `server`, idle, thumbnails off | 15 to 30 MiB just after a start |
| `server`, 50 photos of 12 MP (2.2 MB JPEGs) opened at once | peak 86 MiB; all 50 thumbnails ready 6.1 s after the first request |
| `db` | 120 MiB |
| `rustfs` | 30 MiB |
| `web` | 15 to 35 MiB |
| `clamav` | 0.6 to 1 GiB |

With the same laptop busy compiling, the 50 photos took 33 s and the `server` peaked at 312 MiB, right after their uploads. Pyloros, its own application, used under 20 MiB and its PostgreSQL about 50 MiB. Allow the design's worst case anyway: two decodes of 256 MiB each, for some seconds.

To use less, put one of these in the `server` service's environment in `deploy/compose.coolify.yaml` and deploy:

```yaml
RUSTDRIVE_JOBS__KINDS__THUMBNAIL__MAX_RUNNING: "1"   # one decode at a time: at most 256 MiB more
RUSTDRIVE_THUMBNAILS__ENABLED: "false"               # none offered, made or served
```

Turning them off keeps the stored ones. To delete them too, on the Coolify server:

```sh
docker exec SERVER_CONTAINER rustdrive admin thumbnails purge
```

## 10. AI insights (optional)

[AI insights](../ai.md) are off by default. Off, this file needs no new variable, and the `server` opens no port and no connection for them, offers nothing and queues no job. Only the once-a-minute cleanup `ai.sweep` runs, a few short queries in the database, because insights withdrawn earlier are deleted with the feature off too.

To turn them on you need a **gateway**: a server with an OpenAI-compatible API in front of the models. It is not part of this application. People's files are sent to it unencrypted by Rustdrive, so read [what is sent](../ai.md#what-is-sent) first. Then put this in the `server` service's environment in `deploy/compose.coolify.yaml`:

```yaml
RUSTDRIVE_AI__ENABLED: "true"
RUSTDRIVE_AI__BASE_URL: https://llm.example.com/v1
RUSTDRIVE_AI__API_KEY: ${AI_API_KEY:?required}
RUSTDRIVE_AI__PROVIDER_ID: example
RUSTDRIVE_AI__PROVIDER_NOTICE: "Run by Example Org in Frankfurt. Prompts and answers are neither stored nor logged."
RUSTDRIVE_AI__MODELS__CHAT: MODEL_FOR_TEXTS
RUSTDRIVE_AI__MODELS__VISION: MODEL_FOR_PICTURES
RUSTDRIVE_AI__MODELS__OCR: MODEL_FOR_TEXT_IN_PICTURES
```

Set `AI_API_KEY` as a Coolify variable, never in the file, and deploy. The notice is what administrators consent to, so write what is true of your gateway; changing it, or the provider ID, ends every consent.

Then test the connection with a built-in sample, never a file, on the Coolify server:

```sh
docker exec SERVER_CONTAINER rustdrive admin ai check
```

Nothing is sent for an organization until one of its administrators consents in **Admin → AI**, and then only the files people ask about.

**Network.** Only the `server` container talks to the gateway, outbound, to the host and port of `RUSTDRIVE_AI__BASE_URL`; it needs DNS and a firewall that lets it out. Nothing connects back, and browsers never reach the gateway, so publish no port and add no domain for it here. Redirects are not followed. Use HTTPS. For a gateway that only has HTTP on a private network the server can reach, add `RUSTDRIVE_AI__ALLOW_HTTP: "true"`: files then travel unencrypted, and Admin → AI warns about it.

**Worker slots.** One file is described at a time. It holds one of the worker's 4 slots while it waits for the model, so 3 stay for virus scans, thumbnails and the rest. To describe two at once, give the worker as many slots more:

```yaml
RUSTDRIVE_JOBS__CONCURRENCY: "5"
RUSTDRIVE_JOBS__KINDS: '{"ai.process"={max_running=2}}'
```

The second line has this form because the kind's name has a dot; `RUSTDRIVE_JOBS__KINDS__THUMBNAIL__MAX_RUNNING` still works next to it.

**To stop,** remove the lines or set `RUSTDRIVE_AI__ENABLED: "false"`, and deploy. Stored insights are hidden, not deleted. To delete them too, use `rustdrive admin ai purge` ([operator commands](../ai.md#operator-commands)).

Tried on 22 December 2026 with this file, both images built for `linux/arm64` and a fake gateway in a container next to the `server`: a text and a picture were described, and the `server` used 121 MiB just afterwards, against 107 MiB a few minutes after a start with the feature off. The models' own memory is the gateway's.

## Backups

Coolify does not back up databases inside a compose application. Back up all three together, on a schedule, and test a restore:

- **Database:** `docker exec DB_CONTAINER pg_dump -U rustdrive -Fc rustdrive > rustdrive.dump`
- **Files:** the `blobs` volume. Copy it after the database dump, so that every file the dump names is in the copy.
- **Master key:** your copy of `RUSTDRIVE_MASTER_KEY`.

Back up Pyloros as its guide says. Without its database, users and permissions are gone.

## Upgrading

Publish new images (step 4), back up, set the two image variables and deploy. `migrate` runs before the new server starts. Expect a short interruption. Migrations only go forward, so going back to an older image can need the backup ([upgrades](upgrades.md)).

## Limits of this setup

- **One node, one disk.** RustFS has a single drive and no redundancy. If the disk fails, only the backup is left.
- **The master key is on the server.** It is a file in a volume and a Coolify variable, so anyone with root or Coolify access can decrypt every file. [Operations](../operations.md#kms) advises against this backend in production. Before storing sensitive data, use `vault-transit`. Decide early: there is no command to move existing files from one to the other.
- **Not included:** the MCP endpoint, upload hooks, published sites and IPFS.
