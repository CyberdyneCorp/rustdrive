import type { MetadataDoc, MetadataDocument, MetadataSchema } from './types';

/**
 * A node's metadata documents and the tenant's schemas (file-metadata spec). Failures reject with
 * ApiError: 400 for an invalid namespace, 403 without `write` or for `hook.*` / `system.*`, 404
 * for an unreadable node or a missing document, 412 for a stale `ifMatch`, 413 over 64 KiB, and
 * SchemaViolationError (422) when the namespace's schema rejects the document.
 */
export interface MetadataApi {
	/** Every namespace the caller can read (`GET /v1/files/{id}?fields=metadata`). */
	listDocuments(fileId: string): Promise<MetadataDocument[]>;
	getDocument(fileId: string, namespace: string): Promise<MetadataDocument>;
	/** Replaces the document. */
	putDocument(fileId: string, namespace: string, doc: MetadataDoc, ifMatch?: string): Promise<MetadataDocument>;
	/** JSON Merge Patch (RFC 7396); the merged result is what the schema validates. */
	patchDocument(fileId: string, namespace: string, patch: MetadataDoc, ifMatch?: string): Promise<MetadataDocument>;
	deleteDocument(fileId: string, namespace: string, ifMatch?: string): Promise<void>;
	/** The latest schema version of every namespace that has one. */
	listSchemas(): Promise<MetadataSchema[]>;
	/** Admins only (`drive.admin.metadata_schemas`); registering again adds a version. */
	registerSchema(namespace: string, schema: MetadataSchema['schema']): Promise<MetadataSchema>;
}
