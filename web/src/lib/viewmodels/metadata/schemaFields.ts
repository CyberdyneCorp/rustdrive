import { isJsonObject, type JsonObject, type JsonValue } from '$lib/models/json';
import { DATE } from './fieldInputs';

/**
 * How a JSON Schema property is edited (design D-3.6): strings, dates, numbers, integers,
 * booleans, enums, lists of primitives and nested objects to depth 2 get their own input; anything
 * else (compositions, arrays of objects, deeper objects, values that do not fit) is a JSON field.
 */
export type FieldKind = 'string' | 'date' | 'number' | 'integer' | 'boolean' | 'enum' | 'list' | 'object' | 'json';

/** The primitive item types a `list` field edits, one item per line. */
export type ListItemKind = 'string' | 'number' | 'integer';

export interface EnumOption {
	/** The option's value, JSON-encoded: what the select's input holds. */
	key: string;
	label: string;
}

export interface FieldDescriptor {
	/** RFC 6901 JSON Pointer into the document, such as `/party/name`. */
	pointer: string;
	key: string;
	/** The schema's `title`, or the key. */
	label: string;
	description?: string;
	kind: FieldKind;
	required: boolean;
	/** `enum` fields: the allowed values in schema order. */
	options: EnumOption[];
	/** `list` fields: what each item is. */
	itemKind?: ListItemKind;
	minimum?: number;
	maximum?: number;
	minLength?: number;
	maxLength?: number;
	/** `object` fields: the nested fields. */
	children: FieldDescriptor[];
}

/** Objects nest at most this deep in a generated form; a deeper object is a JSON field. */
const MAX_OBJECT_DEPTH = 2;
/** Local `$ref` chains longer than this (or cyclic ones) make the property a JSON field. */
const MAX_REF_HOPS = 8;

