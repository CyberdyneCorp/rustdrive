import { describe, expect, it } from 'vitest';
import { SessionExpiredError, type TokenSource } from '../auth/AuthService';
import { ApiError } from '../problem';
import { apiUrl, CONSISTENCY_HEADER, ConsistencyToken, createApiFetch } from './apiFetch';

class FakeTokens implements TokenSource {
	calls: Array<{ forceRefresh?: boolean }> = [];
	#generation = 1;
	expired = false;

	async accessToken(options: { forceRefresh?: boolean } = {}): Promise<string> {
		this.calls.push(options);
		if (this.expired) throw new SessionExpiredError();
		if (options.forceRefresh) this.#generation += 1;
		return `token-${this.#generation}`;
	}
}

function recordingFetch(respond: (request: Request) => Response) {
	const requests: Request[] = [];
	const fetchFn = async (input: RequestInfo | URL, init?: RequestInit) => {
		const request = new Request(input, init);
		requests.push(request);
		return respond(request);
	};
	return { requests, fetchFn };
}

describe('createApiFetch', () => {
	it('sends the access token as a bearer token to the API base URL', async () => {
		const tokens = new FakeTokens();
		const { requests, fetchFn } = recordingFetch(() => new Response('{}', { status: 200 }));
		const api = createApiFetch({ baseUrl: 'https://api.example.com', tokens, fetch: fetchFn });

		await api('/v1/drives', { headers: { Accept: 'application/json' } });

		expect(requests[0]!.url).toBe('https://api.example.com/v1/drives');
		expect(requests[0]!.headers.get('authorization')).toBe('Bearer token-1');
		expect(requests[0]!.headers.get('accept')).toBe('application/json');
	});

	it('renews the token once after a 401 and retries', async () => {
		const tokens = new FakeTokens();
		const { requests, fetchFn } = recordingFetch((request) =>
			request.headers.get('authorization') === 'Bearer token-1'
				? new Response(null, { status: 401 })
				: new Response('{}', { status: 200 })
		);
		const api = createApiFetch({ baseUrl: 'https://api.example.com', tokens, fetch: fetchFn });

		const response = await api('/v1/drives');

		expect(response.status).toBe(200);
		expect(requests).toHaveLength(2);
		expect(tokens.calls).toEqual([{}, { forceRefresh: true }]);
	});

	it('throws an ApiError for a problem response', async () => {
		const tokens = new FakeTokens();
		const { fetchFn } = recordingFetch(
			() =>
				new Response(JSON.stringify({ title: 'Not found', status: 404, code: 'not_found' }), {
					status: 404,
					headers: { 'content-type': 'application/problem+json' }
				})
		);
		const api = createApiFetch({ baseUrl: 'https://api.example.com', tokens, fetch: fetchFn });

		const error = await api('/v1/files/x').catch((e: unknown) => e);
		expect(error).toBeInstanceOf(ApiError);
		expect((error as ApiError).problem.code).toBe('not_found');
	});

	it('throws an ApiError when the retry after 401 is rejected too', async () => {
		const tokens = new FakeTokens();
		const { fetchFn } = recordingFetch(() => new Response(null, { status: 401 }));
		const api = createApiFetch({ baseUrl: 'https://api.example.com', tokens, fetch: fetchFn });

		await expect(api('/v1/drives')).rejects.toMatchObject({ status: 401 });
	});

	it('does not call the API without a session', async () => {
		const tokens = new FakeTokens();
		tokens.expired = true;
		const { requests, fetchFn } = recordingFetch(() => new Response(null, { status: 200 }));
		const api = createApiFetch({ baseUrl: 'https://api.example.com', tokens, fetch: fetchFn });

		await expect(api('/v1/drives')).rejects.toBeInstanceOf(SessionExpiredError);
		expect(requests).toHaveLength(0);
	});

	it.each(['https://evil.example/x', '//evil.example/x', '/\\evil.example/x', 'v1/drives', ''])(
		'refuses the path %j without fetching a token or sending a request',
		async (path) => {
			const tokens = new FakeTokens();
			const { requests, fetchFn } = recordingFetch(() => new Response('{}', { status: 200 }));
			const api = createApiFetch({ baseUrl: 'https://api.example.com', tokens, fetch: fetchFn });

			await expect(api(path)).rejects.toThrow(/same-origin path/);
			expect(requests).toHaveLength(0);
			expect(tokens.calls).toHaveLength(0);
		}
	);

	it('does not replay a stream body after a 401', async () => {
		const tokens = new FakeTokens();
		const sent: RequestInit[] = [];
		const fetchFn = async (_input: RequestInfo | URL, init?: RequestInit) => {
			sent.push(init!);
			return new Response(null, { status: 401 });
		};
		const api = createApiFetch({ baseUrl: 'https://api.example.com', tokens, fetch: fetchFn });
		const body = new ReadableStream({ start: (controller) => controller.close() });

		await expect(api('/v1/uploads', { method: 'PUT', body })).rejects.toMatchObject({ status: 401 });
		expect(sent).toHaveLength(1);
		expect(tokens.calls).toEqual([{}]);
	});

	it('renews the token and replays a string body after a 401', async () => {
		const tokens = new FakeTokens();
		const { requests, fetchFn } = recordingFetch((request) =>
			request.headers.get('authorization') === 'Bearer token-1'
				? new Response(null, { status: 401 })
				: new Response('{}', { status: 200 })
		);
		const api = createApiFetch({ baseUrl: 'https://api.example.com', tokens, fetch: fetchFn });

		await api('/v1/uploads', { method: 'PUT', body: 'data' });

		expect(requests).toHaveLength(2);
		expect(await requests[1]!.text()).toBe('data');
	});

	it('echoes the greatest consistency token received on every later request', async () => {
		const tokens = new FakeTokens();
		const answers: Array<{ status: number; token?: string }> = [
			{ status: 201, token: '0/10' },
			{ status: 200 },
			{ status: 201, token: '0/5' },
			{ status: 404, token: '1/0' },
			{ status: 200, token: 'not-a-position' },
			{ status: 200 }
		];
		const { requests, fetchFn } = recordingFetch(() => {
			const { status, token } = answers.shift()!;
			const headers = token === undefined ? undefined : { [CONSISTENCY_HEADER]: token };
			return new Response(status === 404 ? null : '{}', { status, headers });
		});
		const api = createApiFetch({ baseUrl: 'https://api.example.com', tokens, fetch: fetchFn });

		for (let i = 0; i < 6; i += 1) await api('/v1/files').catch(() => undefined);

		const sent = requests.map((r) => r.headers.get(CONSISTENCY_HEADER));
		// An older token does not replace a later one; an error response's token still counts.
		expect(sent).toEqual([null, '0/10', '0/10', '0/10', '1/0', '1/0']);
	});

	it('sends no consistency token when the server never sends one', async () => {
		const tokens = new FakeTokens();
		const { requests, fetchFn } = recordingFetch(() => new Response('{}', { status: 200 }));
		const api = createApiFetch({ baseUrl: 'https://api.example.com', tokens, fetch: fetchFn });

		await api('/v1/files', { method: 'POST', body: '{}' });
		await api('/v1/files');

		expect(requests.map((r) => r.headers.has(CONSISTENCY_HEADER))).toEqual([false, false]);
	});
});

