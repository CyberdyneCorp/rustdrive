import { describe, expect, it } from 'vitest';
import { ApiError, apiErrorFromResponse, parseRetryAfter } from './problem';

const NOW = Date.parse('2026-12-04T12:00:00Z');

function problemResponse(status: number, body: unknown, headers: Record<string, string> = {}): Response {
	return new Response(JSON.stringify(body), {
		status,
		headers: { 'content-type': 'application/problem+json', ...headers }
	});
}

describe('parseRetryAfter', () => {
	it('reads delta-seconds', () => {
		expect(parseRetryAfter('120', NOW)).toBe(120);
		expect(parseRetryAfter(' 0 ', NOW)).toBe(0);
	});

	it('reads an HTTP date relative to now', () => {
		expect(parseRetryAfter('Fri, 04 Dec 2026 12:00:30 GMT', NOW)).toBe(30);
		expect(parseRetryAfter('Fri, 04 Dec 2026 11:00:00 GMT', NOW)).toBe(0);
	});

	it('ignores a missing or invalid header', () => {
		expect(parseRetryAfter(null, NOW)).toBeUndefined();
		expect(parseRetryAfter('', NOW)).toBeUndefined();
		expect(parseRetryAfter('soon', NOW)).toBeUndefined();
		expect(parseRetryAfter('-5', NOW)).toBeUndefined();
	});
});

describe('apiErrorFromResponse', () => {
	it('parses a problem+json body', async () => {
		const error = await apiErrorFromResponse(
			problemResponse(409, {
				type: 'about:blank',
				title: 'An item with this name already exists',
				status: 409,
				code: 'name_conflict',
				detail: 'internal detail'
			}),
			NOW
		);

		expect(error).toBeInstanceOf(ApiError);
		expect(error.status).toBe(409);
		expect(error.problem).toMatchObject({ title: 'An item with this name already exists', code: 'name_conflict' });
		expect(error.retryAfterSeconds).toBeUndefined();
	});

	it('keeps the offset of an invalid query, when it is a non-negative integer', async () => {
		const body = { title: 'The query is not valid.', status: 400, code: 'invalid_query', detail: 'unclosed parenthesis' };
		const read = async (offset: unknown) => (await apiErrorFromResponse(problemResponse(400, { ...body, offset }), NOW)).problem;

		expect(await read(18)).toMatchObject({ code: 'invalid_query', detail: 'unclosed parenthesis', offset: 18 });
		expect((await read(-1)).offset).toBeUndefined();
		expect((await read('3')).offset).toBeUndefined();
		expect((await read(1.5)).offset).toBeUndefined();
	});

	it('reads Retry-After on a 503', async () => {
		const error = await apiErrorFromResponse(
			problemResponse(503, { title: 'Role claims missing', status: 503, code: 'role_claims_missing' }, { 'retry-after': '7' }),
			NOW
		);
		expect(error.retryAfterSeconds).toBe(7);
	});

	it('keeps the body with its extension members', async () => {
		const violations = [{ pointer: '/status', message: 'not one of draft, signed' }];
		const error = await apiErrorFromResponse(
			problemResponse(422, { title: 'Invalid', status: 422, code: 'schema_violation', violations }),
			NOW
		);
		expect(error.body).toMatchObject({ code: 'schema_violation', violations });

		const list = new Response('[1]', { status: 400, headers: { 'content-type': 'application/json' } });
		expect((await apiErrorFromResponse(list, NOW)).body).toEqual({});
	});

	it('keeps the users of an invalid_mention problem, and only a list of strings', async () => {
		const body = { title: 'Some mentioned users cannot read this file.', status: 422, code: 'invalid_mention' };
		const error = await apiErrorFromResponse(problemResponse(422, { ...body, users: ['grace'] }), NOW);
		expect(error.problem.users).toEqual(['grace']);

		const odd = await apiErrorFromResponse(problemResponse(422, { ...body, users: [1] }), NOW);
		expect(odd.problem).not.toHaveProperty('users');
	});

	it('takes the status from the response, not the body', async () => {
		const error = await apiErrorFromResponse(problemResponse(404, { title: 'Not found', status: 200 }), NOW);
		expect(error.status).toBe(404);
	});

	it('falls back to a generic title for non-problem bodies', async () => {
		const html = new Response('<h1>Bad gateway</h1>', { status: 502, headers: { 'content-type': 'text/html' } });
		expect((await apiErrorFromResponse(html, NOW)).problem.title).toBe('The server ran into a problem.');

		const empty = new Response(null, { status: 403 });
		expect((await apiErrorFromResponse(empty, NOW)).problem.title).toBe('You do not have permission to do that.');

		const broken = new Response('{', { status: 400, headers: { 'content-type': 'application/json' } });
		expect((await apiErrorFromResponse(broken, NOW)).problem.title).toBe('The request was not valid.');

		const teapot = new Response(null, { status: 418 });
		expect((await apiErrorFromResponse(teapot, NOW)).problem.title).toBe('The request failed.');
	});

	it('ignores a blank title', async () => {
		const error = await apiErrorFromResponse(problemResponse(503, { title: '  ', status: 503 }), NOW);
		expect(error.problem.title).toBe('The service is temporarily unavailable.');
	});
});
