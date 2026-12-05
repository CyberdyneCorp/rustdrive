import type { DriveFile, OrderBy, Page, SortOrder } from '$lib/models/drive/types';
import type { LabelsApi } from '$lib/models/labels/LabelsApi';
import type { SearchApi } from '$lib/models/search/SearchApi';
import {
	applySuggestion,
	codeUnitIndex,
	suggest,
	type Suggestion,
	type SuggestionSet,
	type SuggestionSource
} from '$lib/models/search/suggest';
import { InvalidQueryError } from '$lib/models/search/types';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { DriveSelection } from '../drive/DriveSelection.svelte';

/** A rejected query split at the position the API reported, for the search box to mark. */
export interface QueryErrorMark {
	/** The API's message (the problem `detail`, else its title). */
	message: string;
	/** UTF-16 index of the marked character in the query. */
	index: number;
	before: string;
	/** The character the error starts at; empty when it is the end of the query. */
	at: string;
	after: string;
}

/** Search starts newest change first (D-3.7 C9). */
const DEFAULT_SORT: SortOrder = { orderBy: 'modifiedTime', descending: true };

export interface SearchVMOptions {
	search: SearchApi;
	/** For `label:` suggestions; without it only fields and keywords are suggested. */
	labels?: Pick<LabelsApi, 'listLabels'>;
	timers?: Timers;
}

function markError(query: string, error: InvalidQueryError): QueryErrorMark {
	const index = Math.min(codeUnitIndex(query, error.offset), query.length);
	const at = [...query.slice(index)][0] ?? '';
	return {
		message: error.problem.detail ?? error.problem.title,
		index,
		before: query.slice(0, index),
		at,
		after: query.slice(index + at.length)
	};
}

/**
 * The drive browser's search box and its results: the query with field suggestions (from the
 * API's `x-filter-fields` and the label catalog), the results as drive items with their labels,
 * paged by token without a total, and a rejected query marked at the offset the API reported.
 */
export class SearchVM {
	query = $state('');
	/** The query whose results are shown, or null when the browser shows its folder. */
	shown = $state<string | null>(null);
	items = $state<DriveFile[]>([]);
	nextPageToken = $state<string | undefined>(undefined);
	sort = $state<SortOrder>(DEFAULT_SORT);
	queryError = $state<QueryErrorMark | null>(null);
	suggestions = $state<SuggestionSet | null>(null);
	/** The suggestion keyboard navigation points at, or -1. */
	highlighted = $state(-1);
	/** Where the caret goes after a suggestion was applied (UTF-16 index). */
	caret = $state(0);
	loading = $state(false);

	readonly selection = new DriveSelection();
	readonly errors: ErrorPresenterVM;

	readonly #api: SearchApi;
	readonly #labels: Pick<LabelsApi, 'listLabels'> | undefined;
	#source: SuggestionSource = { fields: [], labelNames: [] };
	#sourceLoaded: Promise<void> | null = null;
	/** Counts searches, so the answer of a superseded one is dropped. */
	#generation = 0;

	constructor(options: SearchVMOptions) {
		this.#api = options.search;
		this.#labels = options.labels;
		this.errors = new ErrorPresenterVM(options.timers);
	}

	get active(): boolean {
		return this.shown !== null;
	}

