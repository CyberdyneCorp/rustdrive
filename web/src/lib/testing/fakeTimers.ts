import type { Timers } from '$lib/viewmodels/ErrorPresenterVM.svelte';

/** Timers that only fire when the test says so. */
export class FakeTimers implements Timers {
	#next = 1;
	readonly pending = new Map<number, { callback: () => void; ms: number }>();

	setTimeout(callback: () => void, ms: number): number {
		const handle = this.#next++;
		this.pending.set(handle, { callback, ms });
		return handle;
	}

	clearTimeout(handle: unknown): void {
		this.pending.delete(handle as number);
	}

	/** Fires every pending timer. */
	flush(): void {
		const due = [...this.pending.values()];
		this.pending.clear();
		for (const timer of due) timer.callback();
	}
}
