import { describe, expect, it } from 'vitest';
import { DriveSelection } from './DriveSelection.svelte';

const LISTED = ['a', 'b', 'c', 'd', 'e', 'f'];
const PLAIN = { range: false, add: false };
const SHIFT = { range: true, add: false };
const CTRL = { range: false, add: true };
const BOTH = { range: true, add: true };

function clicks(...steps: Array<[string, typeof PLAIN]>) {
	const selection = new DriveSelection();
	for (const [id, keys] of steps) selection.click(id, keys, LISTED);
	return selection;
}
const ids = (selection: DriveSelection) => [...selection.ids].sort();

describe('DriveSelection clicks', () => {
	it('selects only the clicked item, and Ctrl/Cmd adds or removes one', () => {
		expect(ids(clicks(['a', PLAIN], ['c', PLAIN]))).toEqual(['c']);
		expect(ids(clicks(['a', PLAIN], ['c', CTRL]))).toEqual(['a', 'c']);
		expect(ids(clicks(['a', PLAIN], ['c', CTRL], ['a', CTRL]))).toEqual(['c']);
	});

	it('selects a range down and up', () => {
		expect(ids(clicks(['b', PLAIN], ['e', SHIFT]))).toEqual(['b', 'c', 'd', 'e']);
		expect(ids(clicks(['e', PLAIN], ['b', SHIFT]))).toEqual(['b', 'c', 'd', 'e']);
	});

	it('replaces the range on the next Shift-click, from the same start', () => {
		expect(ids(clicks(['b', PLAIN], ['e', SHIFT], ['c', SHIFT]))).toEqual(['b', 'c']);
		expect(ids(clicks(['c', PLAIN], ['e', SHIFT], ['a', SHIFT]))).toEqual(['a', 'b', 'c']);
	});

	it('starts at the item last added or ticked', () => {
		expect(ids(clicks(['a', PLAIN], ['c', CTRL], ['e', SHIFT]))).toEqual(['c', 'd', 'e']);
		const ticked = new DriveSelection();
		ticked.toggle('d');
		ticked.click('f', SHIFT, LISTED);
		expect(ids(ticked)).toEqual(['d', 'e', 'f']);
	});

	it('adds the range with Ctrl/Cmd', () => {
		expect(ids(clicks(['a', PLAIN], ['c', CTRL], ['d', BOTH]))).toEqual(['a', 'c', 'd']);
	});

	it('selects the clicked item when there is no starting item', () => {
		expect(ids(clicks(['c', SHIFT]))).toEqual(['c']);
		expect(ids(clicks(['b', PLAIN], ['b', CTRL], ['e', SHIFT]))).toEqual(['e']);
		const cleared = clicks(['b', PLAIN]);
		cleared.clear();
		cleared.click('d', SHIFT, LISTED);
		expect(ids(cleared)).toEqual(['d']);
	});

	it('follows the order shown when it is clicked', () => {
		const selection = clicks(['b', PLAIN]);
		selection.click('e', SHIFT, ['f', 'e', 'd', 'a', 'b', 'c']);
		expect(ids(selection)).toEqual(['a', 'b', 'd', 'e']);
	});

	it('selects the clicked item when the starting item is no longer listed', () => {
		const selection = clicks(['b', PLAIN], ['c', CTRL]);
		selection.retain(['a', 'b', 'd', 'e']);
		selection.click('e', SHIFT, ['a', 'b', 'd', 'e']);
		expect(ids(selection)).toEqual(['e']);

		const unlisted = clicks(['b', PLAIN]);
		unlisted.click('e', SHIFT, ['d', 'e']);
		expect(ids(unlisted)).toEqual(['e']);
	});
});

describe('DriveSelection keys', () => {
	it('extends from the focused item, and on from the end of a range', () => {
		const selection = clicks(['b', PLAIN]);
		selection.extend('b', 'c', LISTED);
		selection.extend('c', 'd', LISTED);
		expect(ids(selection)).toEqual(['b', 'c', 'd']);
		selection.extend('d', 'c', LISTED);
		expect(ids(selection)).toEqual(['b', 'c']);
	});

	it('starts anew at a focused item that the last range did not end at', () => {
		const selection = clicks(['a', PLAIN], ['f', CTRL]);
		selection.extend('c', 'd', LISTED);
		expect(ids(selection)).toEqual(['c', 'd']);
		const both = clicks(['b', PLAIN], ['f', CTRL]);
		both.extend('b', 'c', LISTED);
		expect(ids(both)).toEqual(['b', 'c']);
	});

	it('selects all without ever clearing', () => {
		const selection = new DriveSelection();
		selection.selectAll(LISTED);
		selection.selectAll(LISTED);
		expect(ids(selection)).toEqual(LISTED);
	});

	it('acts on the focused item alone when it is not selected, else on the selection', () => {
		const items = LISTED.map((id) => ({ id }));
		const selection = clicks(['a', PLAIN], ['b', CTRL]);
		const acted = (focused: string | null) => selection.actedOn(items, focused).map(({ id }) => id);
		expect(acted('c')).toEqual(['c']);
		expect(acted('a')).toEqual(['a', 'b']);
		expect(acted(null)).toEqual(['a', 'b']);
	});
});