/** Escapes a key for a JSON Pointer segment (RFC 6901). */
export function pointerSegment(key: string): string {
	return key.replace(/~/g, '~0').replace(/\//g, '~1');
}

function unescapeSegment(segment: string): string {
	return segment.replace(/~1/g, '/').replace(/~0/g, '~');
}

/** The subschema a local `$ref` (`#/$defs/party`) names, or undefined for any other reference. */
function lookup(root: JsonObject, ref: string): JsonObject | undefined {
	if (!ref.startsWith('#')) return undefined;
	let node: JsonValue | undefined = root;
	for (const segment of ref.slice(1).split('/').slice(1)) {
		node = isJsonObject(node) ? node[unescapeSegment(segment)] : undefined;
	}
	return isJsonObject(node) ? node : undefined;
}

/** Follows local `$ref`s; undefined when one cannot be followed. */
function resolve(root: JsonObject, schema: JsonValue | undefined): JsonObject | undefined {
	let current = isJsonObject(schema) ? schema : undefined;
	for (let hop = 0; current && typeof current.$ref === 'string'; hop++) {
		if (hop === MAX_REF_HOPS) return undefined;
		current = lookup(root, current.$ref);
	}
	return current;
}

/** The single non-null `type`, or undefined for none or several. */
function typeOf(schema: JsonObject): string | undefined {
	const type = schema.type;
	if (typeof type === 'string') return type;
	if (!Array.isArray(type)) return undefined;
	const named = type.filter((t) => t !== 'null');
	return named.length === 1 && typeof named[0] === 'string' ? named[0] : undefined;
}

function listItemKind(root: JsonObject, schema: JsonObject): ListItemKind | undefined {
	const items = resolve(root, schema.items);
	if (!items || items.enum !== undefined) return undefined;
	const type = typeOf(items);
	return type === 'string' || type === 'number' || type === 'integer' ? type : undefined;
}

function isComposite(schema: JsonObject): boolean {
	return ['oneOf', 'anyOf', 'allOf', 'not', 'if'].some((keyword) => schema[keyword] !== undefined);
}

/** The kind of a resolved subschema at `depth` (0 for the document's own properties). */
function kindOf(root: JsonObject, schema: JsonObject, depth: number): FieldKind {
	if (isComposite(schema)) return 'json';
	if (Array.isArray(schema.enum)) return 'enum';
	const type = typeOf(schema);
	switch (type) {
		case 'string':
			return schema.format === 'date' ? 'date' : 'string';
		case 'number':
		case 'integer':
		case 'boolean':
			return type;
		case 'array':
			return listItemKind(root, schema) ? 'list' : 'json';
		case 'object':
			return depth < MAX_OBJECT_DEPTH && isJsonObject(schema.properties) ? 'object' : 'json';
		default:
			return 'json';
	}
}

const numberOr = (value: JsonValue | undefined) => (typeof value === 'number' ? value : undefined);

function enumOptions(schema: JsonObject): EnumOption[] {
	const values = Array.isArray(schema.enum) ? schema.enum : [];
	return values.map((value) => ({ key: JSON.stringify(value), label: typeof value === 'string' ? value : JSON.stringify(value) }));
}

function requiredKeys(schema: JsonObject): Set<string> {
	const required = Array.isArray(schema.required) ? schema.required : [];
	return new Set(required.filter((key): key is string => typeof key === 'string'));
}

function describeField(root: JsonObject, parent: string, key: string, raw: JsonValue, required: boolean, depth: number): FieldDescriptor {
	const schema = resolve(root, raw) ?? {};
	const kind = kindOf(root, schema, depth);
	const pointer = `${parent}/${pointerSegment(key)}`;
	return {
		pointer,
		key,
		label: typeof schema.title === 'string' ? schema.title : key,
		description: typeof schema.description === 'string' ? schema.description : undefined,
		kind,
		required,
		options: kind === 'enum' ? enumOptions(schema) : [],
		itemKind: kind === 'list' ? listItemKind(root, schema) : undefined,
		minimum: numberOr(schema.minimum),
		maximum: numberOr(schema.maximum),
		minLength: numberOr(schema.minLength),
		maxLength: numberOr(schema.maxLength),
		children: kind === 'object' ? describeProperties(root, schema, pointer, depth + 1) : []
	};
}

function describeProperties(root: JsonObject, schema: JsonObject, pointer: string, depth: number): FieldDescriptor[] {
	const properties = isJsonObject(schema.properties) ? schema.properties : {};
	const required = requiredKeys(schema);
	return Object.entries(properties).map(([key, raw]) => describeField(root, pointer, key, raw, required.has(key), depth));
}

/**
 * The form fields of a namespace's JSON Schema, in property order; null when the schema does not
 * describe an object by its `properties` (or composes the document), so the JSON editor is used.
 */
export function schemaFields(schema: JsonObject): FieldDescriptor[] | null {
	const document = resolve(schema, schema);
	if (!document || isComposite(document) || !isJsonObject(document.properties)) return null;
	const type = typeOf(document);
	if (type !== undefined && type !== 'object') return null;
	return describeProperties(schema, document, '', 0);
}

/** An input that is blank reads as absent, so a blank string cannot be shown in a text input. */
const isShownText = (value: JsonValue) => typeof value === 'string' && value.trim() !== '';

/** A list input is one trimmed, non-empty item per line. */
const isShownLine = (item: JsonValue) => typeof item !== 'string' || (item !== '' && item === item.trim() && !item.includes('\n'));

/** An empty list reads back as absent, and only items one line shows exactly survive the round trip. */
function fitsList(field: FieldDescriptor, value: JsonValue): boolean {
	if (!Array.isArray(value) || value.length === 0) return false;
	return value.every((item) => fitsKind(field.itemKind ?? 'string', item) && isShownLine(item));
}

function fitsKind(kind: FieldKind | ListItemKind, value: JsonValue): boolean {
	switch (kind) {
		case 'string':
			return isShownText(value);
		case 'date':
			return typeof value === 'string' && DATE.test(value);
		case 'number':
			return typeof value === 'number';
		case 'integer':
			return Number.isInteger(value);
		case 'boolean':
			return typeof value === 'boolean';
		case 'object':
			return isJsonObject(value);
		default:
			return true;
	}
}

function fits(field: FieldDescriptor, value: JsonValue): boolean {
	if (field.kind === 'enum') return field.options.some((option) => option.key === JSON.stringify(value));
	if (field.kind === 'list') return fitsList(field, value);
	return fitsKind(field.kind, value);
}

/**
 * The fields adjusted to a stored document: a value its field cannot show exactly (written before
 * the schema changed, a blank string, an empty list, a list item with surrounding spaces or a line
 * break) turns that field into a JSON field, so editing another field never changes it.
 */
export function fitFields(fields: FieldDescriptor[], doc: JsonObject | undefined): FieldDescriptor[] {
	return fields.map((field) => {
		const value = doc?.[field.key];
		if (value !== undefined && !fits(field, value)) return { ...field, kind: 'json', options: [], children: [] };
		if (field.kind !== 'object') return field;
		return { ...field, children: fitFields(field.children, isJsonObject(value) ? value : undefined) };
	});
}

/** Every field, depth first, objects before their children. */
export function flattenFields(fields: FieldDescriptor[]): FieldDescriptor[] {
	return fields.flatMap((field) => [field, ...flattenFields(field.children)]);
}
