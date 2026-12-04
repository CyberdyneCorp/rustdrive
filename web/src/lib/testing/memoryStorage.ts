/** A Web Storage stand-in for tests, so they can inspect everything that was written. */
export class MemoryStorage implements Storage {
	readonly #items = new Map<string, string>();
	/** Every value ever written, including ones removed since. */
	readonly writes: string[] = [];

	get length(): number {
		return this.#items.size;
	}

	clear(): void {
		this.#items.clear();
	}

	getItem(key: string): string | null {
		return this.#items.get(key) ?? null;
	}

	key(index: number): string | null {
		return [...this.#items.keys()][index] ?? null;
	}

	removeItem(key: string): void {
		this.#items.delete(key);
	}

	setItem(key: string, value: string): void {
		this.writes.push(value);
		this.#items.set(key, value);
	}
}
