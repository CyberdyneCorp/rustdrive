import type { AnnotationItem } from '$lib/viewmodels/annotations/AnnotationLayerVM.svelte';
import { rangeOf } from './textOffsets';

/** The `::highlight()` names the text annotations are painted with (see TextSurface). */
export const HIGHLIGHTS = {
	current: 'rustdrive-annotation',
	older: 'rustdrive-annotation-older',
	selected: 'rustdrive-annotation-selected'
} as const;

function highlightName(item: AnnotationItem, selectedId: string | null): string {
	if (item.annotation.id === selectedId) return HIGHLIGHTS.selected;
	return item.older ? HIGHLIGHTS.older : HIGHLIGHTS.current;
}

/**
 * Paints the text ranges of `items` over `container` with the CSS Custom Highlight API, which
 * styles ranges without changing the DOM. Returns the function that removes them. Browsers
 * without the API show no highlights; the annotation list still names each range.
 */
export function paintHighlights(container: Node, items: AnnotationItem[], selectedId: string | null): () => void {
	if (typeof Highlight === 'undefined' || typeof CSS === 'undefined' || !CSS.highlights) return () => undefined;
	const groups = new Map<string, Range[]>(Object.values(HIGHLIGHTS).map((name) => [name, []]));
	for (const item of items) {
		const { anchor } = item.annotation;
		const range = anchor.type === 'text_range' ? rangeOf(container, anchor.start, anchor.end) : null;
		if (range) groups.get(highlightName(item, selectedId))!.push(range);
	}
	for (const [name, ranges] of groups) CSS.highlights.set(name, new Highlight(...ranges));
	return () => {
		for (const name of groups.keys()) CSS.highlights.delete(name);
	};
}
