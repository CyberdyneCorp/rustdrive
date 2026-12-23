import { describe, expect, it } from 'vitest';
import { columnsOf, stepFrom, successor, type Step } from './itemNavigation';

describe('stepFrom', () => {
	it('moves in a list and stays at its ends', () => {
		const to = (from: number, step: Step) => stepFrom(from, step, 3, 1);
		expect([to(0, 'down'), to(2, 'down'), to(1, 'up'), to(0, 'up')]).toEqual([1, 2, 0, 0]);
		expect([to(1, 'first'), to(1, 'last')]).toEqual([0, 2]);
	});

	it('moves in a grid to what is above, below and beside', () => {
		// 0 1 2
		// 3 4
		const to = (from: number, step: Step) => stepFrom(from, step, 5, 3);
		expect([to(1, 'down'), to(4, 'up'), to(0, 'right'), to(4, 'left')]).toEqual([4, 1, 1, 3]);
		expect([to(2, 'right'), to(3, 'left'), to(2, 'down'), to(4, 'right'), to(1, 'up')]).toEqual([2, 3, 2, 4, 1]);
	});

	it('enters the list when no item has the focus', () => {
		expect((['down', 'right', 'first', 'up', 'last'] as Step[]).map((step) => stepFrom(-1, step, 4, 2))).toEqual([0, 0, 0, 3, 3]);
	});
});

it('columnsOf counts the tiles of the first line', () => {
	expect(columnsOf([10, 10, 10, 90, 90])).toBe(3);
	expect(columnsOf([10, 10])).toBe(2);
	expect(columnsOf([])).toBe(1);
});

it('successor is the item that takes the place, else the one before', () => {
	const without = (...gone: string[]) => (item: string) => !gone.includes(item);
	const before = ['a', 'b', 'c', 'd'];
	expect(successor(before, 1, without('b'))).toBe('c');
	expect(successor(before, 1, without('b', 'c'))).toBe('d');
	expect(successor(before, 2, without('c', 'd'))).toBe('b');
	expect(successor(before, 1, without())).toBe('b');
	expect(successor(before, 0, without(...before))).toBeUndefined();
});