	/**
	 * Loads what suggestions draw on, once. Suggestions are an aid: when they cannot be loaded
	 * the box still searches, so a failure here leaves them empty and is not shown.
	 */
	load(): Promise<void> {
		this.#sourceLoaded ??= Promise.all([
			this.#api.filterFields().catch(() => []),
			this.#labelNames()
		]).then(([fields, labelNames]) => {
			this.#source = { fields, labelNames };
		});
		return this.#sourceLoaded;
	}

	/** The user typed: `caret` is the input's selection start. */
	input(query: string, caret: number): void {
		this.query = query;
		this.caret = caret;
		this.queryError = null;
		this.suggestions = suggest(query, caret, this.#source);
		this.highlighted = -1;
	}

	choose(suggestion: Suggestion): void {
		if (!this.suggestions) return;
		const next = applySuggestion(this.query, this.suggestions, suggestion);
		this.input(next.query, next.caret);
	}

	dismissSuggestions(): void {
		this.suggestions = null;
		this.highlighted = -1;
	}

	/** Keyboard in the search box; resolves to true when the key was handled here. */
	key(key: string): boolean {
		const count = this.suggestions?.items.length ?? 0;
		if (count > 0 && (key === 'ArrowDown' || key === 'ArrowUp')) {
			const step = key === 'ArrowDown' ? 1 : count - 1;
			this.highlighted = (this.highlighted + step) % count;
			return true;
		}
		return this.#keyOnList(key);
	}

	/** Runs the query from its first page; an empty query goes back to the folder. */
	async submit(): Promise<void> {
		this.dismissSuggestions();
		if (this.query.trim() === '') {
			this.clear();
			return;
		}
		await this.#first(this.query);
	}

	/** Reruns the shown query from its first page, e.g. after an item changed. */
	async refresh(): Promise<void> {
		if (this.shown !== null) await this.#first(this.shown);
	}

	async loadMore(): Promise<void> {
		const q = this.shown;
		const pageToken = this.nextPageToken;
		if (q === null || !pageToken) return;
		const generation = this.#generation;
		const page = await this.#run(q, pageToken);
		if (generation !== this.#generation || !page || page instanceof InvalidQueryError) return;
		this.items = [...this.items, ...page.items];
		this.nextPageToken = page.nextPageToken;
	}

	/** Sorts by `orderBy`; choosing the current order again reverses it. The token starts over. */
	async sortBy(orderBy: OrderBy): Promise<void> {
		const descending = this.sort.orderBy === orderBy ? !this.sort.descending : orderBy !== 'name';
		this.sort = { orderBy, descending };
		await this.refresh();
	}

	/** Leaves the results: the browser shows its folder again. */
	clear(): void {
		this.#generation += 1;
		this.shown = null;
		this.items = [];
		this.nextPageToken = undefined;
		this.queryError = null;
		this.loading = false;
		this.selection.clear();
		this.dismissSuggestions();
	}

	#keyOnList(key: string): boolean {
		const chosen = this.suggestions?.items[this.highlighted];
		if (key === 'Enter' && chosen) {
			this.choose(chosen);
			return true;
		}
		if (key === 'Escape' && this.suggestions) {
			this.dismissSuggestions();
			return true;
		}
		return false;
	}

	async #first(q: string): Promise<void> {
		const generation = ++this.#generation;
		this.loading = true;
		const page = await this.#run(q);
		if (generation !== this.#generation) return;
		this.loading = false;
		if (page instanceof InvalidQueryError) this.#reject(q, page);
		else if (page) this.#show(q, page);
	}

	/** One page, or the query's rejection; other failures are shown and resolve to undefined. */
	#run(q: string, pageToken?: string): Promise<Page<DriveFile> | InvalidQueryError | undefined> {
		const request = { q, pageToken, ...this.sort, withLabels: true };
		return this.errors.run(() =>
			this.#api.search(request).catch((error: unknown) => {
				if (error instanceof InvalidQueryError) return error;
				throw error;
			})
		);
	}

	#show(q: string, page: Page<DriveFile>): void {
		this.shown = q;
		this.items = page.items;
		this.nextPageToken = page.nextPageToken;
		this.queryError = null;
		this.selection.retain(page.items.map((item) => item.id));
	}

	/** Marks the error in the box, if the box still holds the query that was sent. */
	#reject(q: string, error: InvalidQueryError): void {
		if (this.query === q) this.queryError = markError(q, error);
	}

	async #labelNames(): Promise<string[]> {
		if (!this.#labels) return [];
		const labels = await this.#labels.listLabels().catch(() => []);
		return labels.map((label) => label.name);
	}
}
