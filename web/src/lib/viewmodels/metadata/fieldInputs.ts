import type { JsonValue } from '$lib/models/json';
import type { FieldDescriptor, ListItemKind } from './schemaFields';

/**
 * What a form input holds for a field: always text. Enums hold the option's JSON key, booleans
 * `true`, `false` or empty, lists one item per line, JSON fields the JSON text. Empty means absent.
 */
export function toInput(field: FieldDescriptor, value: JsonValue | undefined): string {
	if (value === undefined) return '';
	switch (field.kind) {
		case 'string':
		case 'date':
			return String(value);
		case 'list':
			return Array.isArray(value) ? value.map(String).join('\n') : '';
		case 'json':
			return JSON.stringify(value, null, 2);
		default:
			return JSON.stringify(value);
	}
}

/** A parsed input: the value (undefined for absent), or why the input is not valid. */
export type Parsed = { value: JsonValue | undefined; error?: undefined } | { value?: undefined; error: string };

/** An RFC 3339 full date, as `format: date` asserts it. */
export const DATE = /^\d{4}-\d{2}-\d{2}$/;

function parseNumber(input: string, integer: boolean): Parsed {
	const value = Number(input);
	if (input === '' || !Number.isFinite(value)) return { error: 'Enter a number.' };
	if (integer && !Number.isInteger(value)) return { error: 'Enter a whole number.' };
	return { value };
}

function checkRange(field: FieldDescriptor, value: number): Parsed {
	if (field.minimum !== undefined && value < field.minimum) return { error: `Enter at least ${field.minimum}.` };
	if (field.maximum !== undefined && value > field.maximum) return { error: `Enter at most ${field.maximum}.` };
	return { value };
}

function checkLength(field: FieldDescriptor, value: string): Parsed {
	const length = [...value].length;
	if (field.minLength !== undefined && length < field.minLength) return { error: `Enter at least ${field.minLength} characters.` };
	if (field.maxLength !== undefined && length > field.maxLength) return { error: `Enter at most ${field.maxLength} characters.` };
	return { value };
}

function parseItem(kind: ListItemKind, line: string): Parsed {
	return kind === 'string' ? { value: line } : parseNumber(line, kind === 'integer');
}

function parseList(field: FieldDescriptor, input: string): Parsed {
	const kind = field.itemKind ?? 'string';
	const items: JsonValue[] = [];
	for (const line of input.split('\n').map((l) => l.trim()).filter((l) => l !== '')) {
		const item = parseItem(kind, line);
		if (item.error !== undefined) return { error: kind === 'integer' ? 'Enter one whole number per line.' : 'Enter one number per line.' };
		items.push(item.value ?? line);
	}
	return { value: items };
}

function parseJson(input: string): Parsed {
	try {
		return { value: JSON.parse(input) as JsonValue };
	} catch {
		return { error: 'Enter valid JSON.' };
	}
}

/** The value of a non-empty input for `field`, checked against the schema's simple constraints. */
function parsePresent(field: FieldDescriptor, input: string): Parsed {
	switch (field.kind) {
		case 'string':
			return checkLength(field, input);
		case 'date':
			return DATE.test(input) ? { value: input } : { error: 'Enter a date as YYYY-MM-DD.' };
		case 'number':
		case 'integer': {
			const parsed = parseNumber(input.trim(), field.kind === 'integer');
			return parsed.error === undefined ? checkRange(field, parsed.value as number) : parsed;
		}
		case 'boolean':
			return { value: input === 'true' };
		case 'list':
			return parseList(field, input);
		default:
			// Enums hold their option's JSON key; JSON fields their text.
			return parseJson(input);
	}
}

/** Parses a leaf field's input; an empty input is absent, which a required field refuses. */
export function parseInput(field: FieldDescriptor, input: string): Parsed {
	if (input.trim() === '') return field.required ? { error: 'Required.' } : { value: undefined };
	return parsePresent(field, input);
}
