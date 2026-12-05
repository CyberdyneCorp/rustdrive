import { describe, expect, it } from 'vitest';
import type { DriveFile } from '$lib/models/drive/types';
import { FakeLabelsApi } from '$lib/models/labels/FakeLabelsApi';
import { ApiError } from '$lib/models/problem';
import { FakeSearchApi } from '$lib/models/search/FakeSearchApi';
import { InvalidQueryError } from '$lib/models/search/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { SearchVM } from './SearchVM.svelte';

function file(id: string, name: string, modifiedAt: string, driveId = 'd1'): DriveFile {
	return {
		id,
		name,
		kind: 'file',
		size: 1,
		driveId,
		parentId: 'root',
		etag: id,
		starred: false,
		trashed: false,
		confidential: false,
		createdBy: 'ada',
		createdAt: modifiedAt,
		modifiedAt
	};
}

async function setup() {
	const search = new FakeSearchApi();
	search.files = [
		file('a', 'Q4 report.pdf', '2026-10-01T00:00:00Z'),
		file('b', 'q4 notes.txt', '2026-11-01T00:00:00Z', 'd2'),
		file('c', 'budget.xlsx', '2026-12-01T00:00:00Z')
	];
	const labels = new FakeLabelsApi();
	const finance = await labels.createLabel({ name: 'finance', color: '#2e7d32' });
	search.labels.set('a', [finance]);
	const vm = new SearchVM({ search, labels, timers: new FakeTimers() });
	return { search, labels, finance, vm };
}

async function run(vm: SearchVM, query: string) {
	vm.input(query, query.length);
	await vm.submit();
}

