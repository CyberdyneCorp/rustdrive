import { describe, expect, it } from 'vitest';
import openapi from '../../../../../openapi/rustdrive.json';
import { FIELDS_WITH_LABELS } from '../drive/types';
import { createApiFetch } from '../http/apiFetch';
import { ApiError } from '../problem';
import { httpSearchApi } from './httpSearchApi';
import { suggest } from './suggest';
import { InvalidQueryError } from './types';

/** An ApiFetch (the real one) over a fetch that answers with `respond` and records the URLs. */
function apiAnswering(respond: (url: URL) => Response) {
	const urls: URL[] = [];
	const api = createApiFetch({
		baseUrl: 'https://api.example',
		tokens: { accessToken: async () => 'token' },
		fetch: async (input) => {
			const url = new URL(String(input));
			urls.push(url);
			return respond(url);
		}
	});
	return { api, urls };
}

const json = (body: unknown, status = 200) =>
	new Response(JSON.stringify(body), {
		status,
		headers: { 'content-type': status === 200 ? 'application/json' : 'application/problem+json' }
	});

describe('httpSearchApi', () => {
	it('searches with q, the order, the page token and the labels expansion', async () => {
		const { api, urls } = apiAnswering(() => json({ files: [{ id: 'f1' }], nextPageToken: 'n2' }));

		const page = await httpSearchApi(api).search({
			q: 'label:finance AND name ~ "q4"',
			orderBy: 'createdTime',
			descending: false,
			pageSize: 20,
			pageToken: 'n1',
			withLabels: true
		});

		expect(page).toEqual({ items: [{ id: 'f1' }], nextPageToken: 'n2' });
		const params = Object.fromEntries(urls[0]!.searchParams);
		expect(urls[0]!.pathname).toBe('/v1/files');
		expect(params).toEqual({
			q: 'label:finance AND name ~ "q4"',
			orderBy: 'createdTime',
			descending: 'false',
			pageSize: '20',
			pageToken: 'n1',
			fields: FIELDS_WITH_LABELS
		});
	});

	it('sends no fields without labels, and ends on a null page token', async () => {
		const { api, urls } = apiAnswering(() => json({ files: [], nextPageToken: null }));

		expect(await httpSearchApi(api).search({ q: 'starred' })).toEqual({ items: [] });
		expect(urls[0]!.searchParams.has('fields')).toBe(false);
	});

	it('turns a 400 invalid_query into InvalidQueryError with the offset and message', async () => {
		const problem = { title: 'The query is not valid.', status: 400, code: 'invalid_query', detail: 'unclosed `(`', offset: 18 };
		const { api } = apiAnswering(() => json(problem, 400));

		const error = await httpSearchApi(api)
			.search({ q: 'label:finance AND (' })
			.catch((e: unknown) => e);

		expect(error).toBeInstanceOf(InvalidQueryError);
		expect(error).toMatchObject({ offset: 18, status: 400, problem: { detail: 'unclosed `(`' } });
	});

	it('passes other failures through', async () => {
		const { api } = apiAnswering(() => json({ title: 'Unavailable', status: 503, code: 'unavailable' }, 503));

		const error = await httpSearchApi(api)
			.search({ q: 'starred' })
			.catch((e: unknown) => e);

		expect(error).toBeInstanceOf(ApiError);
		expect(error).not.toBeInstanceOf(InvalidQueryError);
	});

	it("reads the filter fields from the served OpenAPI document's x-filter-fields, once", async () => {
		const { api, urls } = apiAnswering(() => json(openapi));
		const search = httpSearchApi(api);

		const fields = await search.filterFields();
		await search.filterFields();

		expect(urls.map((url) => url.pathname)).toEqual(['/openapi.json']);
		expect(fields.map((f) => f.name)).toEqual(openapi['x-filter-fields'].fields.map((f) => f.name));
		expect(fields.find((f) => f.name === 'label')).toMatchObject({ syntax: 'label:<name>', value: 'flag' });
		// The exported catalog drives suggestions as is.
		expect(suggest('mo', 2, { fields, labelNames: [] })?.items.map((s) => s.insert)).toEqual(['modified ']);
		expect(suggest('meta', 4, { fields, labelNames: [] })?.items.map((s) => s.insert)).toEqual(['metadata.']);
	});

	it('loads the fields again after a failure', async () => {
		let fail = true;
		const { api } = apiAnswering(() => (fail ? json({ title: 'Down', status: 503 }, 503) : json(openapi)));
		const search = httpSearchApi(api);

		await expect(search.filterFields()).rejects.toBeInstanceOf(ApiError);
		fail = false;
		expect((await search.filterFields()).length).toBeGreaterThan(0);
	});
});
