/** What a menu opens at, in window coordinates: a button's box, or a point (a box of no size). */
export type Anchor = Pick<DOMRect, 'left' | 'top' | 'right' | 'bottom'>;

interface Size {
	width: number;
	height: number;
}

/** The space kept free between a menu and the window's edges. */
const MARGIN = 8;

function clamp(value: number, size: number, available: number): number {
	return Math.max(MARGIN, Math.min(value, available - size - MARGIN));
}

/**
 * Where a menu goes: below its anchor, or above when there is no room below, and always inside
 * the window. `start` lines up the left edges, `end` the right ones.
 */
export function placeMenu(anchor: Anchor, menu: Size, view: Size, align: 'start' | 'end', gap = 0): { left: number; top: number } {
	const below = anchor.bottom + gap;
	const above = anchor.top - gap - menu.height;
	const fitsBelow = below + menu.height + MARGIN <= view.height;
	return {
		left: clamp(align === 'end' ? anchor.right - menu.width : anchor.left, menu.width, view.width),
		top: clamp(fitsBelow || above < MARGIN ? below : above, menu.height, view.height)
	};
}