describe('SearchVM', () => {
	it('shows matches from every drive with their labels, newest first', async () => {
		const { vm, search, finance } = await setup();

		await run(vm, 'name ~ "q4"');

		expect(vm.active).toBe(true);
		expect(vm.shown).toBe('name ~ "q4"');
		expect(vm.items.map((f) => [f.id, f.driveId])).toEqual([
			['b', 'd2'],
			['a', 'd1']
		]);
		expect(vm.items[1]!.labels).toEqual([finance]);
		expect(search.requests[0]).toMatchObject({ orderBy: 'modifiedTime', descending: true, withLabels: true });
	});

	it('marks the offset of a rejected query and shows the API message', async () => {
		const { vm } = await setup();

		await run(vm, 'label:finance AND (');

		expect(vm.queryError).toEqual({
			message: 'Unbalanced parenthesis.',
			index: 18,
			before: 'label:finance AND ',
			at: '(',
			after: ''
		});
		expect(vm.active).toBe(false);
		expect(vm.errors.error).toBeNull();
	});

	it('marks the end of the query, and counts the offset in characters, not UTF-16 units', async () => {
		const { vm, search } = await setup();
		search.search = async () => {
			throw new InvalidQueryError(14, { detail: 'expected a value' });
		};

		await run(vm, 'name = "😀" AND');
		expect(vm.queryError).toMatchObject({ message: 'expected a value', index: 15, before: 'name = "😀" AND', at: '' });

		await run(vm, 'name = "😀" AND x');
		expect(vm.queryError).toMatchObject({ index: 15, at: ' ', after: 'x' });
	});

	it('keeps the shown results when a new query is rejected, and clears the mark on typing', async () => {
		const { vm } = await setup();
		await run(vm, 'name ~ "q4"');

		await run(vm, '(name ~ "q4"');
		expect(vm.queryError?.index).toBe(0);
		expect(vm.items).toHaveLength(2);

		vm.input('name ~ "q4"', 11);
		expect(vm.queryError).toBeNull();
	});

	it('does not mark a rejection once the box holds another query', async () => {
		const { vm, search } = await setup();
		let reject!: (error: unknown) => void;
		search.search = () => new Promise((_, r) => (reject = r));

		vm.input('a AND (', 7);
		const pending = vm.submit();
		vm.input('a AND (b)', 9);
		reject(new InvalidQueryError(6));
		await pending;

		expect(vm.queryError).toBeNull();
	});

	it('shows other failures in the error panel', async () => {
		const { vm, search } = await setup();
		search.search = async () => {
			throw new ApiError({ status: 503, title: 'Authorization is unavailable.', code: 'unavailable' });
		};

		await run(vm, 'starred');

		expect(vm.errors.error).toMatchObject({ status: 503, retryable: true });
		expect(vm.queryError).toBeNull();
		expect(vm.loading).toBe(false);
	});

	it('shows the results when a failed first search is retried', async () => {
		const { vm, search } = await setup();
		const real = search.search.bind(search);
		search.search = () => Promise.reject(new ApiError({ status: 503, title: 'Unavailable', code: 'unavailable' }));
		await run(vm, 'name ~ "q4"');
		expect(vm.active).toBe(false);

		search.search = real;
		await vm.errors.retry();

		expect(vm.errors.error).toBeNull();
		expect(vm.active).toBe(true);
		expect(vm.items.map((f) => f.id)).toEqual(['b', 'a']);
	});

	it('appends the page when a failed load more is retried', async () => {
		const { vm, search } = await setup();
		search.match = () => true;
		const real = search.search.bind(search);
		const paged: FakeSearchApi['search'] = (request) => real({ ...request, pageSize: 2 });
		search.search = paged;
		await run(vm, 'starred');
		search.search = () => Promise.reject(new ApiError({ status: 503, title: 'Unavailable', code: 'unavailable' }));
		await vm.loadMore();
		expect(vm.items.map((f) => f.id)).toEqual(['c', 'b']);
		expect(vm.loading).toBe(false);

		search.search = paged;
		await vm.errors.retry();

		expect(vm.items.map((f) => f.id)).toEqual(['c', 'b', 'a']);
		expect(vm.nextPageToken).toBeUndefined();
	});

	it('loads the next page once when load more is asked for twice', async () => {
		const { vm, search } = await setup();
		search.match = () => true;
		const real = search.search.bind(search);
		search.search = (request) => real({ ...request, pageSize: 2 });
		await run(vm, 'starred');

		await Promise.all([vm.loadMore(), vm.loadMore()]);

		expect(search.requests.filter((r) => r.pageToken === '2')).toHaveLength(1);
		expect(vm.items.map((f) => f.id)).toEqual(['c', 'b', 'a']);
	});

	it('reruns the search after a change to a result succeeded, not after a failed one', async () => {
		const { vm, search } = await setup();
		await run(vm, 'name ~ "q4"');
		const sent = search.requests.length;

		expect(await vm.afterChange(Promise.resolve(false))).toBe(false);
		expect(search.requests).toHaveLength(sent);

		search.files = search.files.filter((f) => f.id !== 'a');
		expect(await vm.afterChange(Promise.resolve(true))).toBe(true);
		expect(search.requests).toHaveLength(sent + 1);
		expect(vm.items.map((f) => f.id)).toEqual(['b']);
	});

	it('pages by token and shows no count', async () => {
		const { vm, search } = await setup();
		search.match = () => true;
		const real = search.search.bind(search);
		search.search = (request) => real({ ...request, pageSize: 2 });
		await run(vm, 'starred');

		expect(vm.items.map((f) => f.id)).toEqual(['c', 'b']);
		expect(vm.nextPageToken).toBe('2');
		await vm.loadMore();
		expect(search.requests[1]).toMatchObject({ q: 'starred', pageToken: '2' });
		expect(vm.items.map((f) => f.id)).toEqual(['c', 'b', 'a']);
		expect(vm.nextPageToken).toBeUndefined();
		expect(vm).not.toHaveProperty('total');
	});

	it('restarts from the first page when the order changes', async () => {
		const { vm, search } = await setup();
		await run(vm, 'name ~ "q4"');

		await vm.sortBy('name');
		expect(vm.sort).toEqual({ orderBy: 'name', descending: false });
		expect(search.requests.at(-1)).toMatchObject({ orderBy: 'name', descending: false, pageToken: undefined });
		expect(vm.items.map((f) => f.id)).toEqual(['b', 'a']);

		await vm.sortBy('name');
		expect(vm.sort.descending).toBe(true);
		await vm.sortBy('size');
		expect(vm.sort).toEqual({ orderBy: 'size', descending: true });
	});

	it('goes back to the folder on clear or an empty query, dropping late answers', async () => {
		const { vm, search } = await setup();
		await run(vm, 'name ~ "q4"');

		await run(vm, '   ');
		expect(vm.active).toBe(false);
		expect(vm.items).toEqual([]);

		let resolve!: () => void;
		const gate = new Promise<void>((r) => (resolve = r));
		const real = search.search.bind(search);
		search.search = async (request) => {
			await gate;
			return real(request);
		};
		vm.input('name ~ "q4"', 11);
		const pending = vm.submit();
		vm.clear();
		resolve();
		await pending;
		expect(vm.active).toBe(false);
	});

	it('suggests fields from x-filter-fields and label names from the catalog', async () => {
		const { vm } = await setup();
		await vm.load();

		vm.input('mod', 3);
		expect(vm.suggestions?.items.map((s) => s.label)).toEqual(['modified']);

		vm.input('starred AND label:fi', 20);
		expect(vm.suggestions?.items.map((s) => s.insert)).toEqual(['label:finance ']);
		vm.choose(vm.suggestions!.items[0]!);
		expect(vm.query).toBe('starred AND label:finance ');
		expect(vm.caret).toBe(26);
		expect(vm.suggestions).toBeNull();
	});

	it('moves through suggestions with the arrow keys, takes one with Enter and closes with Escape', async () => {
		const { vm } = await setup();
		await vm.load();

		vm.input('s', 1);
		expect(vm.key('ArrowDown')).toBe(true);
		expect(vm.key('ArrowDown')).toBe(true);
		expect(vm.highlighted).toBe(1);
		expect(vm.key('ArrowDown')).toBe(true);
		expect(vm.highlighted).toBe(0);
		expect(vm.key('ArrowUp')).toBe(true);
		expect(vm.highlighted).toBe(1);
		expect(vm.key('Enter')).toBe(true);
		expect(vm.query).toBe('starred ');

		vm.input('starred AND s', 13);
		expect(vm.key('Enter')).toBe(false);
		expect(vm.key('Escape')).toBe(true);
		expect(vm.suggestions).toBeNull();
		expect(vm.key('ArrowDown')).toBe(false);
	});

	it('still searches when the suggestions cannot be loaded', async () => {
		const { vm, search, labels } = await setup();
		search.filterFields = () => Promise.reject(new TypeError('offline'));
		labels.listLabels = () => Promise.reject(new TypeError('offline'));

		await vm.load();
		vm.input('mod', 3);
		expect(vm.suggestions).toBeNull();
		expect(vm.errors.error).toBeNull();
		await vm.submit();
		expect(vm.active).toBe(true);
	});

	it('tries to load the suggestions again after a failed load', async () => {
		const { vm, search } = await setup();
		const fields = search.filterFields.bind(search);
		search.filterFields = () => Promise.reject(new TypeError('offline'));
		await vm.load();
		vm.input('mod', 3);
		expect(vm.suggestions).toBeNull();

		search.filterFields = fields;
		await vm.load();
		vm.input('mod', 3);
		expect(vm.suggestions?.items.map((s) => s.label)).toEqual(['modified']);

		search.filterFields = () => Promise.reject(new TypeError('not called again'));
		await vm.load();
		vm.input('mod', 3);
		expect(vm.suggestions?.items).toHaveLength(1);
	});
});
