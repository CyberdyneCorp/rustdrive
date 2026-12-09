import { describe, expect, it } from 'vitest';
import type { TokenSource } from '../auth/AuthService';
import { CONSISTENCY_HEADER, ConsistencyToken, createApiFetch } from '../http/apiFetch';
import { ApiError } from '../problem';
import { ChangeFeed } from './ChangeFeed';
import { httpChangesApi } from './ChangesApi';

const tokens: TokenSource = { accessToken: async () => 'token-1' };

function setup(respond: () => Response) {
	const requests: Request[] = [];
	const fetchFn = async (input: RequestInfo | URL, init?: RequestInit) => {
		requests.push(new Request(input, init));
		return respond();
	};
	const api = httpChangesApi(createApiFetch({ baseUrl: 'https://api.example.com', tokens, fetch: fetchFn }));
	return { api, requests };
}

describe('httpChangesApi.watch', () => {
	it('opens the stream with the bearer token and the cursor as Last-Event-ID', async () => {
		const { api, requests } = setup(
			() => new Response('retry: 2000\n\n', { status: 200, headers: { 'content-type': 'text/event-stream' } })
		);

		const body = await api.watch!('cur-7', new AbortController().signal);

		const request = requests[0]!;
		expect(request.url).toBe('https://api.example.com/v1/changes/watch');
		expect(request.headers.get('authorization')).toBe('Bearer token-1');
		expect(request.headers.get('last-event-id')).toBe('cur-7');
		expect(request.headers.get('accept')).toBe('text/event-stream');
		expect(request.cache).toBe('no-store');
		expect(await new Response(body).text()).toBe('retry: 2000\n\n');
	});

	it('passes a stream token to the shared token, so the next request (a reloaded listing) sends it', async () => {
		const requests: Request[] = [];
		const fetchFn = async (input: RequestInfo | URL, init?: RequestInit) => {
			requests.push(new Request(input, init));
			return new Response('{}', { status: 200 });
		};
		const consistency = new ConsistencyToken();
		const fetchApi = createApiFetch({ baseUrl: 'https://api.example.com', tokens, fetch: fetchFn, consistency });
		const api = httpChangesApi(fetchApi, consistency);

		api.observeConsistency!('0/7');
		api.observeConsistency!('not-a-position');
		await fetchApi('/v1/files?parentId=p');

		expect(requests[0]!.headers.get(CONSISTENCY_HEADER)).toBe('0/7');
	});

	it('makes the app feed (di.ts builds it over this API) stream rather than poll', () => {
		const { api } = setup(() => new Response(''));
		expect(new ChangeFeed(api).transport).toBe('stream');
	});

	it('rejects an expired cursor with 410 cursor_expired before reading', async () => {
		const problem = { title: 'Cursor expired', status: 410, code: 'cursor_expired' };
		const { api } = setup(
			() => new Response(JSON.stringify(problem), { status: 410, headers: { 'content-type': 'application/problem+json' } })
		);

		const error = await api.watch!('old', new AbortController().signal).catch((e: unknown) => e);

		expect(error).toBeInstanceOf(ApiError);
		expect((error as ApiError).problem.code).toBe('cursor_expired');
	});

	it('rejects a 200 that is not an event stream', async () => {
		const { api } = setup(() => new Response('<html></html>', { status: 200, headers: { 'content-type': 'text/html' } }));

		await expect(api.watch!('c', new AbortController().signal)).rejects.toBeInstanceOf(TypeError);
	});
});
