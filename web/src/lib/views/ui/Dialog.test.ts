/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { createRawSnippet } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import Dialog from './Dialog.svelte';

const children = createRawSnippet(() => ({
	render: () => '<form><label>Name <input /></label><button type="submit">Save</button></form>'
}));

const autofocused = createRawSnippet(() => ({
	render: () => '<form><label>Folder name <input autofocus /></label><button type="submit">Create</button></form>'
}));

function opener(): HTMLButtonElement {
	const button = document.createElement('button');
	button.textContent = 'Open';
	document.body.append(button);
	button.focus();
	return button;
}

afterEach(() => document.body.replaceChildren());

describe('Dialog', () => {
	it('is a modal native dialog labelled by its title and described by its line', () => {
		render(Dialog, { title: 'Rename “a.txt”', description: 'Choose a new name.', onClose: vi.fn(), children });
		const dialog = screen.getByRole('dialog', { name: 'Rename “a.txt”' });
		expect(dialog.tagName).toBe('DIALOG');
		expect(dialog).toHaveAttribute('open');
		expect(dialog).toHaveAttribute('aria-modal', 'true');
		expect(screen.getByText('Choose a new name.')).toBeInTheDocument();
	});

	it('opens with showModal where the browser has it', () => {
		const showModal = vi.fn(function (this: HTMLDialogElement) {
			this.setAttribute('open', '');
		});
		Object.defineProperty(HTMLDialogElement.prototype, 'showModal', { value: showModal, configurable: true });
		try {
			render(Dialog, { title: 'T', onClose: vi.fn(), children });
			expect(showModal).toHaveBeenCalledOnce();
		} finally {
			delete (HTMLDialogElement.prototype as Partial<HTMLDialogElement>).showModal;
		}
	});

	it('moves focus inside and keeps Tab there', async () => {
		render(Dialog, { title: 'T', onClose: vi.fn(), children });
		const dialog = screen.getByRole('dialog');
		expect(screen.getByRole('button', { name: 'Close' })).toHaveFocus();

		await userEvent.tab();
		await userEvent.tab();
		expect(screen.getByRole('button', { name: 'Save' })).toHaveFocus();
		await userEvent.tab();
		expect(screen.getByRole('button', { name: 'Close' })).toHaveFocus();
		await userEvent.tab({ shift: true });
		expect(screen.getByRole('button', { name: 'Save' })).toHaveFocus();
		expect(dialog.contains(document.activeElement)).toBe(true);
	});

	it('starts on the control marked autofocus, not the Close button', () => {
		render(Dialog, { title: 'New folder', onClose: vi.fn(), children: autofocused });
		expect(screen.getByRole('textbox', { name: 'Folder name' })).toHaveFocus();
	});

	it('closes on Escape and on the Close button', async () => {
		const onClose = vi.fn();
		render(Dialog, { title: 'T', onClose, children });
		await userEvent.keyboard('{Escape}');
		expect(onClose).toHaveBeenCalledOnce();
		await userEvent.click(screen.getByRole('button', { name: 'Close' }));
		expect(onClose).toHaveBeenCalledTimes(2);
	});

	it('keeps the browser from closing it on cancel, so its owner decides', () => {
		render(Dialog, { title: 'T', onClose: vi.fn(), children });
		const cancel = new Event('cancel', { cancelable: true });
		screen.getByRole('dialog').dispatchEvent(cancel);
		expect(cancel.defaultPrevented).toBe(true);
	});

	it('gives focus back to the opener when it goes away', () => {
		const button = opener();
		const { unmount } = render(Dialog, { title: 'T', onClose: vi.fn(), children });
		expect(button).not.toHaveFocus();
		unmount();
		expect(button).toHaveFocus();
	});
});
