/** @vitest-environment jsdom */
import { fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import axe from 'axe-core';
import { describe, expect, it, vi } from 'vitest';
import { goto } from '$app/navigation';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { driveScreen } from '$lib/testing/driveScreen';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { DriveBrowserVM, type Layout } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
import DriveBrowserView from './DriveBrowserView.svelte';

vi.mock('$lib/di', () => ({ services: () => ({}) }));
vi.mock('$app/navigation', () => ({ goto: vi.fn(async () => undefined) }));

async function setup(layout: Layout = 'list') {
	const api = new FakeDriveApi();
	const drive = api.addDrive('My Drive');
	const docs = api.addFolder(drive.rootId, 'Docs');
	const files = ['report.pdf', 'a.txt', 'b.txt'].map((name) => api.addFile(drive.rootId, name));
	const browser = new DriveBrowserVM(api, new FakeTimers());
	await browser.open(drive.id);
	browser.setLayout(layout);
	const onOpenShare = vi.fn();
	const props = { ...driveScreen(api, browser), onOpenShare, onOpenLabels: vi.fn(), onOpenStorage: vi.fn() };
	const { container } = render(DriveBrowserView, props);
	return { api, drive, docs, report: files[0]!, browser, onOpenShare, container, ops: props.ops };
}

const contents = () => screen.getByRole('region', { name: 'Folder contents' });
const item = (name: string) => within(contents()).getByRole('checkbox', { name: `Select ${name}` }).closest<HTMLElement>('tr, li')!;
/** The entries' labels, without the keys shown beside them. */
const entries = () => screen.getAllByRole('menuitem').map((entry) => entry.querySelector('span')?.textContent);
const choose = (name: string) => userEvent.click(screen.getByRole('menuitem', { name }));
const names = (api: FakeDriveApi, id: string, trashed = false) => api.children(id, trashed).map((file) => file.name).sort();

async function select(...files: string[]) {
	for (const name of files) await userEvent.click(screen.getByLabelText(`Select ${name}`));
}

async function pickFolder(title: string, folder: string, confirm: string) {
	const dialog = screen.getByRole('dialog', { name: title });
	await userEvent.click(await within(dialog).findByRole('button', { name: folder }));
	await userEvent.click(within(dialog).getByRole('button', { name: confirm }));
}

const MORE = ['Rename', 'Move', 'Copy', 'Labels', 'Versions', 'Storage', 'Trash'];

describe.each<Layout>(['list', 'grid'])('right-click menus in the %s', (layout) => {
	it('renames the item that was right-clicked', async () => {
		await setup(layout);
		expect(await fireEvent.contextMenu(item('report.pdf')), 'the browser menu stays away').toBe(false);
		expect(screen.getByRole('menu', { name: 'Actions for report.pdf' })).toBeInTheDocument();
		await choose('Rename');
		expect(within(item('report.pdf')).getByLabelText('New name')).toHaveValue('report.pdf');
		expect(screen.queryByRole('menu')).toBeNull();
	});

	it('opens at the focused name with Shift+F10, and Escape gives the focus back', async () => {
		await setup(layout);
		const link = within(item('report.pdf')).getByRole('link', { name: 'report.pdf' });
		link.focus();
		await userEvent.keyboard('{Shift>}{F10}{/Shift}');
		expect(screen.getByRole('menu', { name: 'Actions for report.pdf' })).toBeInTheDocument();
		expect(screen.getByRole('menuitem', { name: 'Open' })).toHaveFocus();
		await userEvent.keyboard('{Escape}');
		expect(screen.queryByRole('menu')).toBeNull();
		expect(link).toHaveFocus();
	});
});

describe('right-click menus', () => {
	it('hold the same actions as "More actions", after those of the row itself', async () => {
		await setup();
		await fireEvent.contextMenu(item('report.pdf'));
		expect(entries()).toEqual(['Open', 'Star', 'Share', 'Download', ...MORE]);
		await userEvent.keyboard('{Escape}');
		await userEvent.click(screen.getByRole('button', { name: 'More actions for report.pdf' }));
		expect(entries()).toEqual(MORE);
		await userEvent.keyboard('{Escape}');
		await fireEvent.contextMenu(item('Docs'));
		expect(entries()).toEqual(['Open', 'Star', 'Share', 'Rename', 'Move', 'Copy', 'Labels', 'Trash']);
	});

	it('open, star and share the item', async () => {
		const { drive, docs, report, browser, onOpenShare } = await setup();
		await fireEvent.contextMenu(item('Docs'));
		await choose('Open');
		expect(goto).toHaveBeenLastCalledWith(`/drives/${drive.id}/folders/${docs.id}`);
		await fireEvent.contextMenu(item('report.pdf'));
		await choose('Open');
		expect(goto).toHaveBeenLastCalledWith(`/drives/${drive.id}/files/${report.id}`);
		await fireEvent.contextMenu(item('report.pdf'));
		await choose('Share');
		expect(onOpenShare).toHaveBeenCalledWith(expect.objectContaining({ name: 'report.pdf' }));
		await fireEvent.contextMenu(item('report.pdf'));
		await choose('Star');
		await waitFor(() => expect(browser.items.find((file) => file.id === report.id)?.starred).toBe(true));
		await fireEvent.contextMenu(item('report.pdf'));
		expect(entries()).toContain('Unstar');
	});

	it('trash the whole selection from one of its items', async () => {
		const { api, drive } = await setup();
		await select('report.pdf', 'a.txt', 'b.txt');
		await fireEvent.contextMenu(item('a.txt'));
		expect(screen.getByRole('menu', { name: 'Actions for 3 selected items' })).toBeInTheDocument();
		expect(entries()).toEqual(['Move', 'Copy', 'Trash']);
		await choose('Trash');
		await waitFor(() => expect(names(api, drive.rootId, true)).toEqual(['a.txt', 'b.txt', 'report.pdf']));
	});

	it('act on an item outside the selection alone, and the selection stays', async () => {
		const { api, drive, browser } = await setup();
		await select('a.txt', 'b.txt');
		await fireEvent.contextMenu(item('report.pdf'));
		await choose('Trash');
		await waitFor(() => expect(names(api, drive.rootId, true)).toEqual(['report.pdf']));
		expect(browser.selectedItems.map((file) => file.name)).toEqual(['a.txt', 'b.txt']);
	});

	it('add to the folder from its empty area', async () => {
		const { api, drive } = await setup();
		const clicked: string[] = [];
		vi.spyOn(HTMLInputElement.prototype, 'click').mockImplementation(function (this: HTMLInputElement) {
			clicked.push(this.closest('label')!.textContent!.trim());
		});

		await fireEvent.contextMenu(contents());
		expect(entries()).toEqual(['New folder', 'Upload files', 'Upload folder']);
		await choose('Upload files');
		await fireEvent.contextMenu(contents());
		await choose('Upload folder');
		expect(clicked).toEqual(['Upload files', 'Upload folder']);

		await fireEvent.contextMenu(contents());
		await choose('New folder');
		await userEvent.type(screen.getByLabelText('Folder name'), 'New');
		await userEvent.click(screen.getByRole('button', { name: 'Create' }));
		await waitFor(() => expect(names(api, drive.rootId)).toContain('New'));
	});

	it("leave the browser's menu for Shift, text fields, and links and buttons beside the items", async () => {
		await setup();
		expect(await fireEvent.contextMenu(item('a.txt'), { shiftKey: true })).toBe(true);
		expect(await fireEvent.contextMenu(contents(), { shiftKey: true })).toBe(true);
		expect(await fireEvent.contextMenu(screen.getByRole('button', { name: 'New folder' }))).toBe(true);
		await userEvent.click(screen.getByRole('button', { name: 'More actions for a.txt' }));
		await choose('Rename');
		const field = screen.getByLabelText('New name');
		expect(await fireEvent.contextMenu(field)).toBe(true);
		expect(await fireEvent.keyDown(field, { key: 'F10', shiftKey: true })).toBe(true);
		expect(screen.queryByRole('menu')).toBeNull();
	});

	it('open with the Menu key, and other keys do nothing', async () => {
		await setup();
		const star = screen.getByRole('button', { name: 'Star a.txt' });
		star.focus();
		await userEvent.keyboard('{F10}');
		expect(screen.queryByRole('menu')).toBeNull();
		await userEvent.keyboard('{ContextMenu}');
		// The browser's own event for the key then reaches the open menu and changes nothing.
		expect(await fireEvent.contextMenu(document.activeElement!)).toBe(false);
		expect(screen.getAllByRole('menu')).toHaveLength(1);
		await userEvent.keyboard('{Escape}');
		expect(star).toHaveFocus();
	});

	it('have no accessibility violations', async () => {
		const { container } = await setup();
		const check = async () => {
			expect(screen.getByRole('menu')).toBeInTheDocument();
			const { violations } = await axe.run(container, { rules: { 'color-contrast': { enabled: false } } });
			expect(violations.map((violation) => `${violation.id}: ${violation.nodes[0]?.html}`)).toEqual([]);
			await userEvent.keyboard('{Escape}');
		};
		await fireEvent.contextMenu(item('report.pdf'));
		await check();
		await fireEvent.contextMenu(contents());
		await check();
		await userEvent.click(screen.getByRole('button', { name: 'More actions for report.pdf' }));
		await check();
		await select('a.txt', 'b.txt');
		await fireEvent.contextMenu(item('a.txt'));
		await check();
	});
});

describe('Move, Copy and Trash in "More actions"', () => {
	async function more(name: string, action: string) {
		await userEvent.click(screen.getByRole('button', { name: `More actions for ${name}` }));
		await choose(action);
	}

	it('move one item, and the selection stays', async () => {
		const { api, docs, browser } = await setup();
		await select('a.txt', 'b.txt');
		await more('report.pdf', 'Move');
		await pickFolder('Move to folder', 'Docs', 'Move here');
		await waitFor(() => expect(names(api, docs.id)).toEqual(['report.pdf']));
		expect(await screen.findByText('Moved report.pdf to Docs.')).toBeInTheDocument();
		expect(browser.selection.size).toBe(2);
	});

	it('copy and trash one item', async () => {
		const { api, drive, docs } = await setup();
		await more('report.pdf', 'Copy');
		await pickFolder('Copy to folder', 'Docs', 'Copy here');
		await waitFor(() => expect(names(api, docs.id)).toEqual(['report.pdf']));
		await more('report.pdf', 'Trash');
		await waitFor(() => expect(names(api, drive.rootId, true)).toEqual(['report.pdf']));
	});
});
