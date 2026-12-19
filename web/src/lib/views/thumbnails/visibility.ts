import type { ActionReturn } from 'svelte/action';

/** Called with true when the element comes on or near the screen, and false when it leaves. */
export type VisibilityHandler = (visible: boolean) => void;

/** "Near the screen": tiles this far below or above it are asked for too. */
export const NEAR_SCREEN = '200px';

const handlers = new WeakMap<Element, VisibilityHandler>();
let observer: IntersectionObserver | null = null;

/** One observer for every tile of the page. */
function sharedObserver(): IntersectionObserver {
	observer ??= new IntersectionObserver(
		(entries) => {
			for (const entry of entries) handlers.get(entry.target)?.(entry.isIntersecting);
		},
		{ rootMargin: NEAR_SCREEN }
	);
	return observer;
}

/**
 * Reports when `node` comes on or near the screen, and that it left when it is removed. Without
 * IntersectionObserver (an old browser) the node counts as shown.
 */
export function visibility(node: Element, onChange: VisibilityHandler): ActionReturn<VisibilityHandler> {
	if (typeof IntersectionObserver === 'undefined') {
		onChange(true);
		return { destroy: () => onChange(false) };
	}
	handlers.set(node, onChange);
	sharedObserver().observe(node);
	return {
		update: (next) => void handlers.set(node, next),
		destroy: () => {
			handlers.get(node)?.(false);
			handlers.delete(node);
			observer?.unobserve(node);
		}
	};
}
