/** Where a movement key goes in a list or grid of items. */
export type Step = 'up' | 'down' | 'left' | 'right' | 'first' | 'last';

/** Up and down in the list, where nothing is beside an item. */
export const LIST_COLUMNS = 1;

/** How many items the first line of a grid holds, from the tops of all tiles. */
export function columnsOf(tops: readonly number[]): number {
	const second = tops.findIndex((top) => top !== tops[0]);
	return second === -1 ? Math.max(tops.length, 1) : second;
}

/**
 * The index `step` leads to from `index`, among `count` items in lines of `columns`; `index` itself
 * where nothing lies that way. From no item (-1) a step enters the list at its start, or its end
 * for "up" and "last".
 */
export function stepFrom(index: number, step: Step, count: number, columns: number): number {
	if (step === 'first') return 0;
	if (step === 'last') return count - 1;
	if (index < 0) return step === 'up' ? count - 1 : 0;
	const column = index % columns;
	const next = { up: index - columns, down: index + columns, left: index - 1, right: index + 1 }[step];
	const leavesLine = (step === 'left' && column === 0) || (step === 'right' && column === columns - 1);
	return leavesLine || next < 0 || next >= count ? index : next;
}

/** Of the items in their order `before`, the one that takes the place at `index`: the next one that stays, else the one before. */
export function successor<T>(before: readonly T[], index: number, stays: (item: T) => boolean): T | undefined {
	return before.slice(index).find(stays) ?? before.slice(0, index).findLast(stays);
}
