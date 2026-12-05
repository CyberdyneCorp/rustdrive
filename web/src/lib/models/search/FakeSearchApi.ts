import type { Page } from '../drive/types';
import { pageOfItems } from '../fakeRules';
import type { Label } from '../labels/types';
import type { SearchApi } from './SearchApi';
import {
	DEFAULT_SEARCH_PAGE_SIZE,
	InvalidQueryError,
	MAX_QUERY_CHARS,
	MAX_SEARCH_PAGE_SIZE,
	type FilterField,
	type FilterValueType,
	type SearchItem,
	type SearchRequest
} from './types';

function field(name: string, value: FilterValueType, operators: string[], syntax = name): FilterField {
	return { name, syntax, value, operators, description: `The ${name} field`, example: `${syntax}` };
}

const COMPARE = ['=', '!=', '<', '<=', '>', '>='];

/** A subset of the filter language's fields, as `x-filter-fields` exports them. */
export const FAKE_FILTER_FIELDS: FilterField[] = [
	field('name', 'string', ['=', '!=', '~', 'in']),
	field('mime', 'string', ['=', '!=', '~', 'in']),
	field('modified', 'datetime', COMPARE),
	field('size', 'number', COMPARE),
	field('label', 'flag', [], 'label:<name>'),
	field('starred', 'flag', []),
	field('trashed', 'flag', []),
	field('metadata', 'json', [...COMPARE, 'in', 'exists'], 'metadata.<namespace>.<key path>')
];

/** The first quoted literal of `q`, lowercased, or null. */
function firstLiteral(q: string): string | null {
	return /"([^"]*)"/.exec(q)?.[1]?.toLowerCase() ?? null;
}

/** Whether `q` has a `trashed` term (outside quotes), which lets trashed files match (C9). */
export function mentionsTrashed(q: string): boolean {
	return /\btrashed\b/i.test(q.replace(/"[^"]*"/g, '""'));
}

/** By default a file matches when its name contains the query's first quoted literal. */
export function nameContainsLiteral(file: SearchItem, q: string): boolean {
	const literal = firstLiteral(q);
	return literal === null || file.name.toLowerCase().includes(literal);
}

/** The offset of a parenthesis without a partner (outside quotes), or null. */
export function unbalancedParenthesis(q: string): number | null {
	const open: number[] = [];
	let quoted = false;
	for (const [index, char] of [...q].entries()) {
		if (char === '"') quoted = !quoted;
		if (quoted) continue;
		if (char === '(') open.push(index);
		if (char === ')' && open.pop() === undefined) return index;
	}
	return open.at(-1) ?? null;
}

function compare(a: SearchItem, b: SearchItem, orderBy: NonNullable<SearchRequest['orderBy']>): number {
	switch (orderBy) {
		case 'name':
			return a.name.localeCompare(b.name);
		case 'size':
			return a.size - b.size;
		case 'createdTime':
			return a.createdAt.localeCompare(b.createdAt);
		default:
			return a.modifiedAt.localeCompare(b.modifiedAt);
	}
}

/**
 * Search over a list of files. It does not implement the filter language: it rejects empty and
 * over-long queries and unbalanced parentheses with InvalidQueryError at the server's offsets,
 * leaves out trashed files unless `q` has a `trashed` term (as the server does; the term's value is
 * left to `match`), and keeps the files `match` accepts (`nameContainsLiteral` by default).
 * Every request is recorded, so tests can check the page token and ordering they sent.
 */
export class FakeSearchApi implements SearchApi {
	files: SearchItem[] = [];
	/** Labels by file id, returned with `withLabels`. */
	readonly labels = new Map<string, Label[]>();
	match: (file: SearchItem, q: string) => boolean = nameContainsLiteral;
	fields: FilterField[] = FAKE_FILTER_FIELDS;
	readonly requests: SearchRequest[] = [];

	async search(request: SearchRequest): Promise<Page<SearchItem>> {
		this.requests.push(request);
		const { q, orderBy = 'modifiedTime', descending = true, withLabels = false } = request;
		this.#check(q);
		const pageSize = Math.min(request.pageSize ?? DEFAULT_SEARCH_PAGE_SIZE, MAX_SEARCH_PAGE_SIZE);
		const withTrashed = mentionsTrashed(q);
		const found = this.files
			.filter((file) => (withTrashed || !file.trashed) && this.match(file, q))
			.sort((a, b) => (descending ? -1 : 1) * compare(a, b, orderBy) || a.id.localeCompare(b.id))
			.map((file) => (withLabels ? { ...file, labels: this.labels.get(file.id) ?? [] } : file));
		return pageOfItems(found, pageSize, request.pageToken);
	}

	async filterFields(): Promise<FilterField[]> {
		return this.fields;
	}

	#check(q: string): void {
		if (q.trim() === '') throw new InvalidQueryError(0, { title: 'The query is empty.' });
		if (q.length > MAX_QUERY_CHARS) throw new InvalidQueryError(MAX_QUERY_CHARS, { title: 'The query is too long.' });
		const offset = unbalancedParenthesis(q);
		if (offset !== null) throw new InvalidQueryError(offset, { title: 'Unbalanced parenthesis.' });
	}
}
