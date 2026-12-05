import type { Page } from '../drive/types';
import type { FilterField, SearchItem, SearchRequest } from './types';

/**
 * Search with the filter language (search spec). Results hold only readable files and carry no
 * total count; a page can be short and still have a next page token. Failures reject with
 * ApiError, and with InvalidQueryError (400 `invalid_query`, with the offset) for a bad query.
 */
export interface SearchApi {
	search(request: SearchRequest): Promise<Page<SearchItem>>;
	/** The fields of the filter language, for suggestions (`x-filter-fields`). */
	filterFields(): Promise<FilterField[]>;
}
