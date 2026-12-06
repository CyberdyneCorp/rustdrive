# Rustdrive web app

SvelteKit 2 / Svelte 5 single-page app (adapter-static), built as MVVM. See `docs/architecture.md` ("Web frontend") for the design and `deploy/web/README.md` for how it is served and the CSP.

Node: the version in `.nvmrc` (CI uses it).

## Commands

These are the commands CI runs (`.github/workflows/web.yml`). `tests/readme.test.ts` (part of `npm test`) fails when a command of that workflow is missing here: every single-line `run:` and every line of a multi-line `run: |` script, apart from the shell plumbing of the `stack-gate` job (`if`, `else`, `fi`, `echo`).

Job `check`:

| Command | What it does |
| --- | --- |
| `npm ci` | Install exactly what `package-lock.json` pins |
| `npm run check` | `svelte-kit sync` + `svelte-check` (types; warnings fail) |
| `npm run lint` | ESLint, including cognitive complexity ≤ 12 per function and no `{@html}` |
| `npm test` | Vitest: models, view models (fake services, no DOM) and views (Testing Library, jsdom) |
| `npm run build` | Static build into `build/`, plus `build/csp-script-src.txt` (hash of the inline bootstrap script for the CSP) |

Job `e2e` (after `npm ci`):

| Command | What it does |
| --- | --- |
| `npx playwright install --with-deps chromium` | Chromium and its system libraries for Playwright |
| `npm run build` | The build the specs run against |
| `npx playwright test` | Same as `npm run test:e2e`: `playwright.config.ts`, `tests/e2e/` against `build/` served by `deploy/web/Caddyfile` in Docker, a fake Pyloros and a fake API. Without Docker, `E2E_APP_SERVER=preview npm run test:e2e` serves the build with `vite preview` instead (no CSP; the CSP specs skip) |

