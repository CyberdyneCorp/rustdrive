import { SvelteSet } from 'svelte/reactivity';

/** The items a user ticked in a list, by ID. */
export class DriveSelection {
	readonly ids = new SvelteSet<string>();

	get size(): number {
		return this.ids.size;
	}

	has(id: string): boolean {
		return this.ids.has(id);
	}

	toggle(id: string): void {
		if (!this.ids.delete(id)) this.ids.add(id);
	}

	/** Selects exactly `ids`; selecting what is already selected clears it ("select all" toggle). */
	toggleAll(ids: readonly string[]): void {
		const all = ids.length > 0 && ids.every((id) => this.ids.has(id));
		this.ids.clear();
		if (!all) for (const id of ids) this.ids.add(id);
	}

	clear(): void {
		this.ids.clear();
	}

	/** Drops IDs that are no longer listed. */
	retain(ids: readonly string[]): void {
		for (const id of [...this.ids]) if (!ids.includes(id)) this.ids.delete(id);
	}

	/** The selected items, in list order. */
	pick<T extends { id: string }>(items: readonly T[]): T[] {
		return items.filter((item) => this.ids.has(item.id));
	}
}
