import type { MetadataDoc, SchemaViolation } from '$lib/models/metadata/types';
import { pointerSegment, type FieldDescriptor } from './schemaFields';

/** What the metadata panel needs from the editor of one document: the form or the JSON fallback. */
export interface DocumentEditor {
	readonly kind: 'form' | 'json';
	/** The user changed something since the editor was built. */
	readonly dirty: boolean;
	/** The input passes the editor's own checks, so it can be sent. */
	readonly valid: boolean;
	/** The document to send; null (and the errors shown) while the input is not valid. */
	toDocument(): MetadataDoc | null;
	/** Shows a 422's violations where they belong; the input is kept. */
	applyViolations(violations: SchemaViolation[]): void;
}

/** `"status" is a required property`: the server names the missing member, at its parent's pointer. */
const REQUIRED = /^("(?:[^"\\]|\\.)*") is a required property/;

/** Where a violation points: the missing member for a `required` failure, else its own pointer. */
export function violationTarget(violation: SchemaViolation): string {
	const match = REQUIRED.exec(violation.message);
	if (!match) return violation.pointer;
	try {
		return `${violation.pointer}/${pointerSegment(JSON.parse(match[1]!) as string)}`;
	} catch {
		return violation.pointer;
	}
}

/** The deepest of `fields` (flattened) at or above `pointer`, if any. */
function fieldAt(fields: FieldDescriptor[], pointer: string): FieldDescriptor | undefined {
	return fields.filter((field) => pointer === field.pointer || pointer.startsWith(`${field.pointer}/`)).at(-1);
}

export interface MappedViolations {
	/** Messages by the pointer of the field they belong to. */
	byField: Record<string, string>;
	/** Violations no field shows, as `pointer: message`. */
	other: string[];
}

/** Maps a 422's JSON Pointers to the form's fields (`fields` flattened, parents first). */
export function mapViolations(fields: FieldDescriptor[], violations: SchemaViolation[]): MappedViolations {
	const mapped: MappedViolations = { byField: {}, other: [] };
	for (const violation of violations) {
		const field = fieldAt(fields, violationTarget(violation));
		if (field) mapped.byField[field.pointer] ??= violation.message;
		else mapped.other.push(describeViolation(violation));
	}
	return mapped;
}

/** A violation as a line of text: where (the document itself when the pointer is empty) and why. */
export function describeViolation(violation: SchemaViolation): string {
	return `${violation.pointer === '' ? 'Document' : violation.pointer}: ${violation.message}`;
}
