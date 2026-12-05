import { isJsonObject, type JsonObject, type JsonValue } from '../json';
import { ApiError, type Problem } from '../problem';

/** A metadata document: a JSON object of at most `MAX_METADATA_DOC_BYTES` (file-metadata spec). */
export type MetadataDoc = JsonObject;

export const MAX_METADATA_DOC_BYTES = 64 * 1024;

/**
 * Exactly two lowercase segments, each a letter then letters, digits or `_`, at most 128
 * characters (`legal.contract`, `hook.exif`), so `metadata.<a>.<b>.<key path>` is unambiguous.
 */
const NAMESPACE = /^[a-z][a-z0-9_]*\.[a-z][a-z0-9_]*$/;
const MAX_NAMESPACE_LENGTH = 128;

/** Virtual: label changes are evented under it, but it is never stored or returned as a document. */
export const LABELS_NAMESPACE = 'system.labels';

export function isNamespace(value: string): boolean {
	return value.length <= MAX_NAMESPACE_LENGTH && NAMESPACE.test(value);
}

/** Users write any valid namespace except `hook.*` (upload hooks) and `system.*` (Rustdrive). */
export function isUserWritable(namespace: string): boolean {
	return isNamespace(namespace) && !namespace.startsWith('hook.') && !namespace.startsWith('system.');
}

/** One namespace of a node's metadata as the API returns it. */
export interface MetadataDocument {
	namespace: string;
	doc: MetadataDoc;
	/** Send it in `If-Match` to write; a stale one answers 412. */
	etag: string;
	/** The schema version the document was validated against, or null without a schema. */
	schemaVersion: number | null;
	updatedBy: string;
	updatedAt: string;
}

/** The latest registered JSON Schema (draft 2020-12) of a namespace. */
export interface MetadataSchema {
	namespace: string;
	version: number;
	schema: JsonObject;
	createdAt: string;
}

/** One JSON Schema violation: where (a JSON Pointer into the document) and why. */
export interface SchemaViolation {
	pointer: string;
	message: string;
}

/** 422 `schema_violation`: the document does not match the namespace's latest schema. */
export class SchemaViolationError extends ApiError {
	override name = 'SchemaViolationError';
	readonly violations: SchemaViolation[];

	constructor(violations: SchemaViolation[], problem: Partial<Problem> = {}) {
		super({ status: 422, code: 'schema_violation', title: 'The document does not match its schema.', ...problem });
		this.violations = violations;
	}
}

/** RFC 7396 JSON Merge Patch: `null` removes a key, objects merge, anything else replaces. */
export function mergePatch(target: JsonValue | undefined, patch: JsonValue): JsonValue {
	if (!isJsonObject(patch)) return patch;
	const result: JsonObject = isJsonObject(target) ? { ...target } : {};
	for (const [key, value] of Object.entries(patch)) {
		if (value === null) delete result[key];
		else result[key] = mergePatch(result[key], value);
	}
	return result;
}

/** The size the API measures a document by: its UTF-8 JSON encoding. */
export function docBytes(doc: MetadataDoc): number {
	return new TextEncoder().encode(JSON.stringify(doc)).length;
}
