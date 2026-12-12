/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import Menu from './Menu.svelte';
import { menuKeyAction } from './menuKeys';

function setup() {
	const rename = vi.fn();
	const labels = vi.fn();
	const remove = vi.fn();
	render(Menu, {
		label: 'More actions for a.txt',
		items: [
			{ label: 'Rename', icon: 'edit', onSelect: rename },
			{ label: 'Labels', name: 'Labels of a.txt', icon: 'tag', onSelect: labels },
			{ label: 'Move to trash', icon: 'trash', danger: true, onSelect: remove }
		]
	});
	const button = screen.getByRole('button', { name: 'More actions for a.txt' });
	return { button, rename, labels, remove };
}

describe('Menu', () => {
	it('is a named button that announces a menu, closed at first', () => {
		const { button } = setup();
		expect(button).toHaveAttribute('aria-haspopup', 'menu');
		expect(button).toHaveAttribute('aria-expanded', 'false');
		expect(button).toHaveAttribute('title', 'More actions for a.txt');
		expect(screen.queryByRole('menu')).toBeNull();
	});

	it('opens with Enter, focuses the first item, closes with Escape and gives focus back', async () => {
		const { button } = setup();
		button.focus();
		await userEvent.keyboard('{Enter}');

		const menu = screen.getByRole('menu', { name: 'More actions for a.txt' });
		expect(button).toHaveAttribute('aria-expanded', 'true');
		expect(button).toHaveAttribute('aria-controls', menu.id);
		expect(screen.getByRole('menuitem', { name: 'Rename' })).toHaveFocus();

		await userEvent.keyboard('{Escape}');
		expect(screen.queryByRole('menu')).toBeNull();
		expect(button).toHaveFocus();
	});

	it('opens with Space', async () => {
		const { button } = setup();
		button.focus();
		await userEvent.keyboard(' ');
		expect(screen.getByRole('menu')).toBeInTheDocument();
	});

	it('moves with the arrow keys, wrapping around, and jumps with Home and End', async () => {
		const { button } = setup();
		button.focus();
		await userEvent.keyboard('{Enter}');

		await userEvent.keyboard('{ArrowDown}');
		expect(screen.getByRole('menuitem', { name: 'Labels of a.txt' })).toHaveFocus();
		await userEvent.keyboard('{ArrowDown}{ArrowDown}');
		expect(screen.getByRole('menuitem', { name: 'Rename' })).toHaveFocus();
		await userEvent.keyboard('{ArrowUp}');
		expect(screen.getByRole('menuitem', { name: 'Move to trash' })).toHaveFocus();
		await userEvent.keyboard('{Home}');
		expect(screen.getByRole('menuitem', { name: 'Rename' })).toHaveFocus();
		await userEvent.keyboard('{End}');
		expect(screen.getByRole('menuitem', { name: 'Move to trash' })).toHaveFocus();
	});

	it('opens on ArrowUp at the last item', async () => {
		const { button } = setup();
		button.focus();
		await userEvent.keyboard('{ArrowUp}');
		expect(screen.getByRole('menuitem', { name: 'Move to trash' })).toHaveFocus();
	});

	it('runs the chosen item with Enter, closes and gives focus back', async () => {
		const { button, labels } = setup();
		button.focus();
		await userEvent.keyboard('{Enter}{ArrowDown}{Enter}');
		expect(labels).toHaveBeenCalledOnce();
		expect(screen.queryByRole('menu')).toBeNull();
		expect(button).toHaveFocus();
	});

	it('runs an item on click', async () => {
		const { button, rename } = setup();
		await userEvent.click(button);
		await userEvent.click(screen.getByRole('menuitem', { name: 'Rename' }));
		expect(rename).toHaveBeenCalledOnce();
	});

	it('closes on a click outside and on Tab', async () => {
		const { button } = setup();
		await userEvent.click(button);
		await userEvent.click(document.body);
		expect(screen.queryByRole('menu')).toBeNull();

		await userEvent.click(button);
		await userEvent.tab();
		expect(screen.queryByRole('menu')).toBeNull();
	});

	it('listens for outside clicks on the window only while open', async () => {
		const add = vi.spyOn(window, 'addEventListener');
		const remove = vi.spyOn(window, 'removeEventListener');
		const pointerdown = (spy: typeof add) => spy.mock.calls.filter(([type]) => type === 'pointerdown');
		try {
			const { button } = setup();
			expect(pointerdown(add)).toHaveLength(0);
			await userEvent.click(button);
			expect(pointerdown(add)).toHaveLength(1);
			await userEvent.keyboard('{Escape}');
			expect(pointerdown(remove)).toHaveLength(1);
		} finally {
			add.mockRestore();
			remove.mockRestore();
		}
	});

	it('keeps Escape from reaching a dialog around it', async () => {
		const outer = vi.fn();
		document.addEventListener('keydown', outer);
		const { button } = setup();
		button.focus();
		await userEvent.keyboard('{Enter}{Escape}');
		document.removeEventListener('keydown', outer);
		expect(outer.mock.calls.filter(([event]) => (event as KeyboardEvent).key === 'Escape')).toHaveLength(0);
	});
});

describe('menuKeyAction', () => {
	it('wraps the arrows and starts from the ends when nothing is focused', () => {
		expect(menuKeyAction('ArrowDown', 2, 3)).toEqual({ kind: 'focus', index: 0 });
		expect(menuKeyAction('ArrowDown', -1, 3)).toEqual({ kind: 'focus', index: 0 });
		expect(menuKeyAction('ArrowUp', 0, 3)).toEqual({ kind: 'focus', index: 2 });
		expect(menuKeyAction('ArrowUp', -1, 3)).toEqual({ kind: 'focus', index: 2 });
	});

	it('closes on Escape with focus back, on Tab without, and ignores other keys', () => {
		expect(menuKeyAction('Escape', 0, 3)).toEqual({ kind: 'close', restoreFocus: true });
		expect(menuKeyAction('Tab', 0, 3)).toEqual({ kind: 'close', restoreFocus: false });
		expect(menuKeyAction('a', 0, 3)).toBeNull();
	});
});
