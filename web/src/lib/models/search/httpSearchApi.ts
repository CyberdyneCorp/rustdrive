import type { Schema } from '$lib/api/generated';
import { requestJson, withQuery } from '../drive/request';
import { labelsField, pageOf } from '../drive/types';
import type { ApiFetch } from '../http/apiFetch';
import { ApiError } from '../problem';
import type { SearchApi } from './SearchApi';
import { InvalidQueryError, type FilterField } from './types';

/** The part of the OpenAPI document (`/openapi.json`) suggestions read. */
interface FilterExport {
	'x-filter-fields'?: { fields?: FilterField[] };
}

/** A 400 `invalid_query` as InvalidQueryError (with its offset); anything else unchanged. */
function asQueryError(error: unknown): unknown {
	if (!(error instanceof ApiError) || error.problem.code !== 'invalid_query') return error;
	return new InvalidQueryError(error.problem.offset ?? 0, error.problem);
}

/**
 * SearchApi over the REST API: `GET /v1/files?q=` (D-3.7 C9) and the filter fields the server
 * exports in its OpenAPI document (`x-filter-fields`), read once per page load.
 */
export function httpSearchApi(api: ApiFetch): SearchApi {
	let fields: Promise<FilterField[]> | null = null;

	const loadFields = async () => {
		const doc = await requestJson<FilterExport>(api, '/openapi.json');
		return doc['x-filter-fields']?.fields ?? [];
	};

	return {
		async search({ withLabels, ...request }) {
			const path = withQuery('/v1/files', { ...request, fields: labelsField(withLabels) });
			try {
				const list = await requestJson<Schema<'FileList'>>(api, path);
				return pageOf(list.files, list.nextPageToken);
			} catch (error) {
				throw asQueryError(error);
			}
		},
		filterFields() {
			fields ??= loadFields().catch((error: unknown) => {
				fields = null;
				throw error;
			});
			return fields;
		}
	};
}
