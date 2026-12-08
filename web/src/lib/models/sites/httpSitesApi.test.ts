import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { createApiFetch } from '../http/apiFetch';
import { ApiError } from '../problem';
import { httpSitesApi, SITE_PAGE_SIZE } from './httpSitesApi';

interface Sent {
	path: string;
	method: string;
	body?: unknown;
}

const SITE = {
	id: 's1',
	folderId: 'f1',
	slug: 'blog',
	target: 'rustdrive',
	state: 'published',
	url: 'https://blog.sites.localhost',
	fileCount: 3,
	spaFallback: false,
	listings: false,
	publishedBy: 'ada',
	publishedAt: '2026-12-06T10:00:00Z'
};

/** An ApiFetch that records requests and answers them in order with `bodies` (the last repeats). */
function recordingApi(...bodies: unknown[]) {
	const sent: Sent[] = [];
	const api: ApiFetch = async (path, init) => {
		sent.push({
			path,
			method: init?.method ?? 'GET',
			body: typeof init?.body === 'string' ? JSON.parse(init.body) : undefined
		});
		const body = bodies[Math.min(sent.length - 1, bodies.length - 1)];
		return new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' } });
	};
	return { api, sent };
}

describe('httpSitesApi', () => {
	it('previews without a token and publishes with the preview token', async () => {
		const preview = { target: 'rustdrive', slug: 'blog', confirmationToken: 'tok' };
		const { api, sent } = recordingApi(preview, SITE);
		const sites = httpSitesApi(api);
		const request = { target: 'rustdrive' as const, slug: 'blog', spaFallback: true };

		expect(await sites.preview('f/1', request)).toEqual(preview);
		expect(await sites.publish('f1', request, 'tok')).toEqual(SITE);
		expect(sent).toEqual([
			{ path: '/v1/folders/f%2F1/site', method: 'POST', body: request },
			{ path: '/v1/folders/f1/site', method: 'POST', body: { ...request, confirmationToken: 'tok' } }
		]);
	});

	it('reads and unpublishes the folder site', async () => {
		const unpublished = { site: { ...SITE, state: 'unpublished' }, notice: 'Stops within 60 seconds.' };
		const { api, sent } = recordingApi(SITE, unpublished);
		const sites = httpSitesApi(api);

		expect(await sites.get('f1')).toEqual(SITE);
		expect(await sites.unpublish('f1')).toEqual(unpublished);
		expect(sent).toEqual([
			{ path: '/v1/folders/f1/site', method: 'GET' },
			{ path: '/v1/folders/f1/site', method: 'DELETE' }
		]);
	});

	it('lists one page at a time', async () => {
		const { api, sent } = recordingApi({ sites: [SITE], nextPageToken: 'p2' }, { sites: [], nextPageToken: null });
		const sites = httpSitesApi(api);

		expect(await sites.list()).toEqual({ sites: [SITE], nextPageToken: 'p2' });
		expect(await sites.list('p2')).toEqual({ sites: [], nextPageToken: undefined });
		expect(sent.map((s) => s.path)).toEqual([`/v1/sites?pageSize=${SITE_PAGE_SIZE}`, `/v1/sites?pageSize=${SITE_PAGE_SIZE}&pageToken=p2`]);
	});

	it('rejects with the server problem', async () => {
		const problem = { status: 409, code: 'confirmation_invalid', title: 'The confirmation token is invalid.' };
		const fetchFn: typeof fetch = async () =>
			new Response(JSON.stringify(problem), { status: 409, headers: { 'content-type': 'application/problem+json' } });
		const api = createApiFetch({ baseUrl: 'https://api.example', tokens: { accessToken: async () => 'at' }, fetch: fetchFn });

		const failure = await httpSitesApi(api)
			.publish('f1', { target: 'rustdrive', slug: 'blog' }, 'old')
			.catch((error: unknown) => error);
		expect(failure).toBeInstanceOf(ApiError);
		expect((failure as ApiError).problem.code).toBe('confirmation_invalid');
	});
});
