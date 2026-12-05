import { QUERY_KEYWORDS, type FilterField } from './types';

/** One completion of the word at the caret. */
export interface Suggestion {
	/** What the list shows, e.g. `label:<name>` or `modified`. */
	label: string;
	/** What replaces the word. */
	insert: string;
	/** A short description. */
	hint: string;
}

/** The completions of the word between `from` and `to` (UTF-16 indexes into the query). */
export interface SuggestionSet {
	from: number;
	to: number;
	items: Suggestion[];
}

/** What the suggestions draw on: the exported fields and the catalog's label names. */
export interface SuggestionSource {
	fields: FilterField[];
	labelNames: string[];
}

export const MAX_SUGGESTIONS = 8;

/** Characters a field, keyword or `label:<name>` term is made of. */
const WORD_CHAR = /[A-Za-z0-9._:-]/;
const LABEL_PREFIX = 'label:';

function wordBounds(query: string, caret: number): { from: number; to: number } {
	let from = caret;
	while (from > 0 && WORD_CHAR.test(query[from - 1]!)) from -= 1;
	let to = caret;
	while (to < query.length && WORD_CHAR.test(query[to]!)) to += 1;
	return { from, to };
}

/** Whether `index` is inside a quoted string; in one, `\` escapes the next character (as the lexer has it). */
function insideQuotes(query: string, index: number): boolean {
	let quoted = false;
	for (let i = 0; i < index; i += 1) {
		if (quoted && query[i] === '\\') i += 1;
		else if (query[i] === '"') quoted = !quoted;
	}
	return quoted;
}

/** What choosing a field inserts: where its term continues, or the name and a space. */
function fieldInsert(field: FilterField): string {
	if (field.syntax.startsWith(LABEL_PREFIX)) return LABEL_PREFIX;
	if (field.syntax.startsWith(`${field.name}.`)) return `${field.name}.`;
	return `${field.name} `;
}

function labelSuggestions(prefix: string, labelNames: string[]): Suggestion[] {
	const wanted = prefix.slice(LABEL_PREFIX.length).toLowerCase();
	return labelNames
		.filter((name) => name.toLowerCase().startsWith(wanted))
		.map((name) => ({ label: `${LABEL_PREFIX}${name}`, insert: `${LABEL_PREFIX}${name} `, hint: 'Label' }));
}

function termSuggestions(prefix: string, fields: FilterField[]): Suggestion[] {
	const lower = prefix.toLowerCase();
	const byField = fields
		.filter((field) => field.name.startsWith(lower))
		.map((field) => ({ label: field.syntax, insert: fieldInsert(field), hint: field.description }));
	const byKeyword = QUERY_KEYWORDS.filter((keyword) => keyword.startsWith(prefix.toUpperCase())).map((keyword) => ({
		label: keyword,
		insert: `${keyword} `,
		hint: 'Keyword'
	}));
	return [...byField, ...byKeyword];
}

/**
 * The completions of the word at `caret` (a UTF-16 index): field names from `x-filter-fields`
 * and the keywords, or label names after `label:`. None inside a quoted value, for an empty
 * word, or once the word is complete.
 */
export function suggest(query: string, caret: number, source: SuggestionSource): SuggestionSet | null {
	const { from, to } = wordBounds(query, caret);
	const prefix = query.slice(from, caret);
	if (prefix === '' || insideQuotes(query, from)) return null;
	const items = prefix.toLowerCase().startsWith(LABEL_PREFIX)
		? labelSuggestions(prefix, source.labelNames)
		: termSuggestions(prefix, source.fields);
	const open = items.filter((item) => item.insert.trimEnd() !== query.slice(from, to)).slice(0, MAX_SUGGESTIONS);
	return open.length > 0 ? { from, to, items: open } : null;
}

/**
 * The query with the word of `set` replaced by `suggestion`, and the caret after it (after the
 * space that ends the term, without doubling one already there).
 */
export function applySuggestion(query: string, set: SuggestionSet, suggestion: Suggestion): { query: string; caret: number } {
	const rest = query.slice(set.to);
	const insert = rest.startsWith(' ') ? suggestion.insert.trimEnd() : suggestion.insert;
	return { query: query.slice(0, set.from) + insert + rest, caret: set.from + suggestion.insert.length };
}

/** The UTF-16 index of a character offset (Unicode code points, as the API counts them). */
export function codeUnitIndex(query: string, offset: number): number {
	return [...query].slice(0, Math.max(0, offset)).join('').length;
}
