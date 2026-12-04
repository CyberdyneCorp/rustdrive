import { describe, expect, it, vi } from 'vitest';
import { createApiFetch } from '$lib/models/http/apiFetch';
import { ApiError } from '$lib/models/problem';
import { createAuthHarness } from '$lib/testing/authHarness';
import { presentError } from '$lib/viewmodels/presentError';
import { LINK_PASSWORD_HEADER, createPublicApiClient, publicApiPath } from './public';
import { presentPublicFailure } from './publicErrors';

const API = 'https://api.example.com';

function recordingFetch(respond: (request: Request) => Response = () => Response.json({ role: 'view' })) {
	const requests: Request[] = [];
	const inits: Array<RequestInit | undefined> = [];
	const fetchFn = async (input: RequestInfo | URL, init?: RequestInit) => {
		const request = new Request(input, init);
		requests.push(request);
		inits.push(init);
		return respond(request);
	};
	return { requests, inits, fetchFn };
}

function problem(status: number, body: object, headers: Record<string, string> = {}) {
	return new Response(JSON.stringify({ status, ...body }), {
		status,
		headers: { 'content-type': 'application/problem+json', ...headers }
	});
}

describe('publicApiPath', () => {
	it('puts the token in one percent-encoded path segment', () => {
		expect(publicApiPath('s', 'abc_-09')).toBe('/v1/s/abc_-09');
		expect(publicApiPath('r', 'a/b?c#d e%', '/uploads')).toBe('/v1/r/a%2Fb%3Fc%23d%20e%25/uploads');
	});

	it.each(['', '.', '..'])('treats %j as an unknown token', (token) => {
		expect(() => publicApiPath('s', token)).toThrow(ApiError);
		try {
			publicApiPath('s', token);
		} catch (error) {
			expect((error as ApiError).status).toBe(404);
		}
	});

	it('encodes a percent-encoded dot as a token, never as a dot segment', () => {
		expect(publicApiPath('s', '%2e')).toBe('/v1/s/%252e');
		expect(publicApiPath('s', '...')).toBe('/v1/s/...');
	});

	it('rejects a subpath that is neither a path nor a query', () => {
		expect(() => publicApiPath('s', 't', 'children')).toThrow(/subpath/);
	});

	it('appends a query after the token', () => {
		expect(publicApiPath('s', 'a/b', '?nodeId=n1')).toBe('/v1/s/a%2Fb?nodeId=n1');
	});
});

