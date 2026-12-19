/** An IntersectionObserver that reports what the test says is on screen (jsdom has none). */
export class FakeIntersectionObserver implements IntersectionObserver {
	static readonly instances: FakeIntersectionObserver[] = [];
	readonly root = null;
	readonly rootMargin: string;
	readonly thresholds: number[] = [];
	readonly scrollMargin = '0px';
	readonly observed = new Set<Element>();
	readonly #callback: IntersectionObserverCallback;

	constructor(callback: IntersectionObserverCallback, options?: IntersectionObserverInit) {
		this.#callback = callback;
		this.rootMargin = options?.rootMargin ?? '0px';
		FakeIntersectionObserver.instances.push(this);
	}

	observe(target: Element): void {
		this.observed.add(target);
	}

	unobserve(target: Element): void {
		this.observed.delete(target);
	}

	disconnect(): void {
		this.observed.clear();
	}

	takeRecords(): IntersectionObserverEntry[] {
		return [];
	}

	/** Reports the observed `targets` as on (or off) the screen. */
	report(targets: Element[], isIntersecting: boolean): void {
		const entries = targets
			.filter((target) => this.observed.has(target))
			.map((target) => ({ target, isIntersecting }) as IntersectionObserverEntry);
		if (entries.length > 0) this.#callback(entries, this);
	}
}

/** Reports `targets` as on (or off) the screen to every fake observer. */
export function intersect(targets: Element[], isIntersecting = true): void {
	for (const observer of FakeIntersectionObserver.instances) observer.report(targets, isIntersecting);
}
