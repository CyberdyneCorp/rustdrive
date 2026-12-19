import { describe, expect, it } from 'vitest';
import { createPublicApiClient, LINK_PASSWORD_HEADER } from '$lib/api/public';
import { createApiFetch } from '../http/apiFetch';
import { ApiError } from '../problem';
import { httpThumbnails, publicThumbnails } from './ThumbnailService';

const API = 'https://api.example.com';

function problem(status: number, code: string): Response {
	return new Response(JSON.stringify({ status, code, title: code }), {
		status,
		headers: { 'content-type': 'application/problem+json' }
	});
}

/** A fetch that records requests and answers each with `respond`. */
function recordingFetch(respond: () => Response) {
	const requests: Request[] = [];
	const fetchFn = async (input: RequestInfo | URL, init?: RequestInit) => {
		requests.push(new Request(input, init));
		return respond();
	};
	return { requests, fetchFn };
}

function signedIn(respond: () => Response) {
	const { requests, fetchFn } = recordingFetch(respond);
	const api = createApiFetch({ baseUrl: API, tokens: { accessToken: async () => 'tok' }, fetch: fetchFn });
	return { requests, service: httpThumbnails(api) };
}

const signal = () => new AbortController().signal;

describe('httpThumbnails', () => {
	it('answers the picture of a 200 as a JPEG, from the file route with the bearer token', async () => {
		const { requests, service } = signedIn(() => new Response('jpeg bytes', { headers: { 'content-type': 'text/html' } }));

		const answer = await service.fetch('file 1', signal());

		expect(requests[0]!.url).toBe(`${API}/v1/files/file%201/thumbnail`);
		expect(requests[0]!.headers.get('authorization')).toBe('Bearer tok');
		expect(answer.kind).toBe('ready');
		const picture = answer.kind === 'ready' ? answer.picture : null;
		expect(picture?.type).toBe('image/jpeg');
		expect(await picture?.text()).toBe('jpeg bytes');
	});

	it('answers pending for a 202, and none for a 404', async () => {
		expect(await signedIn(() => new Response(null, { status: 202, headers: { 'retry-after': '1' } })).service.fetch('f', signal())).toEqual({
			kind: 'pending'
		});
		expect(await signedIn(() => problem(404, 'no_thumbnail')).service.fetch('f', signal())).toEqual({ kind: 'none' });
		expect(await signedIn(() => problem(404, 'not_found')).service.fetch('f', signal())).toEqual({ kind: 'none' });
	});

	it('rejects other failures', async () => {
		await expect(signedIn(() => problem(410, 'content_destroyed')).service.fetch('f', signal())).rejects.toBeInstanceOf(ApiError);
	});

	it('passes the abort signal on', async () => {
		const { requests, service } = signedIn(() => new Response('x'));
		const abort = new AbortController();
		await service.fetch('f', abort.signal);
		abort.abort();
		expect(requests[0]!.signal.aborted).toBe(true);
	});
});

describe('publicThumbnails', () => {
	it('asks the link route for the node, with the link password and no session', async () => {
		const { requests, fetchFn } = recordingFetch(() => new Response('jpeg'));
		const client = createPublicApiClient({ baseUrl: API, fetch: fetchFn });
		const link = { password: undefined as string | undefined };
		const service = publicThumbnails(client.request, { token: () => 'link-token', password: () => link.password });

		await service.fetch('node 1', signal());
		link.password = 'pw';
		const answer = await service.fetch('node 2', signal());

		expect(requests.map((request) => request.url)).toEqual([
			`${API}/v1/s/link-token/thumbnail?nodeId=node+1`,
			`${API}/v1/s/link-token/thumbnail?nodeId=node+2`
		]);
		expect(requests[0]!.headers.get(LINK_PASSWORD_HEADER)).toBeNull();
		expect(requests[1]!.headers.get(LINK_PASSWORD_HEADER)).toBe('pw');
		expect(requests[1]!.headers.get('authorization')).toBeNull();
		expect(answer.kind).toBe('ready');
	});

	it('answers none for a capped link, whose route says no_thumbnail', async () => {
		const { fetchFn } = recordingFetch(() => problem(404, 'no_thumbnail'));
		const client = createPublicApiClient({ baseUrl: API, fetch: fetchFn });
		const service = publicThumbnails(client.request, { token: () => 't', password: () => undefined });

		expect(await service.fetch('n', signal())).toEqual({ kind: 'none' });
	});
});