describe('createPublicApiClient', () => {
	it('resolves a share link with GET /v1/s/{token}', async () => {
		const { requests, fetchFn } = recordingFetch();
		const client = createPublicApiClient({ baseUrl: API, fetch: fetchFn });

		await expect(client.shareLink('tok')).resolves.toEqual({ role: 'view' });

		expect(requests[0]!.method).toBe('GET');
		expect(requests[0]!.url).toBe(`${API}/v1/s/tok`);
		expect(requests[0]!.headers.get('accept')).toBe('application/json');
		expect(requests[0]!.headers.has(LINK_PASSWORD_HEADER)).toBe(false);
	});

	it('sends only the documented query parameters, whatever else the options object holds', async () => {
		const { requests, fetchFn } = recordingFetch(() => Response.json({}, { status: 201 }));
		const client = createPublicApiClient({ baseUrl: API, fetch: fetchFn });
		const page = { pageToken: 'p2', password: 'hunter2', secret: 'x' };
		const upload = { name: 'a.txt', note: 'x' };

		await client.shareLink('tok', page);
		await client.uploadToFileRequest('tok', upload, new Blob(['hello']));

		expect(requests[0]!.url).toBe(`${API}/v1/s/tok?pageToken=p2`);
		expect(requests[1]!.url).toBe(`${API}/v1/r/tok/uploads?name=a.txt`);
	});

	it('opens a node of a password-protected link, with the password only in its header', async () => {
		const { requests, fetchFn } = recordingFetch();
		const client = createPublicApiClient({ baseUrl: API, fetch: fetchFn });

		await client.shareLink('tok', { nodeId: 'n1', pageSize: 50, password: 'hunter2' });

		const sent = requests[0]!;
		expect(sent.url).toBe(`${API}/v1/s/tok?nodeId=n1&pageSize=50`);
		expect(sent.headers.get(LINK_PASSWORD_HEADER)).toBe('hunter2');
		expect(sent.headers.get('accept')).toBe('application/json');
		expect(sent.headers.has('authorization')).toBe(false);
	});

	it('uploads a file to a request as its raw bytes, named in the query', async () => {
		const receipt = { id: 'u1', size: 5, receivedAt: '2026-12-04T10:00:00Z' };
		const { requests, fetchFn } = recordingFetch(() => Response.json(receipt, { status: 201 }));
		const client = createPublicApiClient({ baseUrl: API, fetch: fetchFn });

		await expect(
			client.uploadToFileRequest('tok', { name: 'a b.txt', uploaderName: 'Dana' }, new Blob(['hello']))
		).resolves.toEqual(receipt);

		const sent = requests[0]!;
		expect(sent.method).toBe('POST');
		expect(sent.url).toBe(`${API}/v1/r/tok/uploads?name=a+b.txt&uploaderName=Dana`);
		expect(sent.headers.get('content-type')).toBe('application/octet-stream');
		expect(sent.headers.has('authorization')).toBe(false);
		await expect(sent.text()).resolves.toBe('hello');
	});

	it('loads a file request with GET /v1/r/{token}, the token URL-encoded', async () => {
		const { requests, fetchFn } = recordingFetch(() => Response.json({ title: 'Receipts' }));
		const client = createPublicApiClient({ baseUrl: API, fetch: fetchFn });

		await expect(client.fileRequest('a b/../c')).resolves.toEqual({ title: 'Receipts' });

		expect(requests[0]!.url).toBe(`${API}/v1/r/a%20b%2F..%2Fc`);
	});

	it('never sends an Authorization header, even one the caller passes', async () => {
		const { requests, inits, fetchFn } = recordingFetch(() => new Response(null, { status: 204 }));
		const client = createPublicApiClient({ baseUrl: API, fetch: fetchFn });

		await client.request('r', 'tok', '/uploads', {
			method: 'POST',
			headers: { Authorization: 'Bearer leaked', 'Tus-Resumable': '1.0.0' }
		});

		expect(requests[0]!.url).toBe(`${API}/v1/r/tok/uploads`);
		expect(requests[0]!.headers.has('authorization')).toBe(false);
		expect(requests[0]!.headers.get('tus-resumable')).toBe('1.0.0');
		expect(inits[0]!.credentials).toBe('omit');
	});

	it('sends no token while a user is signed in, and never asks the auth service for one', async () => {
		const harness = createAuthHarness();
		await harness.signIn();
		const accessToken = vi.spyOn(harness.auth, 'accessToken');
		const { requests, fetchFn } = recordingFetch();
		const signedIn = createApiFetch({ baseUrl: API, tokens: harness.auth, fetch: fetchFn });
		const client = createPublicApiClient({ baseUrl: API, fetch: fetchFn });

		await signedIn('/v1/drives');
		await client.shareLink('tok');
		await client.fileRequest('tok');

		// The signed-in API fetch does send the token, so there is one to leak.
		expect(requests[0]!.headers.get('authorization')).toMatch(/^Bearer \S+$/);
		expect(accessToken).toHaveBeenCalledOnce();
		for (const request of requests.slice(1)) expect(request.headers.has('authorization')).toBe(false);
	});

	it('rejects an unusable token without a request', async () => {
		const { requests, fetchFn } = recordingFetch();
		const client = createPublicApiClient({ baseUrl: API, fetch: fetchFn });

		await expect(client.shareLink('..')).rejects.toMatchObject({ status: 404 });
		expect(requests).toHaveLength(0);
	});

	it('maps a problem+json 410 to an ApiError with its code', async () => {
		const { fetchFn } = recordingFetch(() => problem(410, { title: 'Link gone', code: 'link_gone' }));
		const client = createPublicApiClient({ baseUrl: API, fetch: fetchFn });

		const error = await client.shareLink('tok').catch((e: unknown) => e);

		expect(error).toBeInstanceOf(ApiError);
		expect(error).toMatchObject({ status: 410, problem: { code: 'link_gone', title: 'Link gone' } });
	});

	it('keeps Retry-After of a 429', async () => {
		const { fetchFn } = recordingFetch(() =>
			problem(429, { title: 'Slow down', code: 'rate_limited' }, { 'retry-after': '30' })
		);
		const client = createPublicApiClient({ baseUrl: API, fetch: fetchFn });

		await expect(client.fileRequest('tok')).rejects.toMatchObject({ status: 429, retryAfterSeconds: 30 });
	});

	it('passes a network failure through as the fetch TypeError', async () => {
		const client = createPublicApiClient({
			baseUrl: API,
			fetch: () => Promise.reject(new TypeError('Failed to fetch'))
		});

		await expect(client.shareLink('tok')).rejects.toBeInstanceOf(TypeError);
	});
});

describe('presentPublicFailure', () => {
	async function failureOf(scope: 's' | 'r', response: Response) {
		const client = createPublicApiClient({ baseUrl: API, fetch: async () => response });
		const error = await client.request(scope, 'tok').catch((e: unknown) => e);
		return presentPublicFailure(scope, presentError(error));
	}

	it('shows one fixed message for an unknown token, whatever the server said', async () => {
		const failure = await failureOf('s', problem(404, { title: 'No such link abc', code: 'not_found' }));

		expect(failure).toMatchObject({ kind: 'not-found', retryable: false });
		expect(failure.title).toMatch(/does not exist/);
		expect(failure.title).not.toContain('abc');
	});

	it('says a gone link or request is no longer available, with no retry', async () => {
		const link = await failureOf('s', problem(410, { title: 'Gone', code: 'link_gone' }));
		const request = await failureOf('r', problem(410, { title: 'Gone', code: 'link_gone' }));

		expect(link).toMatchObject({ kind: 'gone', retryable: false });
		expect(link.title).toMatch(/no longer available/);
		expect(request).toMatchObject({ kind: 'gone', retryable: false });
		expect(request.title).toMatch(/closed or has expired/);
	});

	it('offers a retry after a 429, after its Retry-After delay', async () => {
		const failure = await failureOf(
			'r',
			problem(429, { title: 'Slow', code: 'rate_limited' }, { 'retry-after': '12' })
		);

		expect(failure).toMatchObject({ kind: 'rate-limited', retryable: true, retryAfterSeconds: 12 });
	});

	it('keeps the presenter title for any other failure', async () => {
		const failure = await failureOf('s', problem(503, { title: 'Try later', code: 'unavailable' }));

		expect(failure).toMatchObject({ kind: 'other', title: 'Try later', retryable: true });
	});
});
