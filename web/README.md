# Rustdrive web app

SvelteKit 2 / Svelte 5 single-page app (adapter-static), built as MVVM. See `docs/architecture.md` ("Web frontend") for the design and `deploy/web/README.md` for how it is served and the CSP.

Node: the version in `.nvmrc` (CI uses it).

## Commands

These are the commands CI runs (`.github/workflows/web.yml`):

| Command | What it does |
| --- | --- |
| `npm ci` | Install exactly what `package-lock.json` pins |
| `npm run check` | `svelte-kit sync` + `svelte-check` (types; warnings fail) |
| `npm run lint` | ESLint, including cognitive complexity ≤ 12 per function and no `{@html}` |
| `npm test` | Vitest: models, view models (fake services, no DOM) and views (Testing Library, jsdom) |
| `npm run build` | Static build into `build/`, plus `build/csp-script-src.txt` (hash of the inline bootstrap script for the CSP) |
| `npx playwright install --with-deps chromium` then `npm run test:e2e` | Playwright against `build/` served by `deploy/web/Caddyfile` (Docker), a fake Pyloros and a fake API. Run `npm run build` first. Without Docker: `E2E_APP_SERVER=preview npm run test:e2e` (`vite preview`, no CSP; the CSP specs skip) |

## Local development

```sh
set -a; . ../deploy/.env.local; set +a   # RUSTDRIVE_IDENTITY__ISSUER, RUSTDRIVE_PYLOROS_WEB_CLIENT_ID
npm run dev                             # http://127.0.0.1:5173, the redirect URI setup.sh registers
```

`vite dev` serves `/config.json` from `RUSTDRIVE_IDENTITY__ISSUER`, `RUSTDRIVE_PYLOROS_WEB_CLIENT_ID` and `RUSTDRIVE_API_URL` (default `http://127.0.0.1:8080`). The dev server sends no CSP; the Playwright suite tests the real one.

## Layout

```text
src/lib/
  models/       plain TypeScript, no Svelte: config, problem+json errors, AuthService, API fetch,
                drive/ (DriveApi, download), versions/, changes/ (ChangeFeed), upload/ (tus)
  viewmodels/   one class per screen (*.svelte.ts, runes): ShellVM, AuthCallbackVM, ErrorPresenterVM,
                drive/ (DriveListVM, DriveBrowserVM, DriveOperationsVM, DriveTrashVM), upload/, versions/
  views/        .svelte components that only render and bind; drive/DriveBrowserPage wires a screen
  testing/      fakes for tests: FakePyloros, MemoryStorage, FakeTimers
  di.ts         wires the services once per page load
src/routes/     thin pages: /, /drives/[driveId], /drives/[driveId]/folders/[folderId], /drives/[driveId]/trash
tests/e2e/      Playwright specs with a fake issuer (FakePyloros) and a fake API (drive listing, tus uploads)
```

In-memory fakes of the drive services sit next to the real ones (`FakeDriveApi`, `FakeVersionsApi`, `FakeChangesApi`, `FakeUploadService`, `FakeTusServer`), so view-model tests run without a browser or a server.

`src/lib/api/generated` holds the types generated from `openapi/rustdrive.json`; the drive models use them for every request and response body.

## Authentication

`PylorosAuthService` signs in with the authorization code flow and PKCE (oauth4webapi) as the public client `rustdrive-web`:

- It asks for `openid profile email roles offline_access rustdrive:read rustdrive:write rustdrive:share`, the same scopes as `deploy/pyloros/login.py`, whose tokens are the ones checked to carry the `org_roles` claim the API reads. The web scope set has not yet been checked separately against a live Pyloros.
- Tokens live only in memory. The only thing stored in the browser is the pending sign-in (state, nonce, PKCE verifier and return route) in `sessionStorage`, removed when the callback reads it.
- A reload loses the tokens; the shell then signs in again, which Pyloros answers without a prompt while its own session lasts.
- The access token is refreshed 30 s before it expires, or after the API answered 401. Refresh tokens rotate, so only one refresh runs at a time. A rejected refresh ends the session and the screen offers to sign in again; a network failure keeps the session.
- Sign-out forgets the tokens, revokes the refresh token and goes to Pyloros' end-session endpoint, which returns to `/signed-out`.
- The shell guards every route except `/auth/callback` and `/signed-out`, and only returns to paths on the app origin.

## Errors

API calls go through `createApiFetch`, which turns non-2xx responses into `ApiError` (RFC 9457 problem details plus `Retry-After`). Screens run their commands through `ErrorPresenterVM`: it shows only the problem `title`, keeps the screen's previous state, and offers a retry for network failures, 408, 429 and 5xx, enabled once the `Retry-After` delay has passed. A 401 that remains after the forced token refresh asks the user to sign in again.

`createApiFetch` only accepts paths that start with a single `/` and stay on the API origin, so the bearer token never leaves it. Its retry after a 401 re-sends the request, so a `ReadableStream` body is not retried; pass a `Blob`, `ArrayBuffer` or string to get the retry.

## Drive browser

- **Navigation.** `/` lists the user's drives; `/drives/[driveId]` and `/drives/[driveId]/folders/[folderId]` open a folder with its breadcrumbs, the drive's folder tree, and the items as a list or grid. Sorting (name, modified, size; again to reverse) and paging are done by the API, folders first. A folder, file or drive the user cannot read shows a not-found page, because the API answers 404 for it.
- **File operations.** New folder, rename, star, download, and move, copy or trash for the selection (move and copy pick the target in a folder tree). Each item of a multi-select runs on its own: one that fails, such as a name conflict, is listed with the reason and keeps its old state while the rest go ahead. `/drives/[driveId]/trash` restores items and, for drive managers, deletes them for good or empties the trash.
- **Uploads.** Files are uploaded with tus-js-client to `/v1/uploads`, in 10 MiB chunks: the server takes only multiples of 5 MiB except the last chunk. The bearer token is added per request and only sent to the API origin; after a 401 the token is renewed once. One queue per page load runs three uploads at a time, with progress, pause, resume and cancel (cancel deletes the upload on the server). Unfinished uploads are remembered in `sessionStorage` (upload URL, size, name and folder; never a token), so after a reload the queue lists them and choosing the same file for the same folder again resumes from the server's offset. Folders can be picked (`webkitdirectory`) or dropped: their folders are created under the open folder first (an existing folder of the same name is reused), then each file is queued for its folder; if a folder cannot be created, nothing is queued and the failure is listed.
- **Downloads and versions.** Downloads go through the content endpoint with the bearer token and are saved from a Blob, so a file is held in memory once before saving. The version panel lists versions newest first and downloads, labels, keeps forever, restores (a new current version) or deletes them.
- **Change feed.** One `ChangeFeed` per page load polls `/v1/changes` every 10 s while a screen is open. The trash and the version panel reload when a change touches their drive or file. The open folder reloads its list (as many pages as are loaded, keeping the selection of items still listed) on any change in its drive, and also its breadcrumbs when the change is to the folder itself or one of its ancestors; an expired cursor (410) makes them all reload.
