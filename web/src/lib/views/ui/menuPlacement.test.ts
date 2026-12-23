import { describe, expect, it } from 'vitest';
import { placeMenu } from './menuPlacement';

const VIEW = { width: 1000, height: 800 };
const MENU = { width: 200, height: 300 };
const point = (x: number, y: number) => ({ left: x, right: x, top: y, bottom: y });

describe('placeMenu', () => {
	it('opens at a point, below and to the right', () => {
		expect(placeMenu(point(100, 100), MENU, VIEW, 'start')).toEqual({ left: 100, top: 100 });
	});

	it('stays inside the window at its right and bottom edges', () => {
		expect(placeMenu(point(990, 790), MENU, VIEW, 'start')).toEqual({ left: 792, top: 490 });
	});

	it('opens below a button with the right edges in line, or above without room below', () => {
		const button = { left: 700, right: 736, top: 100, bottom: 136 };
		expect(placeMenu(button, MENU, VIEW, 'end', 4)).toEqual({ left: 536, top: 140 });
		expect(placeMenu({ ...button, top: 700, bottom: 736 }, MENU, VIEW, 'end', 4)).toEqual({ left: 536, top: 396 });
		expect(placeMenu({ ...button, left: 10, right: 46 }, MENU, VIEW, 'end', 4).left).toBe(8);
	});

	it('starts at the margin in a window too small for it', () => {
		expect(placeMenu(point(50, 50), MENU, { width: 150, height: 200 }, 'start')).toEqual({ left: 8, top: 8 });
	});
});
