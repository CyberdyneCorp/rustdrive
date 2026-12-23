# Web app static server

`deploy/web/Caddyfile` serves the built web app (`web/build`) from the app domain with a strict Content-Security-Policy. It is the only place the CSP is defined. The image is `caddy:2.11.9-alpine@sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0`.

## What it serves

| Path | Response |
| --- | --- |
| `/config.json` | Runtime config for the app (`issuer`, `clientId`, `apiBaseUrl`), rendered from the environment, `Cache-Control: no-store` |
| `/_app/*` | Build output; `/_app/immutable/*` is cached for a year. A missing file is a 404 |
| anything else | The file if it exists, otherwise `index.html` (client-side routing), `Cache-Control: no-cache` |

Every response carries:

```text
Content-Security-Policy: default-src 'none'; script-src 'self' 'sha256-<bootstrap>'; style-src 'self';
  img-src 'self' data: blob: https://lh3.googleusercontent.com; media-src blob:; worker-src 'self'; font-src 'self'; connect-src 'self' <api>/ <issuer>/; manifest-src 'self';
  base-uri 'none'; form-action 'none'; frame-ancestors 'none'; object-src 'none'
X-Content-Type-Options: nosniff, X-Frame-Options: DENY, Referrer-Policy: no-referrer,
Cross-Origin-Opener-Policy: same-origin, Cross-Origin-Resource-Policy: same-origin, Permissions-Policy
```

- No `'unsafe-inline'` and no `'unsafe-eval'`. SvelteKit starts the app with one inline script; `npm run build` writes its hash to `build/csp-script-src.txt` (`web/scripts/csp-hashes.ts`), and Caddy reads that file into `script-src`. Any other inline script, including one injected into the page, is blocked. The hash file itself is not served.
- `connect-src` allows only the app origin, the Rustdrive API and Pyloros.
- `img-src` allows one outside host, `lh3.googleusercontent.com`: the picture of a user who signed in with Google, from the ID token's `picture` claim. It is loaded without a referrer. A picture from any other host is ignored, and the user's initials are shown.
- User content (file names, user names) is always rendered as text: the web lint forbids `{@html}`. The one exception is the Markdown preview, whose HTML comes from a renderer with raw HTML disabled (`web/src/lib/models/preview/markdown.ts`).
- File previews (`/drives/<drive>/files/<file>`) download the content with the bearer token and show images, audio and video through `blob:` object URLs, hence `blob:` in `img-src` and `media-src`. PDFs are parsed by pdf.js in a module worker served from this origin (`worker-src 'self'`), with WebAssembly and XFA off, so `script-src` needs neither `'wasm-unsafe-eval'` nor `'unsafe-eval'`. HTML and SVG files are never previewed.

## Environment

| Variable | Example (dev) | Used for |
| --- | --- | --- |
| `RUSTDRIVE_IDENTITY__ISSUER` | `http://127.0.0.1:28000` | `config.json` and `connect-src`. An origin, without a path |
| `RUSTDRIVE_PYLOROS_WEB_CLIENT_ID` | from `deploy/.env.local` | `config.json`: the `rustdrive-web` public client registered by `deploy/pyloros/setup.sh` |
| `RUSTDRIVE_API_URL` | `http://127.0.0.1:8080` | `config.json` and `connect-src`. An origin, without a path |
| `RUSTDRIVE_WEB_PORT` | `8080` (default) | Listen port inside the container |
| `RUSTDRIVE_S3_PUBLIC_URL` | unset | `config.json`: the S3 endpoint URL Settings → Access keys shows with a new S3 key. Unset, empty or not an `http(s)` URL, the screen tells the user to ask an administrator |
| `RUSTDRIVE_DAV_PUBLIC_URL` | unset | `config.json`: the WebDAV mount URL (for example `https://dav.drive.example/dav/`) shown with a new app password. Unset or empty, as above |

The same variables feed `/config.json` under `npm run dev` (see `web/vite.config.ts`), so one env file works for both.

## Run it

With the development stack, use the compose profile `web`, which serves on `http://127.0.0.1:28080` (see [deploy/README.md](../README.md#web-app)). To run the container by hand:

```sh
(cd web && npm ci && npm run build)
set -a; . deploy/.env.local; set +a
docker run --rm -p 127.0.0.1:5173:8080 \
  -e RUSTDRIVE_IDENTITY__ISSUER -e RUSTDRIVE_PYLOROS_WEB_CLIENT_ID \
  -e RUSTDRIVE_API_URL=http://127.0.0.1:8080 \
  -v "$PWD/web/build:/srv:ro" -v "$PWD/deploy/web/Caddyfile:/etc/caddy/Caddyfile:ro" \
  caddy:2.11.9-alpine@sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0
```

`setup.sh` registers the callback (`/auth/callback`) and the post-logout page (`/signed-out`) for ports 5173 and 28080. To serve on another port, register it too: `setup.sh --web-redirect-uri http://127.0.0.1:5173/auth/callback --web-redirect-uri http://127.0.0.1:28080/auth/callback --web-redirect-uri http://127.0.0.1:<port>/auth/callback`.

Pyloros must allow the app origin for CORS, because the browser calls its discovery, token and revocation endpoints directly. The dev stack allows both origins above (the second follows `RUSTDRIVE_WEB_HOST_PORT`); add another with `RUSTDRIVE_PYLOROS_CORS_ORIGINS` (Pyloros' `CORS_ALLOWED_ORIGINS`: comma-separated or a JSON array, never `*`).

## Tests

`web/playwright.config.ts` runs this Caddyfile in Docker against a fresh build, a fake Pyloros and a fake API. The specs check that the CSP header is strict, that an injected inline script is blocked, that a name containing a script tag renders as text, that no token reaches web storage, that an upload interrupted by a reload resumes, that the public share-link and file-request pages render under the CSP without a sign-in or a bearer token, and that file previews work under it: a PDF drawn by pdf.js from its worker, an image from a `blob:` URL, Markdown whose script neither runs nor becomes an element, and no preview of HTML. Run them with `cd web && npm run build && npm run test:e2e`. Without Docker, `E2E_APP_SERVER=preview npm run test:e2e` serves the build with `vite preview` instead; it sends no CSP, so the CSP specs and the CSP checks of the public-page and preview specs skip.

`web/playwright.stack.config.ts` runs the drive flows against the compose stack with this Caddyfile (`web` profile) and a real Pyloros; see [web/README.md](../../web/README.md#tests-against-the-compose-stack).
