import { describe, expect, it } from 'vitest';
import { SessionExpiredError, type TokenSource } from '../auth/AuthService';
import { ApiError } from '../problem';
import { apiUrl, createApiFetch } from './apiFetch';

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
});

describe('apiUrl', () => {
	it('resolves a rooted path against the API origin', () => {
		expect(apiUrl('https://api.example.com', '/v1/drives?x=1').href).toBe('https://api.example.com/v1/drives?x=1');
	});
});
