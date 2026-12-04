/**
 * Serves FakePyloros over HTTP for the Playwright suite. Run by playwright.config.ts with
 * `node tests/e2e/fake-issuer.ts` (Node strips the types).
 *
 * Besides the OAuth endpoints it exposes `GET /__tokens`, every token issued so far, so a spec can
 * check that none of them reached browser storage.
 */
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { FakePyloros } from '../../src/lib/testing/fakePyloros.ts';
import { APP_ORIGIN, CLIENT_ID, HOSTILE_NAME, ISSUER, ISSUER_PORT } from './env.ts';

const pyloros = new FakePyloros({
	issuer: ISSUER,
	clientId: CLIENT_ID,
	redirectUris: [`${APP_ORIGIN}/auth/callback`],
	user: { sub: 'e2e-user', name: HOSTILE_NAME, email: 'e2e@example.com' }
});

const CORS = {
	'access-control-allow-origin': APP_ORIGIN,
	'access-control-allow-methods': 'GET, POST',
	'access-control-allow-headers': 'content-type, accept, dpop',
	vary: 'Origin'
};

async function toRequest(req: IncomingMessage): Promise<Request> {
	const chunks: Buffer[] = [];
	for await (const chunk of req) chunks.push(chunk as Buffer);
	const body = chunks.length > 0 ? Buffer.concat(chunks) : undefined;
	const headers = new Headers();
	for (const [name, value] of Object.entries(req.headers)) {
		if (typeof value === 'string') headers.set(name, value);
	}
	return new Request(new URL(req.url ?? '/', ISSUER), { method: req.method, headers, body });
}

async function send(res: ServerResponse, response: Response): Promise<void> {
	res.writeHead(response.status, { ...Object.fromEntries(response.headers), ...CORS });
	res.end(Buffer.from(await response.arrayBuffer()));
}

async function handle(req: IncomingMessage, res: ServerResponse): Promise<void> {
	if (req.method === 'OPTIONS') return send(res, new Response(null, { status: 204 }));
	if (req.url === '/__tokens') return send(res, Response.json(pyloros.issuedTokens));
	return send(res, await pyloros.handle(await toRequest(req)));
}

createServer((req, res) => {
	handle(req, res).catch((error: unknown) => {
		console.error(error);
		res.writeHead(500).end();
	});
}).listen(ISSUER_PORT, '127.0.0.1', () => console.log(`fake issuer on ${ISSUER}`));
