import { isJsonObject, type JsonObject, type JsonValue } from '$lib/models/json';
import type { MetadataDoc, SchemaViolation } from '$lib/models/metadata/types';
import { mapViolations, type DocumentEditor } from './editor';
import { parseInput, toInput } from './fieldInputs';
import { fitFields, flattenFields, type FieldDescriptor } from './schemaFields';

/** The document the inputs make, and the inputs that are not valid. */
interface Built {
	doc: MetadataDoc;
	errors: Record<string, string>;
}

function initialInputs(fields: FieldDescriptor[], doc: JsonObject | undefined, inputs: Record<string, string> = {}): Record<string, string> {
	for (const field of fields) {
		const value = doc?.[field.key];
		if (field.kind === 'object') initialInputs(field.children, isJsonObject(value) ? value : undefined, inputs);
		else inputs[field.pointer] = toInput(field, value);
	}
	return inputs;
}

/**
 * A form generated from a namespace's JSON Schema (`schemaFields`): one input per field, the
 * schema's simple constraints checked as the user types (required, types, enums, ranges,
 * lengths, dates), and a 422's violations shown on the fields their pointers name. Members the
 * schema does not describe are kept as they were. Saving is possible only while the form's own
 * checks pass.
 */
export class SchemaFormVM implements DocumentEditor {
	readonly kind = 'form';
	readonly fields: FieldDescriptor[];
	/** Every input by its field's pointer (see `toInput`). */
	inputs = $state<Record<string, string>>({});
	/** Server violations by field pointer, until that field is edited. */
	serverErrors = $state<Record<string, string>>({});
	/** Server violations no field shows. */
	otherErrors = $state<string[]>([]);
	readonly #base: MetadataDoc;
	readonly #initial: string;
	#built: Built = $derived.by(() => this.#build());

	constructor(fields: FieldDescriptor[], doc: MetadataDoc) {
		this.fields = fitFields(fields, doc);
		this.#base = doc;
		this.inputs = initialInputs(this.fields, doc);
		this.#initial = JSON.stringify(this.inputs);
	}

	get dirty(): boolean {
		return JSON.stringify(this.inputs) !== this.#initial;
	}

	get valid(): boolean {
		return Object.keys(this.#built.errors).length === 0;
	}

	/** The message to show on a field: the server's until the field is edited, else the form's own. */
	errorFor(pointer: string): string | undefined {
		return this.serverErrors[pointer] ?? this.#built.errors[pointer];
	}

	set(pointer: string, value: string): void {
		this.inputs[pointer] = value;
		if (this.serverErrors[pointer] !== undefined) {
			const { [pointer]: _cleared, ...rest } = this.serverErrors;
			this.serverErrors = rest;
		}
	}

	toDocument(): MetadataDoc | null {
		return this.valid ? this.#built.doc : null;
	}

	applyViolations(violations: SchemaViolation[]): void {
		const mapped = mapViolations(flattenFields(this.fields), violations);
		this.serverErrors = mapped.byField;
		this.otherErrors = mapped.other;
	}

	#build(): Built {
		const errors: Record<string, string> = {};
		return { doc: this.#object(this.fields, this.#base, errors), errors };
	}

	/** `base` with each field's member set from its input (or removed when empty). */
	#object(fields: FieldDescriptor[], base: JsonObject | undefined, errors: Record<string, string>): JsonObject {
		const result: JsonObject = { ...base };
		for (const field of fields) {
			const value = field.kind === 'object' ? this.#nested(field, base?.[field.key], errors) : this.#leaf(field, errors);
			if (value === undefined) delete result[field.key];
			else result[field.key] = value;
		}
		return result;
	}

	/** An optional object the user left empty is absent, so its required members are not demanded. */
	#nested(field: FieldDescriptor, stored: JsonValue | undefined, errors: Record<string, string>): JsonValue | undefined {
		const base = isJsonObject(stored) ? stored : undefined;
		const known = field.children.map((child) => child.key);
		const extra = Object.keys(base ?? {}).some((key) => !known.includes(key));
		if (!field.required && !extra && this.#empty(field)) return undefined;
		return this.#object(field.children, base, errors);
	}

	#leaf(field: FieldDescriptor, errors: Record<string, string>): JsonValue | undefined {
		const parsed = parseInput(field, this.inputs[field.pointer] ?? '');
		if (parsed.error !== undefined) errors[field.pointer] = parsed.error;
		return parsed.value;
	}

	#empty(field: FieldDescriptor): boolean {
		return flattenFields(field.children).every((child) => child.kind === 'object' || (this.inputs[child.pointer] ?? '').trim() === '');
	}
}
