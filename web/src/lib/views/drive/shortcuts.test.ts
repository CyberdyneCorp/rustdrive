/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from 'vitest';
import { itemCommand, menuKeys } from './shortcuts';

const press = (key: string, modifiers: KeyboardEventInit = {}) => itemCommand(new KeyboardEvent('keydown', { key, ...modifiers }));
const onMac = () => vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');

afterEach(() => vi.restoreAllMocks());

describe('itemCommand', () => {
	it('reads the keys of Windows and Linux', () => {
		expect(press('ArrowDown', { shiftKey: true })).toEqual({ kind: 'step', step: 'down', extend: true });
		expect(press('Home')).toEqual({ kind: 'step', step: 'first', extend: false });
		expect(press('a', { ctrlKey: true })).toEqual({ kind: 'all' });
		expect(['Escape', 'F2', 'Delete'].map((key) => press(key)?.kind)).toEqual(['clear', 'rename', 'trash']);
		expect(menuKeys().trash).toEqual({ text: 'Delete', aria: 'Delete' });
	});

	it('reads the keys of a Mac', () => {
		onMac();
		expect(press('a', { metaKey: true })).toEqual({ kind: 'all' });
		expect(press('Backspace', { metaKey: true })).toEqual({ kind: 'trash' });
		expect(press('Delete')).toEqual({ kind: 'trash' });
		expect(press('a', { ctrlKey: true })).toBeNull();
		expect(menuKeys().trash).toEqual({ text: 'Cmd+Backspace', aria: 'Meta+Backspace' });
	});

	it('leaves other keys and combinations to the browser', () => {
		expect(press('a')).toBeNull();
		expect(press('Backspace')).toBeNull();
		expect(press('Backspace', { ctrlKey: true })).toBeNull();
		// Shift+Delete deletes for good in file managers; here nothing may.
		expect(press('Delete', { shiftKey: true })).toBeNull();
		expect(press('ArrowLeft', { altKey: true })).toBeNull();
		expect(press('a', { ctrlKey: true, altKey: true })).toBeNull();
		expect(press('A', { ctrlKey: true, shiftKey: true })).toBeNull();
	});
});
