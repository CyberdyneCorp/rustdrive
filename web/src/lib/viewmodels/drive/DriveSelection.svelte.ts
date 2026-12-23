import { SvelteSet } from 'svelte/reactivity';

/** The keys held during a click on an item. */
export interface ClickKeys {
	/** Shift: everything from the starting item to this one. */
	range: boolean;
	/** Ctrl, or Cmd on a Mac: keep what is selected. */
	add: boolean;
}

/**
 * The items a user selected in a list, by ID. The list's order is its owner's, so whatever
 * depends on it takes the listed IDs.
 */
export class DriveSelection {
	readonly ids = new SvelteSet<string>();
	/** Where a range starts: the last item selected without Shift. */
	#start: string | null = null;
	/** Where the last range ended, or its start: extending with the keys goes on from here. */
	#end: string | null = null;

	/** The item selected last. */
	get last(): string | null {
		return this.#end;
	}

	get size(): number {
		return this.ids.size;
	}

	has(id: string): boolean {
		return this.ids.has(id);
	}

	toggle(id: string): void {
		if (!this.ids.delete(id)) {
			this.ids.add(id);
			this.#startAt(id);
		} else if (id === this.#start || id === this.#end) this.#startAt(null);
	}

	/** Selects only this item. */
	only(id: string): void {
		this.ids.clear();
		this.ids.add(id);
		this.#startAt(id);
	}

	/** A click on an item, outside what it opens or does by itself (K1). */
	click(id: string, keys: ClickKeys, listed: readonly string[]): void {
		if (keys.range) this.selectTo(id, listed, keys.add);
		else if (keys.add) this.toggle(id);
		else this.only(id);
	}

	/**
	 * Selects from the starting item to `id`, in the listed order; `add` keeps what else is
	 * selected. Without a listed starting item it starts at `id` (K2).
	 */
	selectTo(id: string, listed: readonly string[], add = false): void {
		if (this.#start === null || !listed.includes(this.#start)) this.#start = id;
		const [from, to] = [listed.indexOf(this.#start), listed.indexOf(id)].sort((a, b) => a - b) as [number, number];
		if (!add) this.ids.clear();
		for (const each of listed.slice(from, to + 1)) this.ids.add(each);
		this.#end = id;
	}

	/**
	 * Shift with a movement key: extends the selection to `id`. It goes on with the last range
	 * when the focus is at its end, else a new range starts at the focused item (K3).
	 */
	extend(focused: string, id: string, listed: readonly string[]): void {
		if (focused !== this.#end || !this.has(focused)) this.#start = focused;
		this.selectTo(id, listed);
	}

	selectAll(ids: readonly string[]): void {
		for (const id of ids) this.ids.add(id);
	}

	/** Selects exactly `ids`; selecting what is already selected clears it ("select all" toggle). */
	toggleAll(ids: readonly string[]): void {
		const all = ids.length > 0 && ids.every((id) => this.ids.has(id));
		this.clear();
		if (!all) this.selectAll(ids);
	}

	clear(): void {
		this.ids.clear();
		this.#startAt(null);
	}

	/** Drops IDs that are no longer listed. */
	retain(ids: readonly string[]): void {
		for (const id of [...this.ids]) if (!ids.includes(id)) this.ids.delete(id);
		if (this.#start !== null && !ids.includes(this.#start)) this.#startAt(null);
	}

	/** The selected items, in list order. */
	pick<T extends { id: string }>(items: readonly T[]): T[] {
		return items.filter((item) => this.ids.has(item.id));
	}

	/** What a key acts on: the focused item alone when it is not selected, else the selection (K4). */
	actedOn<T extends { id: string }>(items: readonly T[], focused: string | null): T[] {
		if (focused === null || this.has(focused)) return this.pick(items);
		return items.filter((item) => item.id === focused);
	}

	#startAt(id: string | null): void {
		this.#start = id;
		this.#end = id;
	}
}
