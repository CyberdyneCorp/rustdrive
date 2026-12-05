import { describe, expect, it } from 'vitest';
import { FAKE_FILTER_FIELDS } from './FakeSearchApi';
import { applySuggestion, codeUnitIndex, MAX_SUGGESTIONS, suggest, type SuggestionSource } from './suggest';

const SOURCE: SuggestionSource = { fields: FAKE_FILTER_FIELDS, labelNames: ['finance', 'Final', 'legal'] };

const inserts = (query: string, caret = query.length) => suggest(query, caret, SOURCE)?.items.map((s) => s.insert) ?? [];

describe('suggest', () => {
	it('completes field names and keywords from the word at the caret', () => {
		expect(inserts('mo')).toEqual(['modified ']);
		expect(inserts('name ~ "q4" a')).toEqual(['AND ']);
		expect(inserts('s')).toEqual(['size ', 'starred ']);
		expect(inserts('N')).toEqual(['name ', 'NOT ']);
	});

	it('continues terms that have more syntax: label: and metadata.', () => {
		expect(inserts('lab')).toEqual(['label:']);
		expect(inserts('me')).toEqual(['metadata.']);
		expect(inserts('m')).toEqual(['mime ', 'modified ', 'metadata.']);
	});

	it('offers catalog label names after label:, ignoring case', () => {
		expect(inserts('label:fin')).toEqual(['label:finance ', 'label:Final ']);
		expect(inserts('starred AND LABEL:le')).toEqual(['label:legal ']);
		expect(suggest('label:', 6, SOURCE)?.items).toHaveLength(3);
	});

	it('offers nothing inside quotes, for no word, for an unknown prefix, or for a finished word', () => {
		expect(suggest('name = "mo', 10, SOURCE)).toBeNull();
		expect(suggest('name ', 5, SOURCE)).toBeNull();
		expect(suggest('zzz', 3, SOURCE)).toBeNull();
		expect(suggest('size', 4, SOURCE)).toBeNull();
	});

	it('reads escaped quotes and backslashes in a value as the lexer does', () => {
		expect(inserts(String.raw`name = "a\"b" AND mo`)).toEqual(['modified ']);
		expect(inserts(String.raw`name = "a\\" AND mo`)).toEqual(['modified ']);
		expect(inserts(String.raw`name = "a\" mo`)).toEqual([]);
	});

	it('uses the word around the caret and caps the list', () => {
		const set = suggest('si AND x', 1, SOURCE)!;
		expect(set).toMatchObject({ from: 0, to: 2 });
		const many: SuggestionSource = { fields: [], labelNames: Array.from({ length: 20 }, (_, i) => `l${i}`) };
		expect(suggest('label:l', 7, many)?.items).toHaveLength(MAX_SUGGESTIONS);
	});

	it('replaces the whole word and puts the caret after the insertion', () => {
		const query = 'starred AND mo OR trashed';
		const set = suggest(query, 14, SOURCE)!;
		expect(applySuggestion(query, set, set.items[0]!)).toEqual({ query: 'starred AND modified OR trashed', caret: 21 });
		const atEnd = suggest('size > 1 AND sta', 16, SOURCE)!;
		expect(applySuggestion('size > 1 AND sta', atEnd, atEnd.items[0]!)).toEqual({ query: 'size > 1 AND starred ', caret: 21 });
	});
});

describe('codeUnitIndex', () => {
	it('maps the API code-point offset to a string index', () => {
		expect(codeUnitIndex('name ~ "x"', 7)).toBe(7);
		// 😀 is one code point but two UTF-16 units.
		expect(codeUnitIndex('name = "😀" AND (', 15)).toBe(16);
		expect(codeUnitIndex('ab', 10)).toBe(2);
		expect(codeUnitIndex('ab', -1)).toBe(0);
	});
});
