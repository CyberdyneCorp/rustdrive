import { describe, expect, it } from 'vitest';
import type { JsonObject } from '$lib/models/json';
import { JsonDocumentVM } from './JsonDocumentVM.svelte';
import { SchemaFormVM } from './SchemaFormVM.svelte';
import { schemaFields, type FieldDescriptor } from './schemaFields';

/** The contract schema of docs/api/metadata-schemas.md, with a nested object and a list. */
const CONTRACT: JsonObject = {
	type: 'object',
	required: ['status'],
	$defs: { name: { type: 'string', minLength: 1 } },
	properties: {
		status: { enum: ['draft', 'signed'], title: 'Status' },
		party: { $ref: '#/$defs/name' },
		value: { type: 'number', minimum: 0 },
		pages: { type: 'integer' },
		signed_at: { type: 'string', format: 'date' },
		urgent: { type: 'boolean' },
		tags: { type: 'array', items: { type: 'string' } },
		counterparty: {
			type: 'object',
			required: ['name'],
			properties: { name: { type: 'string' }, address: { type: 'object', properties: { city: { type: 'string' } } } }
		}
	}
};

function fields(schema: JsonObject = CONTRACT): FieldDescriptor[] {
	const found = schemaFields(schema);
	if (!found) throw new Error('no form');
	return found;
}

const byKey = (list: FieldDescriptor[], key: string) => list.find((f) => f.key === key)!;

describe('schemaFields', () => {
	it('maps each type to its input, with required members and enum options', () => {
		const list = fields();

		expect(list.map((f) => [f.key, f.kind, f.required])).toEqual([
			['status', 'enum', true],
			['party', 'string', false],
			['value', 'number', false],
			['pages', 'integer', false],
			['signed_at', 'date', false],
			['urgent', 'boolean', false],
			['tags', 'list', false],
			['counterparty', 'object', false]
		]);
		expect(byKey(list, 'status')).toMatchObject({
			label: 'Status',
			options: [
				{ key: '"draft"', label: 'draft' },
				{ key: '"signed"', label: 'signed' }
			]
		});
		expect(byKey(list, 'party').minLength).toBe(1);
		expect(byKey(list, 'tags').itemKind).toBe('string');
	});

	it('nests objects two levels deep, then falls back to JSON', () => {
		const counterparty = byKey(fields(), 'counterparty');
		const address = byKey(counterparty.children, 'address');

		expect(byKey(counterparty.children, 'name')).toMatchObject({ pointer: '/counterparty/name', required: true });
		expect(address).toMatchObject({ kind: 'object', pointer: '/counterparty/address' });
		const city = byKey(address.children, 'city');
		expect(city.pointer).toBe('/counterparty/address/city');
		const object = (properties: JsonObject): JsonObject => ({ type: 'object', properties });
		const deeper = fields(object({ a: object({ b: object({ c: object({ d: {} }) }) }) }));
		const b = byKey(byKey(deeper, 'a').children, 'b');
		expect(b.kind).toBe('object');
		expect(byKey(b.children, 'c').kind).toBe('json');
	});

	it('uses a JSON field for what has no input', () => {
		const list = fields({
			properties: {
				either: { oneOf: [{ type: 'string' }, { type: 'number' }] },
				rows: { type: 'array', items: { type: 'object' } },
				remote: { $ref: 'https://example.com/x.json' },
				loop: { $ref: '#/properties/loop' },
				anything: {},
				nullable: { type: ['string', 'null'] }
			}
		});
		expect(list.map((f) => f.kind)).toEqual(['json', 'json', 'json', 'json', 'json', 'string']);
	});

	it('has no form for a schema that does not list properties', () => {
		expect(schemaFields({ type: 'object' })).toBeNull();
		expect(schemaFields({ type: 'array', properties: {} })).toBeNull();
		expect(schemaFields({ anyOf: [{}], properties: {} })).toBeNull();
	});
});

