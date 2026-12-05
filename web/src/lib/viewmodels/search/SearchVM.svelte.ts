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
	 * Loads what suggestions draw on, once it succeeded. Suggestions are an aid: when they cannot
	 * be loaded the box still searches, so a failure leaves them empty, is not shown, and the
	 * next call (the next focus) tries again.
	 */
	load(): Promise<void> {
		this.#sourceLoaded ??= this.#loadSource();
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

	/** Appends the next page; ignored while a page is loading. */
	async loadMore(): Promise<void> {
		const q = this.shown;
		const pageToken = this.nextPageToken;
		if (q === null || !pageToken || this.loading) return;
		const generation = this.#generation;
		this.loading = true;
		await this.errors.run(async () => {
			const page = await this.#fetch(q, pageToken);
			// A page is appended once: not after a new search, nor when another load got it first.
			if (generation !== this.#generation || pageToken !== this.nextPageToken) return;
			if (page instanceof InvalidQueryError) return;
			this.items = [...this.items, ...page.items];
			this.nextPageToken = page.nextPageToken;
		});
		if (generation === this.#generation) this.loading = false;
	}

	/**
	 * Runs `change` on a result (a rename or a star); once it succeeded the results are
	 * searched again, since the item may no longer match or sort where it did.
	 */
	async afterChange(change: Promise<boolean>): Promise<boolean> {
		const changed = await change;
		if (changed) await this.refresh();
		return changed;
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

	/** The first page of `q`; the presenter's retry re-runs all of it, state update included. */
	async #first(q: string): Promise<void> {
		const generation = ++this.#generation;
		this.loading = true;
		await this.errors.run(async () => {
			const page = await this.#fetch(q);
			if (generation !== this.#generation) return;
			if (page instanceof InvalidQueryError) this.#reject(q, page);
			else this.#show(q, page);
		});
		if (generation === this.#generation) this.loading = false;
	}

	/** One page, or the query's rejection; other failures reject. */
	#fetch(q: string, pageToken?: string): Promise<Page<DriveFile> | InvalidQueryError> {
		const request = { q, pageToken, ...this.sort, withLabels: true };
		return this.#api.search(request).catch((error: unknown) => {
			if (error instanceof InvalidQueryError) return error;
			throw error;
		});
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

	async #loadSource(): Promise<void> {
		let complete = true;
		const failed = () => {
			complete = false;
			return [];
		};
		const [fields, labelNames] = await Promise.all([this.#api.filterFields().catch(failed), this.#labelNames().catch(failed)]);
		this.#source = { fields, labelNames };
		if (!complete) this.#sourceLoaded = null;
	}

	async #labelNames(): Promise<string[]> {
		const labels = (await this.#labels?.listLabels()) ?? [];
		return labels.map((label) => label.name);
	}
}
