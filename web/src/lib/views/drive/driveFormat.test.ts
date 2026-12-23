import { expect, it } from 'vitest';
import { listedCount } from './driveFormat';

it('counts the listed items, and says when there are more', () => {
	expect(listedCount(1, false)).toBe('1 item');
	expect(listedCount(12, false)).toBe('12 items');
	expect(listedCount(50, true)).toBe('50+ items');
	expect(listedCount(1, true)).toBe('1+ items');
});