describe('ConsistencyToken', () => {
	it('compares both halves of a WAL position', () => {
		const token = new ConsistencyToken();
		const respond = (value: string) =>
			token.observe(new Response(null, { headers: { [CONSISTENCY_HEADER]: value } }));
		respond('1/FFFFFFFF');
		respond('0/FFFFFFFF');
		respond('1/1');
		expect(token.current).toBe('1/FFFFFFFF');
		respond('2/0');
		expect(token.current).toBe('2/0');
	});

	it('echoes the epoch form and lets a later placement win whatever its position', () => {
		const token = new ConsistencyToken();
		const respond = (value: string) =>
			token.observe(new Response(null, { headers: { [CONSISTENCY_HEADER]: value } }));
		// A phase-7 token (no epoch) is epoch 1.
		respond('16/B374D848');
		expect(token.current).toBe('16/B374D848');
		respond('e1:16/B374D849');
		expect(token.current).toBe('e1:16/B374D849');
		// After a move the new shard's positions may be lower; the later epoch still wins.
		respond('e2:0/5');
		expect(token.current).toBe('e2:0/5');
		respond('e1:FFFFFFFF/FFFFFFFF');
		respond('FFFFFFFF/FFFFFFFF');
		expect(token.current).toBe('e2:0/5');
		respond('e2:0/6');
		expect(token.current).toBe('e2:0/6');
	});

	it('ignores malformed tokens', () => {
		const token = new ConsistencyToken();
		for (const bad of ['e0:0/1', 'e01:0/1', 'e:0/1', '2:0/1', 'e1:', 'e1:e1:0/1', 'e9223372036854775808:0/1', 'E2:0/1']) {
			token.offer(bad);
		}
		expect(token.current).toBeNull();
		token.offer('e9223372036854775807:0/1');
		expect(token.current).toBe('e9223372036854775807:0/1');
	});
});

describe('apiUrl', () => {
	it('resolves a rooted path against the API origin', () => {
		expect(apiUrl('https://api.example.com', '/v1/drives?x=1').href).toBe('https://api.example.com/v1/drives?x=1');
	});
});
