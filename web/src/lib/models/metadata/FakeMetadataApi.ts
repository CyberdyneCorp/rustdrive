import type { JsonObject } from '../json';
import { fail, forbidden, invalid, notFound } from '../fakeRules';
import type { MetadataApi } from './MetadataApi';
import {
	docBytes,
	isNamespace,
	isUserWritable,
	MAX_METADATA_DOC_BYTES,
	mergePatch,
	SchemaViolationError,
	type MetadataDoc,
	type MetadataDocument,
	type MetadataSchema,
	type SchemaViolation
} from './types';

const AT = '2026-12-05T10:00:00Z';

/**
 * In-memory metadata with the server's rules: namespace syntax (400), user-writable namespaces
 * and read-only files (403), unknown files and documents (404), ETags (412), the 64 KiB limit
 * (413) and schema validation (422) through the `validate` hook, since the fake has no JSON
 * Schema engine. A write records the latest schema version.
 */
export class FakeMetadataApi implements MetadataApi {
	/** Documents by file id, then namespace. A file must be added before it can be used. */
	readonly documents = new Map<string, Map<string, MetadataDocument>>();
	readonly schemas = new Map<string, MetadataSchema>();
	/** Files the caller can read but not write (a viewer). */
	readonly readOnly = new Set<string>();
	/** Whether the caller holds `drive.admin.metadata_schemas`. */
	admin = true;
	me = 'ada';
	/** What a schema-backed write is checked with; no violations by default. */
	validate: (doc: MetadataDoc, schema: MetadataSchema) => SchemaViolation[] = () => [];
	#revision = 0;

	addFile(fileId: string): void {
		if (!this.documents.has(fileId)) this.documents.set(fileId, new Map());
	}

	/** Stores `doc` as if written earlier, bypassing every rule. */
	seed(fileId: string, namespace: string, doc: MetadataDoc): MetadataDocument {
		this.addFile(fileId);
		return this.#store(fileId, namespace, doc);
	}

	async listDocuments(fileId: string): Promise<MetadataDocument[]> {
		return [...this.#file(fileId).values()];
	}

	async getDocument(fileId: string, namespace: string): Promise<MetadataDocument> {
		return this.#file(fileId).get(namespace) ?? notFound();
	}

	async putDocument(fileId: string, namespace: string, doc: MetadataDoc, ifMatch?: string): Promise<MetadataDocument> {
		this.#checkWrite(fileId, namespace, ifMatch);
		return this.#write(fileId, namespace, doc);
	}

	async patchDocument(fileId: string, namespace: string, patch: MetadataDoc, ifMatch?: string): Promise<MetadataDocument> {
		const current = this.#checkWrite(fileId, namespace, ifMatch);
		return this.#write(fileId, namespace, mergePatch(current?.doc ?? {}, patch) as MetadataDoc);
	}

	async deleteDocument(fileId: string, namespace: string, ifMatch?: string): Promise<void> {
		const current = this.#checkWrite(fileId, namespace, ifMatch);
		if (!current) notFound();
		this.#file(fileId).delete(namespace);
	}

	async listSchemas(): Promise<MetadataSchema[]> {
		return [...this.schemas.values()];
	}

	async registerSchema(namespace: string, schema: JsonObject): Promise<MetadataSchema> {
		if (!this.admin) forbidden();
		if (!isNamespace(namespace)) invalid('Invalid namespace.');
		const version = (this.schemas.get(namespace)?.version ?? 0) + 1;
		const registered: MetadataSchema = { namespace, version, schema, createdAt: AT };
		this.schemas.set(namespace, registered);
		return registered;
	}

	#file(fileId: string): Map<string, MetadataDocument> {
		return this.documents.get(fileId) ?? notFound();
	}

	/** The rules every write checks before the document itself; returns the current document. */
	#checkWrite(fileId: string, namespace: string, ifMatch: string | undefined): MetadataDocument | undefined {
		const documents = this.#file(fileId);
		if (!isNamespace(namespace)) invalid('Invalid namespace.');
		if (!isUserWritable(namespace) || this.readOnly.has(fileId)) {
			forbidden();
		}
		const current = documents.get(namespace);
		if (ifMatch !== undefined && current?.etag !== ifMatch) {
			fail(412, 'precondition_failed', 'The document changed since you read it.');
		}
		return current;
	}

	#write(fileId: string, namespace: string, doc: MetadataDoc): MetadataDocument {
		if (docBytes(doc) > MAX_METADATA_DOC_BYTES) fail(413, 'payload_too_large', 'That is too large.');
		const schema = this.schemas.get(namespace);
		const violations = schema ? this.validate(doc, schema) : [];
		if (violations.length > 0) throw new SchemaViolationError(violations);
		return this.#store(fileId, namespace, doc);
	}

	#store(fileId: string, namespace: string, doc: MetadataDoc): MetadataDocument {
		const document: MetadataDocument = {
			namespace,
			doc,
			etag: `"m${++this.#revision}"`,
			schemaVersion: this.schemas.get(namespace)?.version ?? null,
			updatedBy: this.me,
			updatedAt: AT
		};
		this.#file(fileId).set(namespace, document);
		return document;
	}
}
