import type { DriveFile } from '../drive/types';
import { ApiError, type Problem } from '../problem';

export const MAX_QUERY_CHARS = 2_000;
export const MAX_QUERY_TERMS = 20;
export const DEFAULT_SEARCH_PAGE_SIZE = 50;
export const MAX_SEARCH_PAGE_SIZE = 100;

export type SearchOrderBy = 'modifiedTime' | 'name' | 'createdTime' | 'size';

/** `GET /v1/files?q=` (search spec, D-3.7 C9). Defaults: `modifiedTime`, descending, 50 per page. */
export interface SearchRequest {
	q: string;
	orderBy?: SearchOrderBy;
	descending?: boolean;
	pageSize?: number;
	/** Bound to `q`, `orderBy` and `descending`: changing any of them starts over. */
	pageToken?: string;
	/** Ask for each result's labels (the `labels` expansion, one batched read per page). */
	withLabels?: boolean;
}

/**
 * A result: a file the caller can read, the same shape the drive browser lists, with its
 * catalog labels when the `labels` expansion was asked for.
 */
export type SearchItem = DriveFile;

/** The value a filter field compares against; a `flag` field is a term on its own (`starred`). */
export type FilterValueType = 'string' | 'number' | 'datetime' | 'id' | 'flag' | 'json';

/** The filter language's keywords (also in `x-filter-fields`). */
export const QUERY_KEYWORDS = ['AND', 'OR', 'NOT'] as const;

/**
 * A field of the filter language as the API exports it (the `fields` of the OpenAPI document's
 * `x-filter-fields`), for suggestions. `syntax` is how a term starts, such as `name`,
 * `label:<name>` or `metadata.<namespace>.<key path>`.
 */
export interface FilterField {
	name: string;
	syntax: string;
	value: FilterValueType;
	operators: string[];
	description: string;
	example: string;
}

/** 400 `invalid_query`: the query does not parse or check; `offset` is the character it failed at. */
export class InvalidQueryError extends ApiError {
	override name = 'InvalidQueryError';
	readonly offset: number;

	constructor(offset: number, problem: Partial<Problem> = {}) {
		super({ status: 400, code: 'invalid_query', title: 'The query is not valid.', ...problem });
		this.offset = offset;
	}
}
