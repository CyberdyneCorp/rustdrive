import type { Schema } from '$lib/api/generated';
import { requestEmpty, requestJson, segment, withQuery } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';
import { isJsonObject, type JsonObject, type JsonValue } from '../json';
import { ApiError } from '../problem';
import type { MetadataApi } from './MetadataApi';
import { SchemaViolationError, type MetadataDoc, type MetadataDocument, type MetadataSchema, type SchemaViolation } from './types';

type DocumentDto = Schema<'MetadataDocument'>;
type SchemaDto = Schema<'MetadataSchema'>;

function toDocument(dto: DocumentDto): MetadataDocument {
	return {
		namespace: dto.namespace,
		doc: dto.doc as unknown as MetadataDoc,
		etag: dto.etag,
		schemaVersion: dto.schemaVersion ?? null,
		updatedBy: dto.updatedBy,
		updatedAt: dto.updatedAt
	};
}

function toSchema(dto: SchemaDto): MetadataSchema {
	return { namespace: dto.namespace, version: dto.version, schema: dto.schema as unknown as JsonObject, createdAt: dto.createdAt };
}

function isViolation(value: unknown): value is SchemaViolation {
	if (typeof value !== 'object' || value === null) return false;
	const { pointer, message } = value as Record<string, unknown>;
	return typeof pointer === 'string' && typeof message === 'string';
}

/** A 422 `schema_violation` becomes SchemaViolationError with its `violations`; anything else is rethrown. */
function withViolations(error: unknown): never {
	if (error instanceof ApiError && error.problem.code === 'schema_violation') {
		const list = error.body.violations;
		const violations = Array.isArray(list) ? list.filter(isViolation).map(({ pointer, message }) => ({ pointer, message })) : [];
		throw new SchemaViolationError(violations, error.problem);
	}
	throw error;
}

function writeInit(method: string, contentType: string, body: JsonValue, ifMatch: string | undefined): RequestInit {
	const headers: Record<string, string> = { 'Content-Type': contentType };
	if (ifMatch !== undefined) headers['If-Match'] = ifMatch;
	return { method, headers, body: JSON.stringify(body) };
}

/** A 404 for one document is a document deleted meanwhile (null); anything else is rethrown. */
function unlessGone(error: unknown): null {
	if (error instanceof ApiError && error.status === 404) return null;
	throw error;
}

/** The namespaces present in `GET /v1/files/{id}?fields=metadata`; none while the server sends no expansion. */
function namespacesOf(file: Schema<'File'>): string[] {
	const metadata = file.metadata as unknown as JsonValue | undefined;
	return isJsonObject(metadata) ? Object.keys(metadata).sort() : [];
}

/**
 * MetadataApi over the REST API (`/v1/files/{id}/metadata/{namespace}`, `/v1/metadata-schemas`).
 * Writes send the ETag in `If-Match`; a merge patch goes as `application/merge-patch+json`.
 */
export function httpMetadataApi(api: ApiFetch): MetadataApi {
	const document = (fileId: string, namespace: string) =>
		`/v1/files/${segment(fileId)}/metadata/${segment(namespace)}`;
	const getDocument = async (fileId: string, namespace: string) =>
		toDocument(await requestJson<DocumentDto>(api, document(fileId, namespace)));
	const write = (method: string, contentType: string) =>
		async (fileId: string, namespace: string, doc: MetadataDoc, ifMatch?: string) => {
			const init = writeInit(method, contentType, doc, ifMatch);
			const dto = await requestJson<DocumentDto>(api, document(fileId, namespace), init).catch(withViolations);
			return toDocument(dto);
		};

	return {
		async listDocuments(fileId) {
			const file = await requestJson<Schema<'File'>>(api, withQuery(`/v1/files/${segment(fileId)}`, { fields: 'metadata' }));
			// The expansion carries the documents without their ETags, which every write needs. A
			// document deleted since the expansion is left out: only the file's own 404 means it is gone.
			const documents = await Promise.all(namespacesOf(file).map((namespace) => getDocument(fileId, namespace).catch(unlessGone)));
			return documents.filter((doc): doc is MetadataDocument => doc !== null);
		},
		getDocument,
		putDocument: write('PUT', 'application/json'),
		patchDocument: write('PATCH', 'application/merge-patch+json'),
		deleteDocument: (fileId, namespace, ifMatch) =>
			requestEmpty(api, document(fileId, namespace), { method: 'DELETE', headers: ifMatch === undefined ? {} : { 'If-Match': ifMatch } }),
		async listSchemas() {
			const schemas: MetadataSchema[] = [];
			let pageToken: string | undefined;
			do {
				const page = await requestJson<Schema<'MetadataSchemaList'>>(api, withQuery('/v1/metadata-schemas', { pageToken }));
				schemas.push(...page.schemas.map(toSchema));
				pageToken = page.nextPageToken ?? undefined;
			} while (pageToken);
			return schemas;
		},
		async registerSchema(namespace, schema) {
			const init = writeInit('POST', 'application/json', { namespace, schema }, undefined);
			return toSchema(await requestJson<SchemaDto>(api, '/v1/metadata-schemas', init).catch(withViolations));
		}
	};
}
