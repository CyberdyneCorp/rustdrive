/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { createRawSnippet } from 'svelte';
import { describe, expect, it, vi } from 'vitest';
import Badge from './Badge.svelte';
import Button from './Button.svelte';
import EmptyState from './EmptyState.svelte';
import { fileIcon, fileType } from './fileType';
import IconButton from './IconButton.svelte';
import { ICONS } from './icons';
import Spinner from './Spinner.svelte';
import Toast from './Toast.svelte';

const text = (value: string) => createRawSnippet(() => ({ render: () => `<span>${value}</span>` }));

describe('IconButton', () => {
	it('is named by its label, shows it as a tooltip and hides the icon', async () => {
		const onclick = vi.fn();
		render(IconButton, { label: 'Share a.txt', icon: 'share', onclick });
		const button = screen.getByRole('button', { name: 'Share a.txt' });
		expect(button).toHaveAttribute('title', 'Share a.txt');
		expect(button).toHaveAttribute('type', 'button');
		expect(button.querySelector('svg')).toHaveAttribute('aria-hidden', 'true');
		await userEvent.click(button);
		expect(onclick).toHaveBeenCalledOnce();
	});

	it('passes aria-pressed through', () => {
		render(IconButton, { label: 'Star a.txt', icon: 'star', 'aria-pressed': true });
		expect(screen.getByRole('button', { name: 'Star a.txt' })).toHaveAttribute('aria-pressed', 'true');
	});
});

describe('Button', () => {
	it('renders its variant and size classes and keeps its text as the name', () => {
		render(Button, { variant: 'primary', size: 'sm', icon: 'upload', children: text('Upload') });
		const button = screen.getByRole('button', { name: 'Upload' });
		expect(button).toHaveClass('button-primary', 'button-sm');
		expect(button).toHaveAttribute('type', 'button');
	});

	it('can submit a form', () => {
		render(Button, { type: 'submit', children: text('Save') });
		expect(screen.getByRole('button', { name: 'Save' })).toHaveAttribute('type', 'submit');
	});
});

describe('Badge, EmptyState, Spinner, Toast', () => {
	it('tints a label badge with its own color', () => {
		render(Badge, { color: '#ff0000', children: text('finance') });
		const badge = screen.getByText('finance').parentElement!;
		expect(badge.style.getPropertyValue('--badge-color')).toBe('#ff0000');
		expect(badge).not.toHaveAttribute('style', expect.stringContaining('background'));
	});

	it('shows an empty state title and hint', () => {
		render(EmptyState, { icon: 'folder', title: 'This folder is empty.', hint: 'Drop files here.' });
		expect(screen.getByText('This folder is empty.')).toBeInTheDocument();
		expect(screen.getByText('Drop files here.')).toBeInTheDocument();
	});

	it('names the spinner', () => {
		render(Spinner, { label: 'Loading files' });
		expect(screen.getByRole('status', { name: 'Loading files' })).toBeInTheDocument();
	});

	it('announces a toast and dismisses it', async () => {
		const onDismiss = vi.fn();
		render(Toast, { message: 'Link copied', tone: 'success', onDismiss });
		expect(screen.getByRole('status')).toHaveTextContent('Link copied');
		await userEvent.click(screen.getByRole('button', { name: 'Dismiss' }));
		expect(onDismiss).toHaveBeenCalledOnce();
	});
});

describe('fileType', () => {
	const file = (name: string, mimeType?: string) => ({ kind: 'file' as const, name, mimeType });

	it('tells folders, shortcuts and files apart', () => {
		expect(fileType({ kind: 'folder', name: 'Docs' })).toBe('folder');
		expect(fileType({ kind: 'shortcut', name: 'Docs' } as never)).toBe('shortcut');
	});

	it('uses the extension first, then the MIME type', () => {
		expect(fileType(file('Q4 report.PDF'))).toBe('pdf');
		expect(fileType(file('photo.jpeg'))).toBe('image');
		expect(fileType(file('song', 'audio/mpeg'))).toBe('audio');
		expect(fileType(file('clip', 'video/mp4'))).toBe('video');
		expect(fileType(file('backup.tgz'))).toBe('archive');
		expect(fileType(file('main.rs'))).toBe('code');
		expect(fileType(file('notes.txt'))).toBe('document');
		expect(fileType(file('slides', 'application/vnd.openxmlformats-officedocument.presentationml.presentation'))).toBe('document');
		expect(fileType(file('.env'))).toBe('other');
		expect(fileType(file('blob', 'application/octet-stream'))).toBe('other');
	});

	it('has an icon for every type', () => {
		for (const type of ['folder', 'shortcut', 'document', 'pdf', 'image', 'audio', 'video', 'archive', 'code', 'other'] as const) {
			expect(ICONS[fileIcon(type)]).toBeDefined();
		}
	});
});
