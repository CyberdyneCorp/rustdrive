import { isJsonObject, type JsonValue } from '$lib/models/json';
import type { MetadataDoc, SchemaViolation } from '$lib/models/metadata/types';
import { describeViolation, type DocumentEditor } from './editor';

type Parsed = { doc: MetadataDoc; error?: undefined } | { doc?: undefined; error: string };

function parse(text: string): Parsed {
	let value: JsonValue;
	try {
		value = JSON.parse(text) as JsonValue;
	} catch {
		return { error: 'Enter valid JSON.' };
	}
	return isJsonObject(value) ? { doc: value } : { error: 'A metadata document is a JSON object.' };
}

/**
 * The JSON editor of a namespace without a schema (or whose schema has no form): the document as
 * indented JSON text, checked to be a JSON object. A 422's violations are listed by pointer.
 */
export class JsonDocumentVM implements DocumentEditor {
	readonly kind = 'json';
	text = $state('');
	/** Server violations, as `pointer: message`, until the text changes. */
	violations = $state<string[]>([]);
	readonly #initial: string;
	#parsed: Parsed = $derived(parse(this.text));

	constructor(doc: MetadataDoc) {
		this.text = JSON.stringify(doc, null, 2);
		this.#initial = this.text;
	}

	get dirty(): boolean {
		return this.text !== this.#initial;
	}

	get valid(): boolean {
		return this.#parsed.error === undefined;
	}

	/** Why the text cannot be saved, if it cannot. */
	get error(): string | undefined {
		return this.#parsed.error;
	}

	set(text: string): void {
		this.text = text;
		this.violations = [];
	}

	toDocument(): MetadataDoc | null {
		return this.#parsed.doc ?? null;
	}

	applyViolations(violations: SchemaViolation[]): void {
		this.violations = violations.map(describeViolation);
	}
}