Job `stack`, the drive and sharing flows against the compose stack ([below](#tests-against-the-compose-stack)). It runs only when the repository secret `PYLOROS_READ_TOKEN` (read access to the private Pyloros repository) is available; otherwise the `stack-gate` job skips it. It is marked `continue-on-error` and is not a required check until it has run green with the secret configured. Run from the repository root unless noted:

| Command | What it does |
| --- | --- |
| `web/tests/stack/clone-pyloros.sh "$RUNNER_TEMP/pyloros"` | Clones the Pyloros tag and commit pinned in `deploy/pyloros/build-image.sh` and checks the commit. The only step that sees the token: it goes to git as an HTTP header in the environment, never into the checkout's `.git/config` |
| `deploy/pyloros/build-image.sh` | Builds the Pyloros image from that checkout (`PYLOROS_REPO=file://$RUNNER_TEMP/pyloros`), checking the pinned commit again |
| `cargo install --locked --path "$RUNNER_TEMP/pyloros/cli"` | Installs `cyberauth`, the Pyloros CLI that `seed-dev.sh` needs, from the same checkout |
| `cargo build --locked -p rustdrive --bin rustdrive` | The server binary |
| `npm ci`, `npm run build`, `npx playwright install --with-deps chromium` | In `web/`: the app the `web` profile serves, and Chromium |
| `docker compose -f deploy/compose.yaml up -d --wait postgres rustfs-single pyloros` | Postgres, one RustFS node and Pyloros (`COMPOSE_PROFILES=single,web`) |
| `deploy/pyloros/seed-dev.sh` | Registers Rustdrive in Pyloros, seeds the dev users and writes `deploy/.env.local` |
| `web/tests/stack/start-web.sh` | `docker compose ... up -d --wait --force-recreate web` with `deploy/.env.local` loaded: the built app on `http://127.0.0.1:28080`. Recreated on every run, because the container bind-mounts `web/build`, which `npm run build` replaces |
| `web/tests/stack/serve-rustdrive.sh` | `rustdrive migrate`, then `rustdrive serve --role api,worker,s3` (the API on `127.0.0.1:8080`, the S3 endpoint on `127.0.0.1:8081`), configured for the stack (`authz.backend = "pyloros"` with the seeded service client, the fake virus scanner), until `/readyz` answers 200. Its dev master key, log and pid file stay in `.stack-state` (`STATE_DIR`; git-ignored and outside `target/`, so `cargo clean` keeps the key): the stack's database keeps tenant keys wrapped with that key, so it must outlive the run |
| `npm run test:stack` | In `web/`: `playwright.stack.config.ts`, the specs in `tests/stack/` |
| `web/tests/stack/stack-logs.sh` | After a failure: the compose services' state and logs, and rustdrive's log |

## Local development

```sh
set -a; . ../deploy/.env.local; set +a   # RUSTDRIVE_IDENTITY__ISSUER, RUSTDRIVE_PYLOROS_WEB_CLIENT_ID
npm run dev                             # http://127.0.0.1:5173, the redirect URI setup.sh registers
```

`vite dev` serves `/config.json` from `RUSTDRIVE_IDENTITY__ISSUER`, `RUSTDRIVE_PYLOROS_WEB_CLIENT_ID` and `RUSTDRIVE_API_URL` (default `http://127.0.0.1:8080`), plus the optional `RUSTDRIVE_S3_PUBLIC_URL` and `RUSTDRIVE_DAV_PUBLIC_URL` that Settings → Access keys shows with a new credential. The dev server sends no CSP; the Playwright suite tests the real one.

## Architecture (MVVM)

The app is split so that the logic runs, and is tested, without a browser:

- **Models** (`src/lib/models/`) are plain TypeScript with no Svelte import. Each service is an interface with an HTTP implementation and an in-memory fake (`DriveApi` / `httpDriveApi` / `FakeDriveApi`). Failures reject with `ApiError` (problem details) or a network `TypeError`.
- **View models** (`src/lib/viewmodels/`) are classes in `*.svelte.ts` files that hold a screen's state in runes (`$state`, `$derived`) and expose commands (`open`, `rename`, `upload`, ...). They receive the services they use through their constructor and never touch the DOM, `fetch` or `window`, so a test constructs one with fakes and calls its methods.
- **Views** (`src/lib/views/`) are `.svelte` components that render a view model and bind its commands to events. They hold only presentation state (an open dialog, a drag highlight). `drive/DriveBrowserPage.svelte` is the one place that builds the view models of the drive screen.
- **Routes** (`src/routes/`) are thin: they read URL parameters and render a page or view. `+layout.ts` turns off SSR and prerendering; adapter-static serves `index.html` for every route.

### Dependency injection

`src/lib/di.ts` builds the services once per page load: it fetches `/config.json` (issuer, client ID, API base URL), then creates `PylorosAuthService`, `createApiFetch` on top of it, the drive, versions, download, upload (tus) and change-feed services, the preview services (file content and one pdf.js worker loader), and the phase-3 area clients. The root layout calls `loadServices()` before anything renders; pages and `DriveBrowserPage` then call `services()` and pass what each view model needs to its constructor. Nothing else creates a service, so a test or a new screen swaps an implementation by passing a different object. The public pages use `loadPublicServices()` / `publicServices()` instead (see [Public pages](#public-pages)), which build no auth service until a sign-in-required file request asks for it. The upload queue and the change feed are created once per page load, so uploads keep running and one poller serves every open screen while the user navigates.

## Layout

```text
src/lib/
  models/       plain TypeScript, no Svelte: config, problem+json errors, AuthService, API fetch,
                drive/ (DriveApi, download), versions/, changes/ (ChangeFeed), upload/ (tus),
                sharing/ (SharingApi, LinksApi, FileRequestsApi, public file-request uploads and limits),
                preview/ (type routing, content, Markdown, pdf.js), and the phase-3 contracts metadata/,
                labels/, annotations/, comments/, search/ (types, *Api interface, Fake*, http* client),
                accessKeys/ (AccessKeysService, FakeAccessKeysService, endpoints)
  viewmodels/   one class per screen (*.svelte.ts, runes): ShellVM, AuthCallbackVM, ErrorPresenterVM,
                drive/ (DriveListVM, DriveBrowserVM, DriveOperationsVM, DriveTrashVM), upload/, versions/,
                share/ (ShareDialogVM), links/, fileRequests/, sharedWithMe/, public/ (PublicLinkVM, PublicUploadVM),
                preview/ (PreviewVM), metadata/ (MetadataPanelVM, SchemaFormVM), annotations/ (AnnotationLayerVM),
                comments/ (CommentsVM), labels/ (FileLabelsVM), search/ (SearchVM),
                accessKeys/ (AccessKeysVM, RootFolderPickerVM), webhooks/ (WebhooksVM, WebhookDeliveriesVM),
                hooks/ (HooksAdminVM, HookBindingVM, BindingFormVM), filters/ (list text and folder-name lookup
                shared by the webhook and hook-binding filters)
  views/        .svelte components that only render and bind; drive/DriveBrowserPage wires a screen;
                share/, links/, fileRequests/, sharedWithMe/ (the sharing screens);
                public/ (layout, loading/failure frame and pages of the share-link and file-request routes),
                preview/ (PreviewPage wires the file preview), metadata/ (panel, schema form, JSON editor),
                annotations/ (a surface per tool, the list), comments/ (panel, composer), labels/ (chips, labels panel),
                search/ (box, results), accessKeys/ (AccessKeysPage wires Settings → Access keys),
                webhooks/ (WebhooksPage wires Settings → Webhooks), hooks/ (HooksPage wires Admin → Upload hooks)
  api/          generated/ (OpenAPI types), public.ts (PublicApiClient), publicErrors.ts
  testing/      fakes for tests: FakePyloros, MemoryStorage, FakeTimers
  di.ts         wires the services once per page load
src/routes/     thin pages: /, /drives/[driveId], /drives/[driveId]/folders/[folderId], /drives/[driveId]/trash,
                /drives/[driveId]/files/[fileId] (preview),
                /shared-with-me, /settings/access-keys, /settings/webhooks, /admin/hooks, and the public /s/[token] and /r/[token]
tests/e2e/      Playwright specs with a fake issuer (FakePyloros) and a fake API (drive listing, tus uploads,
                preview files)
tests/stack/    Playwright drive, sharing and metadata flows against the compose stack and a real Pyloros
tests/*.test.ts Vitest checks of the repository itself (this README against web.yml)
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
- The shell guards every route except `/auth/callback`, `/signed-out` and the [public pages](#public-pages), and only returns to paths on the app origin.

## Errors

API calls go through `createApiFetch`, which turns non-2xx responses into `ApiError` (RFC 9457 problem details plus `Retry-After`). Screens run their commands through `ErrorPresenterVM`: it shows only the problem `title`, keeps the screen's previous state, and offers a retry for network failures, 408, 429 and 5xx, enabled once the `Retry-After` delay has passed. A 401 that remains after the forced token refresh asks the user to sign in again.

`createApiFetch` only accepts paths that start with a single `/` and stay on the API origin, so the bearer token never leaves it. Its retry after a 401 re-sends the request, so a `ReadableStream` body is not retried; pass a `Blob`, `ArrayBuffer` or string to get the retry.

## Public pages

`/s/[token]` (share link) and `/r/[token]` (file request) are for visitors without an account, so the root layout renders them without the app shell and its guard: no session bar and no sign-in on arrival (`isPublicLinkPath` in `models/auth/guard.ts`). Their layout (`views/public/PublicLayout.svelte`) loads `/config.json` through `loadPublicServices()`, which builds only `PublicApiClient`, so an anonymous visitor never loads the auth service. A file request that requires sign-in is the one exception: its page calls `PublicServices.signedIn()`, which loads the signed-in services (`loadServices()`) on first use, starts the sign-in flow through their `auth`, and sends its uploads through `createApiFetch` with the bearer token. The layout and the guard stay as they are.

- **`PublicApiClient`** (`api/public.ts`) calls `/v1/s/{token}...` and `/v1/r/{token}...` with the token as the only credential. It is built from the API base URL alone, removes any `Authorization` header a caller passes and sends no cookies (`credentials: 'omit'`), so a signed-in visitor's token never reaches a public endpoint. The token is percent-encoded as one path segment; an empty, `.` or `..` token is treated as unknown (404) without a request. Failures reject with `ApiError`, as in `createApiFetch`. Its typed calls use the generated phase-2 types (`PublicShare`, `PublicFileRequest`, `UploadReceipt`): `shareLink` (a node of the link, a page of children, and the `Rustdrive-Link-Password` header), `fileRequest`, and `uploadToFileRequest`, which sends one file's bytes in one anonymous `POST /v1/r/{token}/uploads`.
- **Loading and failures.** `views/public/PublicStatus.svelte` shows the page view model's loading state, then the page, or a failure from its error presenter with fixed wording (`api/publicErrors.ts`): 404 says the link or request does not exist, 410 that it has expired, was turned off or is closed (no retry, and no node data), 429 offers a retry once `Retry-After` has passed. Other failures show the presenter's title.
- **Share-link page** (`PublicLinkVM`, `views/public/PublicLinkView.svelte`). A password-protected link answers 401 `password_required`: the page then shows only a password prompt (focused, with an error after a wrong password) and no name or content of the node; the accepted password is sent in `Rustdrive-Link-Password` with every later request of the page. A linked file shows its type, size and date with a download button; a linked folder lists its children, opens subfolders inside the link and goes back up through a path. Downloads (`GET /v1/s/{token}/content`) are saved from a Blob and disabled once `downloadsLeft` reaches 0. A failed download or "Load more" is shown inside the page with a retry and keeps the listing; only a 410 (the link is gone) replaces the page with the failure frame. The page shows file details rather than a rendered preview, because fetching the content would count against the download cap.
- **File-request page** (`PublicUploadVM`, `views/public/PublicUploadView.svelte`). It shows the title, instructions and limits, asks an anonymous uploader for a name (shown to the owner as unverified), and takes files from a picker or a drop. Each file is checked before upload against the request's limits (`models/sharing/fileRequestLimits.ts`: size per file, file count and total size counting this session's uploads, and the allowed MIME types, `image/*` style patterns included); a refused file is listed with the limit it breaks and never sent. The server checks again from the content, so a file whose type the browser does not know is left to it. Accepted files are sent one at a time, each as one `POST /v1/r/{token}/uploads` with an indeterminate progress bar (fetch reports no upload progress); a failed one is offered for retry and re-sent whole, after checking it against the limits again (a failed file does not count, so others may have used the limits up meanwhile). The page lists only this session's uploads and their receipts. A request that requires sign-in answers 401 to the anonymous open: the page then loads the signed-in services and either opens and uploads with the user's token or starts the sign-in flow, which returns to `/r/{token}`. That return route, token included, sits in the `sessionStorage` sign-in transaction until the callback reads and removes it; the token is in the URL and history anyway, so this is accepted.
- **CSP.** The pages are client-side routes served as `index.html`, and they call only the API origin, which `connect-src` already allows. `tests/e2e/public-routes.spec.ts` opens them under the Caddy CSP and checks that they start no sign-in, send no `Authorization` header, are served with the CSP and cause no CSP violation other than the inline style of SvelteKit's route announcer (`#svelte-announcer`), which every route of the app has. Under `E2E_APP_SERVER=preview` no CSP is sent, so those checks are skipped, as in `csp.spec.ts`.

## Sharing screens

Each screen has a view model tested with in-memory fakes (`FakeSharingApi`, `FakeLinksApi`, `FakeFileRequestsApi`, `FakePublicShareApi`, `FakeFileRequestUploads` in `models/sharing/`). Dialogs are labelled modals (`views/share/ShareModal.svelte`): focus moves into them, Tab stays inside, Escape closes them, and focus returns to the button that opened them.

- **Share dialog** (`ShareDialogVM`, the Share button of every item in the drive browser). Lists the node's direct grants, then the inherited ones with the folder they come from (named when the user can read it). The user's drive access (`manage`) or an owner grant of their own shows the controls: share with a user, group or the organization (the role menu offers only the roles the subject can hold: groups viewer or editor, the organization viewer), change a direct grant's role, remove it, transfer ownership, and the link manager. Others get a read-only list. Without drive `manage`, the dialog finds the owner grant in the grant pages loaded so far, so an owner whose grant is on a later page gets the controls after "Load more" (the API has no per-node capability yet). The link manager loads the links the first time a load shows the user manages the node, including after a retry from the error panel. Transferring ownership and reloading the grants are separate commands, so retrying a failed reload never sends the transfer again. A 409 (the last owner, an inherited grant) shows the server's explanation and keeps the grant; other failures, such as a 503 when the authorization service did not confirm a change, go to the error panel with a retry.
- **Links** (`LinkManagerVM`, inside the share dialog). Create a link with a role, an expiry in days, a password and a download cap; its full URL (made absolute against the app origin when the API answers a path) is shown once with a copy action, until Done or the dialog closes. The list shows each link's role, expiry, password, downloads and whether it was revoked.
- **File requests** (`FileRequestManagerVM`, the File requests button of the open folder, shown when the user's drive access is `write` or `manage`). Create a request with a title, instructions, size and count limits (sizes in MB), allowed types, a sign-in requirement and an expiry; its link is shown once like a share link's. The list shows each request's status (open, closed, expired), upload count and size, with close and delete.
- **Shared with me** (`SharedWithMeVM`, `/shared-with-me`, linked from the drive browser). Lists name, sharer, role and date, newest first, and says when the server cut group and organization shares short. It follows the change feed: a `permission.*` event, a change to a listed node or a resync reloads as many pages as are shown. Only the latest reload is applied, so an older response arriving late cannot bring back a revoked share. A shared folder's name opens it in the drive browser; a shared file has a Download button.

Sharing needs the API to run with `authz.backend = "pyloros"` (`docs/api/sharing.md`); with the interim `postgres` backend grants are stored but give no access. Step by step, as `tests/stack/sharing.spec.ts` drives it:

1. **Share a folder or file.** In the drive browser, click **Share** on the item's row. The dialog "Share “name”" opens with **People with access**. In the **Share with** form, keep **User**, enter the person's ID in **User ID** (their identity-provider subject; they must have signed in to Rustdrive once, or the API answers 422), pick a **Role** and click **Share**. The grant is listed as "User <id>" with a role menu and **Remove**. **Close** closes the dialog.
2. **Open what was shared with you.** The grantee follows **Shared with me** in the drive browser's side bar (or opens `/shared-with-me`) and clicks the folder. A folder in a drive the grantee cannot read as a whole opens from the highest folder of its path they can read: the breadcrumbs and the folder tree start there, it stands in for the drive's name, and the File requests button stays hidden (the API decides every action anyway).
3. **Create a link.** In the share dialog's **Links** section, pick the **Access** (Can view, Can comment, Can edit), optionally **Expires after (days)**, **Password** and **Download limit**, and click **Create link**. The **New link** field shows the URL this once, with **Copy link** ("Copied." confirms) and **Done**; after Done, or once the dialog is closed, the list shows the link's role, expiry, "password", downloads and **Revoke**, never its URL.
4. **Open a link.** A visitor opens `/s/{token}`. A link with a password shows only the **Password** prompt; a wrong one answers "That password is not right. Try again."; the right one shows "Shared with you", the node's name, and the folder's files with **Download**.
5. **Ask for files.** In a folder of a drive where you can write, click **File requests**. In "File requests for “folder”", fill in **Title** (the rest is optional) and click **Create request**; the **Request link** is shown once, like a new share link's. The list below shows each request's status and uploads, with **Close** and **Delete**.
6. **Answer a request.** A visitor opens `/r/{token}`, enters **Your name**, and picks files with **Choose files**; each upload is listed with its receipt ("Received …"). The owner finds the files in a subfolder named "<name> (unverified) <date>" of the request's folder, each once the virus scan has released it from quarantine.

`tests/stack/sharing.spec.ts` walks these steps in the running app with the same labels, so a renamed control fails it. There are no screenshots.

## Drive browser

- **Navigation.** `/` lists the user's drives; `/drives/[driveId]` and `/drives/[driveId]/folders/[folderId]` open a folder with its breadcrumbs, the drive's folder tree, and the items as a list or grid. Sorting (name, modified, size; again to reverse) and paging are done by the API, folders first. A folder, file or drive the user cannot read shows a not-found page, because the API answers 404 for it. The exception is a folder shared with the user in a drive they cannot read: it opens from the highest folder of its path they can read, which stands in for the drive (step 2 of [Sharing screens](#sharing-screens)).
- **File operations.** New folder, rename, star, download, and move, copy or trash for the selection (move and copy pick the target in a folder tree). Each item of a multi-select runs on its own: one that fails, such as a name conflict, is listed with the reason and keeps its old state while the rest go ahead. `/drives/[driveId]/trash` restores items and, for drive managers, deletes them for good or empties the trash.
- **Uploads.** Files are uploaded with tus-js-client to `/v1/uploads`, in 10 MiB chunks: the server takes only multiples of 5 MiB except the last chunk. The bearer token is added per request and only sent to the API origin; after a 401 the token is renewed once. One queue per page load runs three uploads at a time, with progress, pause, resume and cancel (cancel deletes the upload on the server). Unfinished uploads are remembered in `sessionStorage` (upload URL, size, name and folder; never a token), so after a reload the queue lists them and choosing the same file for the same folder again resumes from the server's offset. `tests/e2e/upload-resume.spec.ts` checks this in a browser against a fake tus server: it reloads mid-upload, checks that session storage holds no token, and sees the upload continue with a HEAD and a PATCH from the stored offset under the new sign-in's token. Folders can be picked (`webkitdirectory`) or dropped: their folders are created under the open folder first (an existing folder of the same name is reused), then each file is queued for its folder; if a folder cannot be created, nothing is queued and the failure is listed.
- **Downloads and versions.** Downloads go through the content endpoint with the bearer token and are saved from a Blob, so a file is held in memory once before saving. The version panel lists versions newest first and downloads, labels, keeps forever, restores (a new current version) or deletes them.
- **Change feed.** One `ChangeFeed` per page load polls `/v1/changes` every 10 s while a screen is open. The trash and the version panel reload when a change touches their drive or file. The open folder reloads its list (as many pages as are loaded, keeping the selection of items still listed) on any change in its drive, and also its breadcrumbs when the change is to the folder itself or one of its ancestors; an expired cursor (410) makes them all reload.

## File screens: preview, metadata, annotations, comments, labels and search

Each area has a view model tested with its in-memory fake (`FakeMetadataApi`, `FakeLabelsApi`, `FakeAnnotationsApi`, `FakeCommentsApi`, `FakeSearchApi` in `models/<area>/`), which applies the API's rules (status codes, ETags, mention and anchor checks, query error offsets). `di.ts` wires the HTTP client of each (`httpMetadataApi`, `httpLabelsApi`, `httpAnnotationsApi`, `httpCommentsApi`, `httpSearchApi`). The API decides every permission; the screens only hide controls they know the caller cannot use, and show a 403 as read-only or in the error panel.

- **Preview.** A file name opens `/drives/[driveId]/files/[fileId]` (`PreviewVM`, `views/preview/`). `views/preview/PreviewPage.svelte` wires the page: the file's name, size, date and **Download**, its label chips, the preview with the annotation tool for its kind, and beside it the **Annotations**, **Comments** and **Metadata** panels (below it on narrow screens). **Back** returns to the file's folder. The content is downloaded from the content endpoint with the bearer token, so it is held in memory; each kind has a size limit (`PREVIEW_LIMITS`), checked against the file's size and again while the content streams in (a newer, larger version stops the read at the limit), above which only the details and a download are shown. `previewType` decides the view from the stored media type, or the extension when it is missing or generic: images, audio and video play from an object URL of a Blob re-typed to the allow-listed type; text is shown as text; Markdown is rendered by markdown-it with raw HTML off (`models/preview/markdown.ts`, the one `{@html}` in the app); PDFs are parsed by pdf.js in a module worker (WebAssembly and XFA off) and drawn page by page onto a canvas. HTML, SVG, XML and unknown types are never previewed. Leaving the page or opening another file revokes the object URL and destroys the PDF. From the change feed, a new version of the file (`version.created`, also written by a restore) or a resync reloads the content; a rename, move, trash, restore or deletion refreshes only the details (a deleted file shows not found); other kinds (stars, shares, `metadata.*`, `annotation.*`, `comment.*`) are left to the view models that show them, so they never reset the PDF page or a playing video. `tests/e2e/preview.spec.ts` checks the PDF, image, Markdown and HTML cases under the Caddy CSP.
- **Metadata** (`MetadataPanelVM`, `views/metadata/`, the **Metadata** panel of the preview). Lists the file's namespaces and, for a caller who can write, the namespaces with a registered JSON Schema (`GET /v1/metadata-schemas`, every page) even before the file has a document in them; **Add** with a **New namespace** (two lowercase segments, `legal.contract`) starts another. A namespace with a schema is edited through a generated form (`SchemaFormVM`: a select for an `enum` or a boolean, a text box per line for a list, a date input for `format: date`, a JSON box for anything else; labels are the schema's `title` or the key, `*` marks a required field) that checks types, required fields and bounds before **Save** is enabled; any other namespace through the **Document (JSON)** editor. **Save** replaces the document with `If-Match` set to the ETag it was read with: a 422 from the schema marks the fields its JSON Pointers name, and a 412 (someone saved meanwhile) keeps the input with a **Reload latest** button. **Delete** removes the document. Unsaved input survives switching namespaces ("(unsaved)" on its button). A document validated against an older schema version says which version a save will check. The panel is read-only for `hook.*` and `system.*` namespaces, until the caller's drive access is known to be `write` or `manage`, and after a 403; a `metadata.updated` event for the file reloads it unless the user is editing.
- **Annotations** (`AnnotationLayerVM`, `views/annotations/`, drawn over the preview and listed in the **Annotations** panel). The tool follows the preview: on text and Markdown, select text (a range of characters, counted in Unicode code points, of the text shown); on images and PDF pages, drag a box (stored normalized to the page, so it stays in place at any size; a PDF box belongs to the page shown); on audio and video, **Mark start** and **Mark end** while it plays. The panel then shows "New annotation: <where>" with a note, **Save** (stored as `{"text": note}` on the current version) and **Cancel**. Each annotation is listed with where it points ("Characters 3–9", "Box on page 2", "0:05–0:09"), its note and its author; clicking it highlights it. **Resolve** and **Reopen** are offered to everyone (the server lets commenters use them); its author can **Edit** and **Delete** it. **Show resolved** also lists and draws resolved ones. Annotations made on an older version stay, marked "Older version" (a dashed box on images and PDF pages), because their place may no longer match. `annotation.*` events, a new version and a resync reload the layer.
- **Comments** (`CommentsVM`, `views/comments/`, the **Comments** panel). Threads, newest first, each with one level of replies: **New comment** and **Comment** start a thread, **Reply** answers one, **Resolve** and **Reopen** close and reopen it, and the author can **Edit** and **Delete** a comment (a deleted root stays as "This comment was deleted." above its replies). Bodies are Markdown rendered with raw HTML off. Typing `@` and the start of a user ID suggests the users who can read the file, as far as the API lists them (`httpMentionReaders`: user grants on the file or a folder above it, and the drive's members; members of groups and of the organization can still be typed); picking one completes the mention. The server checks every mention again: a 422 `invalid_mention` keeps the text and names the users who cannot read the file. **Show** filters all, open or resolved threads; **More threads** loads the next page. A `comment.*` event on the file (another user's reply) or a resync reloads the threads loaded so far.
- **Labels.** Listed items show their labels as chips (the listing asks for `fields=…,labels`: every File property plus the `labels` expansion, `FIELDS_WITH_LABELS`). An item's **Labels** button opens a panel (`FileLabelsVM`, `views/labels/`), and the preview shows the same chips above the content: **Add label** attaches a catalog label by name (any case) or creates it first with the chosen color, and × detaches one, both by label ID. Who may is the server's call: on a 403 (read but not `write`) the chips turn read-only. The listing reloads after a change.
- **Search.** The box above the breadcrumbs (`SearchVM`, `views/search/`) sends `GET /v1/files?q=` with the labels expansion. While typing, it suggests the fields and keywords of the filter language from the API's own export (`x-filter-fields` in `/openapi.json`, read once per page load, and again on the next focus after a failed read) and, after `label:`, the catalog's label names; arrows, Enter and Escape drive the list. A 400 `invalid_query` marks the character at the API's `offset` (counted in Unicode characters) under the box, shows the API's message and puts the caret there. Results replace the folder's items in the same list or grid, from every drive the user reads, newest change first; the columns re-sort them and restart paging. There is no total: **Load more** follows the page token, and a page may be short or empty while more follow. Other failures (a 503, the network) show under the box, with or without results up, and **Retry** re-runs the whole search or page. A rename or star on a result reruns the search once it succeeded. **Back to folder** (or an empty query) returns to the folder.

Step by step, as `tests/stack/metadata.spec.ts` drives it:

1. **Fill in schema-backed metadata.** An admin registers a schema (`POST /v1/metadata-schemas` with the `rustdrive:admin` scope; [docs/api/metadata-schemas.md](../docs/api/metadata-schemas.md)). Open a file; in **Metadata**, click the schema's namespace, fill in the form (a value the schema refuses marks its field and keeps **Save** disabled) and click **Save**. The namespace now offers **Delete**, and after a reload the form shows the stored values.
2. **Annotate a PDF page.** Open a PDF, go to the page with **Next page**, and drag a box over it. Under **Annotations**, write the note in "New annotation: Box on page 2" and click **Save**. The note is listed with "Box on page 2", and the box is drawn on that page only.
3. **Comment with a mention.** On a file shared with someone, type the comment in **New comment**, then `@` and the start of their ID, pick `@<their ID>` from the suggestions and click **Comment**. The thread shows the mention, and the other user sees it when they open the file.
4. **Label a file and find it.** In the preview, enter a name in **Add label** (a new one is created with **Color for a new label**) and click **Add**; the chip appears, and the folder listing shows it too. In the folder, type `label:<name>` in **Search files** and click **Search**: the results list the file.
5. **Search shows only what you can read.** A search such as `name ~ "report"` lists the matches in every drive and shared folder the user reads; another user running the same search does not see a file they cannot read.

`tests/stack/metadata.spec.ts` walks these steps in the running app with the same labels, so a renamed control fails it.

## Settings: access keys

**Settings** in the header opens `/settings/access-keys` (`AccessKeysVM`, `views/accessKeys/`, decision D-4a.5): the caller's S3 access keys and WebDAV app passwords (`GET /v1/access-keys`, every page), newest first, with label, kind, key ID, scope (read-only or read and write; all drives or one root folder, named by looking the folder up, or "a folder you can no longer open"), creation, expiry and last use. Secrets are never listed: the API does not return them after creation.

- **Create.** **New credential** opens a dialog: kind (S3 access key or WebDAV app password), label (1 to 100 characters), **Read-only**, an optional root folder and an optional expiry in days. **Choose folder** opens a picker (`RootFolderPickerVM`): the drives the caller can open, then the chosen drive's folder tree, built only from what the API lists, so it offers only folders the caller can read; a drive's root stands for the whole drive. After **Create** the dialog shows the key ID (the S3 access key ID, or the WebDAV username), the secret with **Copy secret**, a warning that it is shown only now, and the S3 endpoint or WebDAV mount URL from `config.json` (`s3Url`, `davUrl`; without them the screen says to ask an administrator). A value that is not an `http:`/`https:` URL is ignored with a console warning rather than failing start-up.
- **The secret is shown once.** It lives only in the view model's `created` state; **Done**, **Close** or Escape clears it, and nothing writes it to storage, the URL or a log. A create that completes after the dialog was closed adds the key to the list but drops its secret unseen; revoke that key and create another.
- **Guests.** `GET /v1/me` gives the caller's roles; a caller with no role but `guest` sees no create action, and the API answers a direct attempt with 403, shown in the error panel. Until the roles are known (or when `/v1/me` fails) the action stays hidden; the list loads independently, so a failing `/v1/me` still shows the credentials and lets them be revoked.
- **Revoke.** **Revoke** on a row asks for confirmation (focus moves to its **Cancel** button; Escape cancels); the row leaves the list once the API confirms, or answers 404 because the credential was already revoked elsewhere. Any other failure keeps both the row and the confirmation so it can be retried.

`FakeAccessKeysService` applies the API's rules (guest 403, label 400, unreadable root 404, a root that is not a folder 400, unknown key 404), so the view-model and Testing Library tests run without the server.

## Settings: webhooks

**Webhooks** in the header (shown to every signed-in user, so one who lost `drive.webhooks.manage` still reaches their subscriptions and logs) opens `/settings/webhooks` (`WebhooksVM`, `views/webhooks/`, phase-5 decisions C7, C8, C11): the caller's subscriptions (a tenant admin's: every one, `GET /v1/webhooks`, every page) with target, what they receive (event kinds, drives, folders named by looking them up, MIME types), status and creation. A disabled subscription says why: **Disabled by its owner** or **Disabled after 24 hours of failed deliveries**; a failing one shows since when.

- **Create and edit.** **New webhook** opens a dialog: target URL (`https`, no user name or password, at most 2,048 characters, checked before sending), event kinds and MIME types (comma-separated; empty: all), and folders added with the folder picker of the access-keys screen (a drive's root stands for the whole drive). Drive IDs set through the API are kept on edit. A target the egress guard refuses is 422 `egress_blocked`, shown in the dialog. After **Create** the dialog shows the signing secret with **Copy secret**, once: it lives only in the view model's `created` state, **Done**, **Close** or Escape clears it, and a create that completes after the dialog closed drops it unseen.
- **Disable, enable, delete.** **Disable** sends `PATCH {active: false}`; **Enable** re-enables and clears the failure window. **Delete** asks for confirmation; a 404 (already deleted elsewhere) also removes the row.
- **Delivery log and replay.** **Deliveries** shows the subscription's log (`WebhookDeliveriesVM`), newest first, 100 per page with **Older deliveries**: time, event kind, attempt, result (delivered, failed, skipped because the owner can no longer read the file, blocked by the egress guard; the receiver's HTTP status and the failure class) and the `webhook-id`. **Replay from here** on an entry asks the server to deliver that entry's event and every later matching one again, using the change-feed cursor the log lists with it (`cursor`; absent, and the button with it, once the event left retention). **Replay from a change-feed cursor** (collapsed) takes a typed cursor as the fallback. An expired cursor is 410, shown in the log.
- **Without `drive.webhooks.manage`** the screen still lists the caller's subscriptions and their logs, but shows no create, edit, disable, delete or replay action (also while the permissions are unknown or `/v1/me` failed); the API answers a direct attempt with 403.

## Admin: upload hooks

**Hooks** in the header (shown with `drive.admin.hooks`) opens `/admin/hooks` (`HooksAdminVM`, `views/hooks/`, decision C19). The view model loads the caller's permissions first and calls the hooks API only when they include `drive.admin.hooks`; without it the route shows **Not authorized** and makes no hook call, and when `/v1/me` fails it shows the error (with **Retry**) and makes none either.

- **Upload.** A name (a lowercase letter, then lowercase letters, digits or `_`) and a `.wasm` file; each upload under a name is its next version (`POST /v1/hooks?name=`, `application/wasm`). An invalid component is 422 `invalid_component`, with no hooks role 503, both shown in the error panel. The new version is selected for a test. Selecting another version opens a fresh panel, so no sample file carries over.
- **Test and runs.** **Test and runs** on a component version opens its panel: a sample file runs through the pre-commit and, when it accepts, the post-commit entry point (`POST /v1/hooks/{id}/test`); nothing is committed. Each result shows the verdict, a rejection's reason or the error, fuel, duration, labels, the annotation count, the would-be `hook.<name>` metadata and the logs. Below, the version's newest 100 runs (bound and test runs): time, trigger, outcome, reason or error, fuel and duration.
- **Bindings.** **New binding**: component version, trigger (before commit, which can reject, or after commit), priority (lower runs first), a filter (a folder subtree from the picker, MIME types, smallest and largest size), fail-open (before-commit bindings only; an after-commit binding never blocks, so it is sent as `false`) and whether it starts enabled. Each binding (`HookBindingVM`) offers **Enable**/**Disable**, **Edit** (filter, priority, fail-open), a rollback (another version of the same component, then **Use this version**: a `PATCH` of `componentId`; versions of other components are not offered) and **Remove** after a confirmation.

`FakeWebhooksApi` and `FakeHooksApi` apply the API's rules, so the view-model, Testing Library and route tests run without the server.

## Tests against the compose stack

The specs in `tests/stack/` (config `playwright.stack.config.ts`, project `stack`) run in a real browser against the built app served by the compose `web` profile, a real Pyloros, and `rustdrive serve --role api,worker` on the host with `authz.backend = "pyloros"`. Names carry a per-run suffix, so the suite can run again on the same stack.

- **`drive-flows.spec.ts`** runs one member through the drive: sign in through Pyloros, open the personal drive, create two folders, browse into one, upload a file, rename it, move it to the other folder, trash it and restore it from the trash, download it, then restore its first version after a second one was uploaded.
- **`sharing.spec.ts`** runs the sharing flows (tasks.md 8.4), each with the seeded member as the owner:
  1. The seeded guest signs in in a browser context of their own (so the tenant knows them) and opens Shared with me; the owner shares a folder holding a file with the guest as viewer; the guest sees it under Shared with me, opens it and sees the file.
  2. The owner creates a link with a password; the URL is shown once, copied (the context has clipboard permissions, and the spec reads the clipboard back) and gone after Done and from the reopened dialog. An anonymous context opens it, is refused with a wrong password and, with the right one, sees the folder and downloads its file.
  3. The owner creates a file request for a folder; an anonymous context uploads a file at its link and gets a receipt; the owner, reloading, finds the uploader's subfolder and in it the file once the worker's `virus_scan` job released it, and downloads it. The visitor also uploads the EICAR test file, which the owner never sees: it was uploaded before the clean file was released, so its absence shows the quarantine held it.
- **`metadata.spec.ts`** runs the phase-3 flows (phase-3 tasks.md 8.4) in order, as [the steps above](#file-screens-preview-metadata-annotations-comments-labels-and-search) describe. The seeded member works in one signed-in page and the seeded guest is the second user, in a context of their own, signed in once at the start (so the tenant knows them, and their ID can be granted and mentioned):
  1. An admin token (`deploy/pyloros/login.sh admin --admin-scope`) registers the `e2e.contract` schema (a new version per run); the member fills in its form on a new file, sees a negative value refused, saves, checks the stored document and its schema version through the API, and finds the values after a reload.
  2. The member uploads a two-page PDF (`tests/e2e/fixtures/preview.pdf`), drags a box on page 2 and saves a note; after a reload the box is drawn on page 2 and not on page 1.
  3. The member grants the guest `commenter` on a file through the API, comments with `@` and the first characters of the guest's ID, picks the suggestion, and the guest sees the thread with the mention.
  4. The member attaches a new label from the preview, sees its chip in the listing and finds the file with `label:<name>`.
  5. The member keeps one file private and shares a folder holding another with the guest; the member's `name ~` search finds both, the guest's (from the shared folder) finds only the shared one.
- **`access-keys.spec.ts`** (phase-4a task 4.4): the member creates an S3 access key in Settings; while the secret is shown it is in no browser storage (web storage, cookies, every IndexedDB record and every Cache Storage entry's body, read in full; a first test, with no sign-in, checks that the reader finds values planted in both); aws-cli (`AWS_CLI`, default `aws`, preinstalled on GitHub's Ubuntu runners) lists the personal drive with it at `RUSTDRIVE_S3_URL` (default `http://127.0.0.1:8081`); the member revokes it and the next aws-cli call is refused; after a reload the secret is still in no storage.
- **Sign-in.** The specs post a seeded user's email and password to Pyloros' password sign-in (`/api/v1/auth/login`, as `deploy/pyloros/login.py` does) from the browser context, so the session cookie is the browser's; the app's authorization-code flow then completes without a prompt, because `rustdrive-web` is a trusted client. Pyloros allows 10 password sign-ins per address per minute and the suite uses all ten (`login.sh` counts as one), so the budget is full: wait a minute before running the suite again, and give a new spec no sign-in of its own (reuse a token the way the metadata spec does, or a spec that needs no session, like the access-keys spec's storage-reader check). The metadata spec signs in the member and the guest once each and makes its API calls with the bearer token the signed-in app sends (`bearerOf` in `tests/stack/metadata.ts`).
- **The grantee's ID.** The share dialog takes a user's identity-provider subject. The sharing spec reads it from the bearer token of the guest's own `/v1/shared-with-me` call, which also proves the API has seen the guest.
- **Second version.** The app only uploads new files, so the drive spec uploads the second version through the API (`POST /v1/files?uploadType=media&fileId=...`) with a token from `deploy/pyloros/login.sh member`.
- **Virus scan.** `serve-rustdrive.sh` runs the fake scanner (`virus_scan.backend = "fake"` with `virus_scan.allow_fake`), which flags only the EICAR test string, so the stack needs no clamd. To use the compose clamd instead, start it (`docker compose -f deploy/compose.yaml up -d --wait clamav`) and set `RUSTDRIVE_VIRUS_SCAN__BACKEND=clamav` and `RUSTDRIVE_VIRUS_SCAN__CLAMD_ADDR=127.0.0.1:23310` before running the script.
- **A stack that ran with the `postgres` backend.** Its drives reach Pyloros only through the `rebac.backfill` singleton (every 5 minutes), so for the first minutes after switching the seeded users may see "You have no drives yet." and the drive flows fail; run them again once the backfill has delivered (`docs/authz.md`, "Switching to Pyloros"). A fresh stack, as in CI, has no such backlog.
- **Configuration.** `tests/stack/env.ts` reads `deploy/.env.local` (another file with `RUSTDRIVE_ENV_FILE`); variables already set win. `RUSTDRIVE_WEB_URL` (default `http://127.0.0.1:28080`), `RUSTDRIVE_API_URL` (default `http://127.0.0.1:8080`) and `RUSTDRIVE_PYLOROS_URL` point it elsewhere.

To run it locally (Docker, the Pyloros image and `cyberauth`; see `deploy/README.md`), from the repository root:

```sh
(cd web && npm ci && npm run build && npx playwright install chromium)
cargo build --locked -p rustdrive --bin rustdrive
export COMPOSE_PROFILES=single,web
docker compose -f deploy/compose.yaml up -d --wait postgres rustfs-single pyloros
deploy/pyloros/seed-dev.sh
web/tests/stack/start-web.sh
web/tests/stack/serve-rustdrive.sh      # prints the pid and log path of the background server
(cd web && npm run test:stack)
```

The browser calls the API (`http://127.0.0.1:8080`) from the app's origin (`http://127.0.0.1:28080`), so the API must allow that origin: `tests/stack/serve-rustdrive.sh` sets `api.cors_allowed_origins` to the compose web origin and the vite dev origin (see `docs/operations.md`).