describe('SchemaFormVM', () => {
	it('fills the inputs from the document and builds it back unchanged', () => {
		const doc = {
			status: 'signed',
			party: 'Acme',
			value: 12.5,
			tags: ['a', 'b'],
			counterparty: { name: 'Globex' },
			extra: { kept: true }
		};
		const form = new SchemaFormVM(fields(), doc);

		expect(form.inputs['/status']).toBe('"signed"');
		expect(form.inputs['/tags']).toBe('a\nb');
		expect(form.inputs['/counterparty/name']).toBe('Globex');
		expect(form.dirty).toBe(false);
		expect(form.toDocument()).toEqual(doc);
	});

	it('flags a cleared required field and refuses to build', () => {
		const form = new SchemaFormVM(fields(), { status: 'draft' });

		form.set('/status', '');

		expect(form.errorFor('/status')).toBe('Required.');
		expect(form.valid).toBe(false);
		expect(form.toDocument()).toBeNull();
	});

	it('checks numbers, dates, lengths and list items', () => {
		const form = new SchemaFormVM(fields(), { status: 'draft' });

		form.set('/value', '-1');
		form.set('/pages', '2.5');
		form.set('/signed_at', '12/01/2026');
		form.set('/party', '');
		form.set('/tags', 'x\n\n y ');

		expect(form.errorFor('/value')).toBe('Enter at least 0.');
		expect(form.errorFor('/pages')).toBe('Enter a whole number.');
		expect(form.errorFor('/signed_at')).toBe('Enter a date as YYYY-MM-DD.');
		expect(form.errorFor('/party')).toBeUndefined();

		form.set('/value', '1e3');
		form.set('/pages', '3');
		form.set('/signed_at', '2026-12-01');
		form.set('/urgent', 'false');
		expect(form.toDocument()).toEqual({ status: 'draft', value: 1000, pages: 3, signed_at: '2026-12-01', urgent: false, tags: ['x', 'y'] });
	});

	it('leaves an optional object out until one of its members is filled', () => {
		const form = new SchemaFormVM(fields(), { status: 'draft' });
		expect(form.toDocument()).toEqual({ status: 'draft' });

		form.set('/counterparty/address/city', 'Lisbon');
		expect(form.errorFor('/counterparty/name')).toBe('Required.');

		form.set('/counterparty/name', 'Globex');
		expect(form.toDocument()).toEqual({ status: 'draft', counterparty: { name: 'Globex', address: { city: 'Lisbon' } } });
	});

	it('edits a stored value its field cannot show as JSON', () => {
		const form = new SchemaFormVM(fields(), { status: 'archived', value: 'n/a' });

		expect(form.fields.find((f) => f.key === 'status')!.kind).toBe('json');
		expect(form.inputs['/value']).toBe('"n/a"');
		expect(form.toDocument()).toEqual({ status: 'archived', value: 'n/a' });
	});

	it.each([
		['a blank string', { party: '' }],
		['a whitespace-only string', { party: '  ' }],
		['an empty list', { tags: [] }],
		['list items one line per item cannot show', { tags: [' a', 'b\nc', ''] }],
		['a blank required nested string', { counterparty: { name: '' } }]
	])('keeps %s as stored when another field is edited', (_, stored) => {
		const form = new SchemaFormVM(fields(), { status: 'draft', ...stored });

		form.set('/status', '"signed"');

		expect(form.toDocument()).toEqual({ status: 'signed', ...stored });
	});

		it('maps 422 pointers to fields until the field is edited', () => {
		const form = new SchemaFormVM(fields(), { status: 'draft', counterparty: { name: 'x' } });

		form.applyViolations([
			{ pointer: '/status', message: 'not one of the allowed values' },
			{ pointer: '/counterparty', message: '"name" is a required property' },
			{ pointer: '/tags/1', message: 'too long' },
			{ pointer: '', message: '"x" is a required property' },
			{ pointer: '/unknown', message: 'additional property' }
		]);

		expect(form.errorFor('/status')).toBe('not one of the allowed values');
		expect(form.errorFor('/counterparty/name')).toBe('"name" is a required property');
		expect(form.errorFor('/tags')).toBe('too long');
		expect(form.otherErrors).toEqual(['Document: "x" is a required property', '/unknown: additional property']);
		form.set('/status', '"signed"');
		expect(form.errorFor('/status')).toBeUndefined();
		expect(form.dirty).toBe(true);
	});
});

describe('JsonDocumentVM', () => {
	it('edits the document as JSON text, refusing anything but an object', () => {
		const editor = new JsonDocumentVM({ a: 1 });
		expect(editor.text).toBe('{\n  "a": 1\n}');

		editor.set('[1]');
		expect(editor.error).toBe('A metadata document is a JSON object.');
		editor.set('{');
		expect(editor.valid).toBe(false);
		expect(editor.toDocument()).toBeNull();

		editor.set('{"b": [true]}');
		expect(editor.dirty).toBe(true);
		expect(editor.toDocument()).toEqual({ b: [true] });
		editor.applyViolations([{ pointer: '', message: 'bad' }]);
		expect(editor.violations).toEqual(['Document: bad']);
	});
});
