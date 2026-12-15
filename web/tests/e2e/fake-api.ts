/**
 * A small Rustdrive API for the Playwright suite, run by playwright.config.ts with
 * `node tests/e2e/fake-api.ts` (Node strips the types). It serves one personal drive with an empty
 * root folder, an empty change feed, and tus 1.0 uploads at `/v1/uploads` with the server's chunk
 * rule (every chunk but the last a multiple of 5 MiB). A finished upload is listed in the root.
 * Every `/v1` request needs a bearer token; which one is not checked, only recorded. The public
 * share-link and file-request endpoints (`/v1/s/{token}`, `/v1/r/{token}`) need none: token `open`
 * resolves, `gone` answers 410, a token starting with `busy-` answers 429 (`Retry-After: 1`) the
 * first time it is asked for and then resolves, and any other token answers 404.
 *
 * Test hooks, outside `/v1`, scoped by file name so specs running in parallel do not interfere:
 * - `GET /__uploads?name=`: the uploads of that file, each with its offset, length and every
 *   request it received in arrival order (method, `Upload-Offset`, bearer token).
 * - `PUT /__hold?name=`, `DELETE /__hold?name=`: while held, a PATCH past the first chunk of that
 *   file gets no answer, so a spec can reload the page mid-upload at a known offset. A held request
 *   is never answered.
 * - `GET /__public`: every public request so far (path and `Authorization` header, or null).
 *
 * `GET /v1/usage` answers `USAGE`: 30 GB of an organization's 100 GB, no cap, so no warning
 * shows. Specs that need other figures answer it themselves (`page.route`).
 *
 * Preview files (`PREVIEWS`, outside the root listing) answer `GET /v1/files/{id}` and
 * `GET /v1/files/{id}/content`: a two-page PDF (`fixtures/preview.pdf`), Markdown with a script
 * in it, a PNG and an HTML page.
 */
import { readFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { API_PORT, API_URL, APP_ORIGIN } from './env.ts';

const CHUNK_MULTIPLE = 5 * 1024 * 1024;
const AT = '2026-12-01T10:00:00Z';
const DRIVE = { id: 'drive-e2e', name: 'E2E Drive', kind: 'personal', rootId: 'root-e2e', access: 'manage', createdAt: AT };

interface UploadRequest {
	method: string;
	offset: number | null;
	token: string;
}

interface Upload {
	id: string;
	length: number;
	offset: number;
	name: string;
	requests: UploadRequest[];
}

type Reply = { status: number; headers?: Record<string, string>; body?: unknown; raw?: Buffer } | 'hold';

const CORS = {
	'access-control-allow-origin': APP_ORIGIN,
	'access-control-allow-methods': 'GET, POST, HEAD, PATCH, DELETE',
	'access-control-allow-headers':
		'authorization, accept, content-type, idempotency-key, if-match, tus-resumable, upload-length, upload-metadata, upload-offset',
	'access-control-expose-headers': 'location, retry-after, tus-resumable, upload-length, upload-offset',
	vary: 'Origin'
};

function fileEntry(id: string, name: string, kind: 'file' | 'folder', size: number, parentId: string | null) {
	return {
		id,
		name,
		kind,
		size,
		parentId,
		driveId: DRIVE.id,
		etag: `e-${id}`,
		starred: false,
		trashed: false,
		confidential: false,
		createdBy: 'e2e-user',
		createdAt: AT,
		modifiedAt: AT
	};
}

const ROOT = fileEntry(DRIVE.rootId, DRIVE.name, 'folder', 0, null);

const GB = 1024 ** 3;
const USAGE = {
	tenant: { usedBytes: 30 * GB, pendingBytes: 0, limitBytes: 100 * GB, level: 0, plan: 'pro' },
	caller: { usedBytes: 2 * GB, pendingBytes: 0, capBytes: null, level: 0 },
	enforced: true
};

/** A Markdown file whose script and event handler must never run in the preview. */
const HOSTILE_MARKDOWN = '# Release notes\n\n<script>window.__pwned = 1</script>\n\n<img src=x onerror="window.__pwned = 2">\n';
const PIXEL_PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEklEQVR4nGP4z8CAFWEXHbQSACj/P8Fu7N9hAAAAAElFTkSuQmCC';

function preview(id: string, name: string, mimeType: string, content: Buffer) {
	return { file: { ...fileEntry(id, name, 'file', content.length, DRIVE.rootId), mimeType }, content };
}

const PREVIEWS = [
	preview('preview-pdf', 'quarterly.pdf', 'application/pdf', readFileSync(new URL('fixtures/preview.pdf', import.meta.url))),
	preview('preview-md', 'notes.md', 'text/markdown', Buffer.from(HOSTILE_MARKDOWN)),
	preview('preview-png', 'pixel.png', 'image/png', Buffer.from(PIXEL_PNG, 'base64')),
	preview('preview-html', 'page.html', 'text/html', Buffer.from('<script>window.__pwned = 3</script>'))
];

/** `GET /v1/files/{id}` and `/v1/files/{id}/content` of a preview file, or null for any other id. */
function previewFile(id: string | undefined, action: string | undefined): Reply | null {
	const found = PREVIEWS.find((entry) => entry.file.id === id);
	if (!found) return null;
	if (action !== 'content') return { status: 200, body: found.file };
	return { status: 200, headers: { 'content-type': 'application/octet-stream' }, raw: found.content };
}
const files: Array<ReturnType<typeof fileEntry>> = [];
const uploads = new Map<string, Upload>();
const held = new Set<string>();
const publicRequests: Array<{ path: string; authorization: string | null }> = [];
const busyAnswered = new Set<string>();
let nextId = 1;

function problem(status: number, code: string, title: string): Reply {
	return { status, headers: { 'content-type': 'application/problem+json' }, body: { status, code, title } };
}

const notFound = () => problem(404, 'not_found', 'Not found.');

/** `Upload-Metadata`: comma-separated `key base64value` pairs. */
function metadata(header: string | undefined): Record<string, string> {
	const pairs = (header ?? '').split(',').map((pair) => pair.trim().split(' '));
	return Object.fromEntries(pairs.map(([key, value]) => [key, Buffer.from(value ?? '', 'base64').toString()]));
}

async function bodySize(req: IncomingMessage): Promise<number> {
	let size = 0;
	for await (const chunk of req) size += (chunk as Buffer).length;
	return size;
}

function createUpload(req: IncomingMessage, request: UploadRequest): Reply {
	const id = `upload-${nextId++}`;
	const name = metadata(req.headers['upload-metadata'] as string | undefined).name ?? 'unnamed';
	uploads.set(id, { id, length: Number(req.headers['upload-length']), offset: 0, name, requests: [request] });
	return { status: 201, headers: { location: `${API_URL}/v1/uploads/${id}`, 'tus-resumable': '1.0.0' } };
}

async function patchUpload(req: IncomingMessage, upload: Upload): Promise<Reply> {
	if (held.has(upload.name) && upload.offset > 0) return 'hold';
	const size = await bodySize(req);
	if (Number(req.headers['upload-offset']) !== upload.offset) return problem(409, 'offset_mismatch', 'Offset mismatch.');
	const last = upload.offset + size === upload.length;
	if (!last && size % CHUNK_MULTIPLE !== 0) return problem(400, 'invalid_request', 'Bad chunk size.');
	upload.offset += size;
	if (last) files.push(fileEntry(`file-${upload.id}`, upload.name, 'file', upload.length, DRIVE.rootId));
	return { status: 204, headers: { 'upload-offset': String(upload.offset), 'tus-resumable': '1.0.0' } };
}

async function tus(req: IncomingMessage, id: string | undefined, request: UploadRequest): Promise<Reply> {
	if (req.method === 'POST' && !id) return createUpload(req, request);
	const upload = uploads.get(id ?? '');
	if (!upload) return notFound();
	upload.requests.push(request);
	const offsets = { 'upload-offset': String(upload.offset), 'upload-length': String(upload.length) };
	switch (req.method) {
		case 'HEAD':
			return { status: 200, headers: { ...offsets, 'cache-control': 'no-store', 'tus-resumable': '1.0.0' } };
		case 'PATCH':
			return patchUpload(req, upload);
		case 'DELETE':
			uploads.delete(upload.id);
			return { status: 204, headers: { 'tus-resumable': '1.0.0' } };
		default:
			return problem(405, 'invalid_request', 'Method not allowed.');
	}
}

/** The read-only drive endpoints the browser screen calls. */
function read(url: URL): Reply {
	const [, , resource, id, action] = url.pathname.split('/');
	const previewed = resource === 'files' ? previewFile(id, action) : null;
	if (previewed) return previewed;
	const json = (body: unknown): Reply => ({ status: 200, body });
	switch (`${resource}/${id ?? ''}`) {
		case 'drives/':
			return json({ drives: [DRIVE] });
		case `drives/${DRIVE.id}`:
			return json(DRIVE);
		case `files/${ROOT.id}`:
			return json(ROOT);
		case 'files/':
			return url.searchParams.get('parentId') === ROOT.id ? json({ files }) : notFound();
		case 'changes/start-cursor':
			return json({ cursor: 'c0' });
		case 'changes/':
			return json({ changes: [], nextCursor: 'c0' });
		case 'metadata-schemas/':
			return json({ schemas: [] });
		case 'usage/':
			return json(USAGE);
		default: {
			const file = files.find((f) => `files/${f.id}` === `${resource}/${id}`);
			return file ? json(file) : notFound();
		}
	}
}

/** What token `open` resolves to: a folder link with one file, and an open file request. */
const SHARE = {
	node: { id: 'shared-e2e', kind: 'folder', name: 'Shared folder', size: 0, modifiedAt: AT },
	rootId: 'shared-e2e',
	role: 'view',
	children: [{ id: 'shared-file-e2e', kind: 'file', name: 'notes.txt', size: 12, modifiedAt: AT, mimeType: 'text/plain' }]
};
const FILE_REQUEST = { title: 'Tax documents', requireSignIn: false, allowedMimeTypes: [] };

/** `GET /v1/s/{token}` and `GET /v1/r/{token}`: answered by token, see the header comment. */
function publicToken(req: IncomingMessage, url: URL): Reply {
	publicRequests.push({ path: url.pathname, authorization: req.headers.authorization ?? null });
	const [, , scope, token = ''] = url.pathname.split('/');
	const resolved: Reply = { status: 200, body: scope === 's' ? SHARE : FILE_REQUEST };
	if (token === 'open') return resolved;
	if (token === 'gone') return problem(410, 'link_gone', 'Gone.');
	if (!token.startsWith('busy-')) return notFound();
	if (busyAnswered.has(token)) return resolved;
	busyAnswered.add(token);
	const limited = problem(429, 'rate_limited', 'Too many requests.') as Exclude<Reply, 'hold'>;
	return { ...limited, headers: { ...limited.headers, 'retry-after': '1' } };
}

function hooks(req: IncomingMessage, url: URL): Reply {
	const name = url.searchParams.get('name') ?? '';
	if (url.pathname === '/__public') return { status: 200, body: publicRequests };
	if (url.pathname === '/__uploads') return { status: 200, body: [...uploads.values()].filter((u) => u.name === name) };
	if (url.pathname !== '/__hold') return notFound();
	if (req.method === 'PUT') held.add(name);
	else held.delete(name);
	return { status: 204 };
}

async function api(req: IncomingMessage, url: URL): Promise<Reply> {
	const token = /^Bearer (\S+)$/.exec(req.headers.authorization ?? '')?.[1];
	if (!token) return problem(401, 'unauthenticated', 'Sign in.');
	const [, , resource, id] = url.pathname.split('/');
	if (resource !== 'uploads') return req.method === 'GET' ? read(url) : problem(405, 'invalid_request', 'Method not allowed.');
	const offset = req.headers['upload-offset'];
	return tus(req, id, { method: req.method ?? '', offset: offset === undefined ? null : Number(offset), token });
}

function send(res: ServerResponse, reply: Reply): void {
	if (reply === 'hold') return;
	const headers: Record<string, string> = { ...CORS, ...reply.headers };
	if (reply.raw) {
		res.writeHead(reply.status, headers).end(reply.raw);
		return;
	}
	if (reply.body === undefined) {
		res.writeHead(reply.status, headers).end();
		return;
	}
	headers['content-type'] ??= 'application/json';
	res.writeHead(reply.status, headers).end(JSON.stringify(reply.body));
}

async function handle(req: IncomingMessage, res: ServerResponse): Promise<void> {
	const url = new URL(req.url ?? '/', API_URL);
	if (req.method === 'OPTIONS') return send(res, { status: 204 });
	if (/^\/v1\/[sr]\//.test(url.pathname)) return send(res, publicToken(req, url));
	send(res, url.pathname.startsWith('/v1/') ? await api(req, url) : hooks(req, url));
}

createServer((req, res) => {
	handle(req, res).catch((error: unknown) => {
		console.error(error);
		res.writeHead(500).end();
	});
}).listen(API_PORT, '127.0.0.1', () => console.log(`fake API on ${API_URL}`));
