import { describe, expect, it } from 'vitest';
import type { SearchItem } from './types';
import { FakeSearchApi, mentionsTrashed, unbalancedParenthesis } from './FakeSearchApi';
import { InvalidQueryError, MAX_QUERY_CHARS } from './types';

function file(id: string, name: string, modifiedAt: string, trashed = false): SearchItem {
	return {
		id,
		name,
		kind: 'file',
		size: 1,
		driveId: 'd',
		parentId: 'root',
		etag: id,
		starred: false,
		trashed,
		confidential: false,
		createdBy: 'ada',
		createdAt: modifiedAt,
		modifiedAt
	};
}

describe('unbalancedParenthesis', () => {
	it('points at the unclosed or unopened parenthesis, ignoring quoted ones', () => {
		expect(unbalancedParenthesis('label:finance AND (name ~ "q4"')).toBe(18);
		expect(unbalancedParenthesis('a = "x" )')).toBe(8);
		expect(unbalancedParenthesis('name = "(" AND (a OR b)')).toBeNull();
	});
});

describe('FakeSearchApi', () => {
	it('keeps matching, untrashed files, newest first by default, with labels on request', async () => {
		const api = new FakeSearchApi();
		api.files = [
			file('a', 'Q4 report.pdf', '2026-10-01T00:00:00Z'),
			file('b', 'q4 notes.txt', '2026-11-01T00:00:00Z'),
			file('c', 'Q4 old.pdf', '2026-09-01T00:00:00Z', true),
			file('d', 'budget.xlsx', '2026-12-01T00:00:00Z')
		];
		const finance = { id: 'l1', name: 'finance', color: '#2e7d32', createdBy: 'ada', createdAt: '2026-01-01T00:00:00Z' };
		api.labels.set('a', [finance]);

		const page = await api.search({ q: 'name ~ "q4"', withLabels: true, pageSize: 1 });

		expect(page.items.map((f) => f.id)).toEqual(['b']);
		expect(page.items[0]!.labels).toEqual([]);
		const next = await api.search({ q: 'name ~ "q4"', withLabels: true, pageSize: 1, pageToken: page.nextPageToken });
		expect(next).toEqual({ items: [{ ...api.files[0], labels: [finance] }] });
		expect((await api.search({ q: 'name ~ "q4"', orderBy: 'name', descending: false })).items.map((f) => f.id)).toEqual(['b', 'a']);
	});

	it('keeps trashed files only when the query has a trashed term', async () => {
		const api = new FakeSearchApi();
		api.files = [file('a', 'Q4 report.pdf', '2026-10-01T00:00:00Z'), file('c', 'Q4 old.pdf', '2026-09-01T00:00:00Z', true)];
		api.match = (f, q) => !/trashed = true/.test(q) || f.trashed;

		const ids = async (q: string) => (await api.search({ q })).items.map((f) => f.id);

		expect(await ids('name ~ "q4"')).toEqual(['a']);
		expect(await ids('name ~ "q4" AND trashed = true')).toEqual(['c']);
		expect(await ids('name ~ "trashed"')).toEqual(['a']);
		expect(mentionsTrashed('name = "trashed" AND TRASHED = false')).toBe(true);
	});

	it('rejects bad queries with the offset', async () => {
		const api = new FakeSearchApi();

		const error = await api.search({ q: 'label:finance AND (' }).catch((e: unknown) => e);
		expect(error).toBeInstanceOf(InvalidQueryError);
		expect(error).toMatchObject({ status: 400, offset: 18, problem: { code: 'invalid_query' } });
		await expect(api.search({ q: ' ' })).rejects.toMatchObject({ offset: 0 });
		await expect(api.search({ q: 'x'.repeat(MAX_QUERY_CHARS + 1) })).rejects.toMatchObject({ offset: MAX_QUERY_CHARS });
		expect((await api.filterFields()).map((f) => f.name)).toContain('metadata');
	});
});
