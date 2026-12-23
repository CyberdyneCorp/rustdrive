/** @vitest-environment jsdom */
import { fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import axe from 'axe-core';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeLabelsApi } from '$lib/models/labels/FakeLabelsApi';
import { ApiError } from '$lib/models/problem';
import { FakeSearchApi } from '$lib/models/search/FakeSearchApi';
import { driveScreen } from '$lib/testing/driveScreen';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { DriveBrowserVM, type Layout } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
import { SearchVM } from '$lib/viewmodels/search/SearchVM.svelte';
import DriveBrowserView from './DriveBrowserView.svelte';

vi.mock('$lib/di', () => ({ services: () => ({}) }));
vi.mock('$app/navigation', () => ({ goto: vi.fn(async () => undefined) }));

afterEach(() => vi.restoreAllMocks());

/** Work > (1.txt … 6.txt); Work is open. */
async function setup(layout: Layout = 'list') {
	const api = new FakeDriveApi();
	const drive = api.addDrive('My Drive');
	const work = api.addFolder(drive.rootId, 'Work');
	const files = [1, 2, 3, 4, 5, 6].map((n) => api.addFile(work.id, `${n}.txt`, n));
	const browser = new DriveBrowserVM(api, new FakeTimers());
	await browser.open(drive.id, work.id);
	browser.setLayout(layout);
	const searchApi = new FakeSearchApi();
	searchApi.files = files;
	const search = new SearchVM({ search: searchApi, labels: new FakeLabelsApi(), timers: new FakeTimers() });
	const props = { ...driveScreen(api, browser), search };
	const { container } = render(DriveBrowserView, props);
	const trashed = () => api.children(work.id, true).map((file) => file.name).sort();
	const selected = () => browser.selectedItems.map((file) => file.name);
	return { api, work, browser, search, container, ops: props.ops, trashed, selected };
}

const user = userEvent.setup();
const contents = () => screen.getByRole('region', { name: 'Folder contents' });
const link = (name: string) => within(contents()).getByRole('link', { name });
const box = (name: string) => within(contents()).getByRole<HTMLInputElement>('checkbox', { name: `Select ${name}` });
const item = (name: string) => box(name).closest<HTMLElement>('tr, li')!;
/** The free part of an item: its size. */
const free = (name: string) => within(item(name)).getByText(/ B$/);

async function clickWith(modifier: string, target: Element) {
	await user.keyboard(`{${modifier}>}`);
	await user.click(target);
	await user.keyboard(`{/${modifier}}`);
}
const shiftClick = (target: Element) => clickWith('Shift', target);
const ctrlClick = (target: Element) => clickWith('Control', target);
const focus = (name: string) => link(name).focus();
const undo = async () => user.click(await screen.findByRole('button', { name: 'Undo' }));

describe.each<Layout>(['list', 'grid'])('selecting by click in the %s', (layout) => {
	it('selects a range with Shift, and a shorter one after it', async () => {
		const { selected } = await setup(layout);
		await user.click(free('2.txt'));
		await shiftClick(free('5.txt'));
		expect(selected()).toEqual(['2.txt', '3.txt', '4.txt', '5.txt']);
		await shiftClick(free('3.txt'));
		expect(selected()).toEqual(['2.txt', '3.txt']);
		expect(link('3.txt')).toHaveFocus();
	});

	it('adds and removes one item with Ctrl, and a plain click selects only one', async () => {
		const { selected } = await setup(layout);
		await user.click(free('1.txt'));
		await ctrlClick(free('4.txt'));
		expect(selected()).toEqual(['1.txt', '4.txt']);
		await ctrlClick(free('1.txt'));
		expect(selected()).toEqual(['4.txt']);
		await user.click(free('6.txt'));
		expect(selected()).toEqual(['6.txt']);
	});

	it('takes Shift on names and checkboxes, and the boxes show the range', async () => {
		const { selected, browser } = await setup(layout);
		await user.click(box('2.txt'));
		await shiftClick(link('4.txt'));
		expect(selected()).toEqual(['2.txt', '3.txt', '4.txt']);
		// Its box was ticked: the browser unticks it, and the range must tick it again.
		await shiftClick(box('4.txt'));
		await shiftClick(box('5.txt'));
		expect(selected()).toEqual(['2.txt', '3.txt', '4.txt', '5.txt']);
		for (const file of browser.items) expect(box(file.name).checked).toBe(browser.selection.has(file.id));
	});
});

describe('selecting by click', () => {
	it('selects the items between in the new order after sorting', async () => {
		const { selected, browser } = await setup();
		await user.click(free('3.txt'));
		await user.click(screen.getByRole('button', { name: 'Size' }));
		await user.click(screen.getByRole('button', { name: 'Size' }));
		expect(browser.items[0]!.name).toBe('6.txt');
		await shiftClick(free('5.txt'));
		expect(selected()).toEqual(['5.txt', '4.txt', '3.txt']);
	});

	it('leaves names, buttons and the rename form alone', async () => {
		const { selected } = await setup();
		const opened = vi.fn((event: Event) => event.preventDefault());
		link('1.txt').addEventListener('click', opened);
		await user.click(link('1.txt'));
		expect(opened).toHaveBeenCalledOnce();
		await shiftClick(within(item('2.txt')).getByRole('button', { name: 'Star 2.txt' }));
		await user.click(link('3.txt'));
		await user.keyboard('{F2}');
		await user.click(screen.getByLabelText('New name'));
		expect(selected()).toEqual([]);
	});

	it('does not extend the text selection of the page', async () => {
		await setup();
		expect(await fireEvent.mouseDown(free('2.txt'), { shiftKey: true })).toBe(false);
		expect(await fireEvent.mouseDown(free('2.txt')), 'a drag may start').toBe(true);
	});
});

describe('moving with the keys', () => {
	it('goes up, down and to the ends of the list', async () => {
		await setup();
		focus('2.txt');
		await user.keyboard('{ArrowDown}');
		expect(link('3.txt')).toHaveFocus();
		await user.keyboard('{ArrowUp}{ArrowUp}{ArrowUp}');
		expect(link('1.txt')).toHaveFocus();
		await user.keyboard('{End}');
		expect(link('6.txt')).toHaveFocus();
		await user.keyboard('{Home}');
		expect(link('1.txt')).toHaveFocus();
	});

	it('goes to what is above, below and beside in the grid', async () => {
		await setup('grid');
		vi.spyOn(HTMLElement.prototype, 'offsetTop', 'get').mockImplementation(function (this: HTMLElement) {
			return Math.floor([...this.parentElement!.children].indexOf(this) / 4) * 200;
		});
		focus('2.txt');
		await user.keyboard('{ArrowDown}');
		expect(link('6.txt')).toHaveFocus();
		await user.keyboard('{ArrowLeft}');
		expect(link('5.txt')).toHaveFocus();
		await user.keyboard('{ArrowUp}{ArrowRight}');
		expect(link('2.txt')).toHaveFocus();
	});

	it('starts at the first item when none has the focus', async () => {
		await setup();
		expect(document.body).toHaveFocus();
		await user.keyboard('{ArrowDown}');
		expect(link('1.txt')).toHaveFocus();
	});

	it('extends the selection with Shift, and takes it back', async () => {
		const { selected } = await setup();
		await user.click(free('2.txt'));
		await user.keyboard('{Shift>}{ArrowDown}{ArrowDown}{/Shift}');
		expect(selected()).toEqual(['2.txt', '3.txt', '4.txt']);
		await user.keyboard('{Shift>}{ArrowUp}{/Shift}');
		expect(selected()).toEqual(['2.txt', '3.txt']);
		await user.keyboard('{Shift>}{End}{/Shift}');
		expect(selected()).toHaveLength(5);
	});

	it('selects all, twice too, and clears', async () => {
		const { selected } = await setup();
		await user.keyboard('{Control>}aa{/Control}');
		expect(selected()).toHaveLength(6);
		await user.keyboard('{Escape}');
		expect(selected()).toEqual([]);
	});
});

describe('Delete', () => {
	it('trashes the selection, offers Undo and keeps the focus in the folder', async () => {
		const { trashed, browser } = await setup();
		await user.click(free('2.txt'));
		await shiftClick(free('4.txt'));
		await user.keyboard('{Delete}');
		expect(await screen.findByText('Moved 3 items to the trash.')).toBeInTheDocument();
		expect(trashed()).toEqual(['2.txt', '3.txt', '4.txt']);
		await waitFor(() => expect(link('5.txt')).toHaveFocus());

		await undo();
		await waitFor(() => expect(browser.items).toHaveLength(6));
		expect(trashed()).toEqual([]);
		expect(contents()).toHaveFocus();
	});

	it('trashes only the focused item when it is not selected', async () => {
		const { trashed, selected } = await setup();
		await user.click(box('1.txt'));
		await user.click(box('2.txt'));
		focus('6.txt');
		await user.keyboard('{Delete}');
		await waitFor(() => expect(trashed()).toEqual(['6.txt']));
		expect(selected()).toEqual(['1.txt', '2.txt']);
		await waitFor(() => expect(link('5.txt')).toHaveFocus());
	});

	it('leaves alone an item just unticked or Ctrl-clicked out of the selection', async () => {
		const { trashed } = await setup();
		for (const name of ['1.txt', '2.txt', '3.txt']) await user.click(box(name));
		await user.click(box('3.txt'));
		await ctrlClick(free('2.txt'));
		await user.keyboard('{Delete}');
		await waitFor(() => expect(trashed()).toEqual(['1.txt']));
	});

	it('acts once while it is held', async () => {
		const { trashed } = await setup();
		focus('1.txt');
		await user.keyboard('{Delete>5/}');
		await waitFor(() => expect(link('2.txt')).toHaveFocus());
		await user.keyboard('{Delete>5}');
		await waitFor(() => expect(link('3.txt')).toHaveFocus());
		await fireEvent.keyDown(link('3.txt'), { key: 'Delete', repeat: true });
		await user.keyboard('{/Delete}');
		expect(trashed()).toEqual(['1.txt', '2.txt']);
	});

	// The change feed reports our own trash: its reload supersedes the one after the operation.
	it('gives the focus to an item that stays when a newer reload is still under way', async () => {
		const { api, browser, trashed } = await setup();
		const list = api.listChildren.bind(api);
		let release = () => undefined as void;
		vi.spyOn(api, 'listChildren').mockImplementationOnce(async (...args) => {
			vi.mocked(api.listChildren).mockImplementationOnce(async (...later) => {
				await new Promise<void>((resolve) => (release = resolve));
				return list(...later);
			});
			void browser.refresh();
			return list(...args);
		});
		focus('2.txt');
		await user.keyboard('{Delete}');
		await waitFor(() => expect(link('3.txt')).toHaveFocus());
		expect(browser.items, 'the old list still shows').toHaveLength(6);
		release();
		await waitFor(() => expect(browser.items).toHaveLength(5));
		expect(link('3.txt')).toHaveFocus();
		expect(trashed()).toEqual(['2.txt']);
	});

	it('goes to the folder when nothing is left, and stays when nothing was trashed', async () => {
		const { api, trashed } = await setup();
		focus('2.txt');
		api.failNext.set('trashFile', new ApiError({ status: 403, title: 'Forbidden' }));
		await user.keyboard('{Delete}');
		expect(await screen.findByTestId('operation-failures')).toHaveTextContent('2.txt');
		await waitFor(() => expect(link('2.txt')).toHaveFocus());
		expect(screen.queryByText(/to the trash/)).toBeNull();

		await user.keyboard('{Control>}a{/Control}{Delete}');
		await waitFor(() => expect(trashed()).toHaveLength(6));
		await waitFor(() => expect(contents()).toHaveFocus());
	});

	it('never deletes for good, with Shift neither', async () => {
		const { api, trashed } = await setup();
		focus('1.txt');
		await user.keyboard('{Shift>}{Delete}{/Shift}');
		expect(trashed()).toEqual([]);
		await user.keyboard('{Delete}');
		await waitFor(() => expect(trashed()).toEqual(['1.txt']));
		expect(api.calls.filter((call) => /^(deleteFile|emptyTrash)/.test(call))).toEqual([]);
	});

	it('is Cmd+Backspace too on a Mac', async () => {
		vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
		const { trashed } = await setup();
		focus('1.txt');
		await user.keyboard('{Meta>}{Backspace}{/Meta}');
		await waitFor(() => expect(trashed()).toEqual(['1.txt']));
	});

	it('does nothing while an operation runs', async () => {
		const { ops, trashed, selected } = await setup();
		focus('1.txt');
		ops.busy = true;
		await waitFor(async () => {
			await user.keyboard('{Control>}a{/Control}');
			expect(selected()).toEqual([]);
		});
		await user.keyboard('{Delete}{F2}{ArrowDown}');
		expect(link('1.txt')).toHaveFocus();
		expect(trashed()).toEqual([]);
	});
});

it('the focus finds its place after a trash from the menu and the selection bar too', async () => {
	const { trashed } = await setup();
	await user.click(screen.getByRole('button', { name: 'More actions for 2.txt' }));
	await user.click(screen.getByRole('menuitem', { name: 'Trash' }));
	await waitFor(() => expect(link('3.txt')).toHaveFocus());
	await user.click(box('4.txt'));
	await user.click(screen.getByRole('button', { name: 'Trash' }));
	await waitFor(() => expect(link('5.txt')).toHaveFocus());
	expect(trashed()).toEqual(['2.txt', '4.txt']);
});

describe('F2', () => {
	it('renames the focused item, and its name has the focus after it', async () => {
		const { browser } = await setup();
		focus('2.txt');
		await user.keyboard('{F2}');
		expect(screen.getByLabelText('New name')).toHaveFocus();
		await user.keyboard('zebra{Enter}');
		await waitFor(() => expect(link('zebra.txt')).toHaveFocus());
		expect(browser.items.at(-1)!.name).toBe('zebra.txt');
	});

	it('renames the one selected item, and a cancel gives the focus back', async () => {
		await setup();
		await user.click(box('3.txt'));
		contents().focus();
		await user.keyboard('{F2}');
		expect(screen.getByLabelText('New name')).toHaveValue('3.txt');
		expect(screen.getByLabelText('New name')).toHaveFocus();
		await user.click(screen.getByRole('button', { name: 'Cancel' }));
		expect(link('3.txt')).toHaveFocus();
	});

	it('gives up the rename on Escape, and keeps the selection', async () => {
		const { selected } = await setup();
		await user.click(box('3.txt'));
		focus('3.txt');
		await user.keyboard('{F2}zebra{Escape}');
		expect(screen.queryByLabelText('New name')).toBeNull();
		expect(link('3.txt')).toHaveFocus();
		expect(selected()).toEqual(['3.txt']);
	});

	it('does nothing for several items', async () => {
		await setup();
		await user.keyboard('{Control>}a{/Control}{F2}');
		expect(screen.queryByLabelText('New name')).toBeNull();
	});
});

describe('keys elsewhere', () => {
	it('only change the text in the rename form and the search box', async () => {
		const { trashed, selected } = await setup();
		await user.click(box('1.txt'));
		focus('2.txt');
		await user.keyboard('{F2}');
		for (const field of [screen.getByLabelText('New name'), screen.getByRole('combobox', { name: 'Search files' })]) {
			await user.click(field);
			for (const key of ['Delete', 'ArrowDown', 'ArrowUp', 'Home', 'End', 'F2']) {
				expect(await fireEvent.keyDown(field, { key }), key).toBe(true);
			}
			expect(await fireEvent.keyDown(field, { key: 'a', ctrlKey: true })).toBe(true);
			expect(field).toHaveFocus();
		}
		expect(selected()).toEqual(['1.txt']);
		expect(trashed()).toEqual([]);
	});

	it('do nothing in a menu or a dialog, nor on the page behind them', async () => {
		const { trashed, selected } = await setup();
		await user.click(box('1.txt'));
		await fireEvent.contextMenu(item('1.txt'));
		await user.keyboard('{Delete}{Control>}a{/Control}');
		await fireEvent.keyDown(document.body, { key: 'Delete' });
		await user.keyboard('{Escape}');
		expect(selected()).toEqual(['1.txt']);

		await user.click(screen.getByRole('button', { name: 'New folder' }));
		screen.getByRole('button', { name: 'Create' }).focus();
		await user.keyboard('{Delete}{Control>}a{/Control}');
		await fireEvent.keyDown(document.body, { key: 'Delete' });
		await user.keyboard('{Escape}');
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(selected()).toEqual(['1.txt']);
		expect(trashed()).toEqual([]);
	});

	it('do nothing outside the folder, such as on Undo', async () => {
		const { trashed } = await setup();
		focus('1.txt');
		await user.keyboard('{Delete}');
		(await screen.findByRole('button', { name: 'Undo' })).focus();
		await user.keyboard('{Control>}a{/Control}{Delete}');
		expect(trashed()).toEqual(['1.txt']);
	});

	it('only move and rename in search results', async () => {
		const { search, trashed } = await setup();
		await user.type(screen.getByRole('combobox', { name: 'Search files' }), 'name ~ "txt"{Enter}');
		const names = search.items.map((file) => file.name);
		await user.click(free(names[0]!));
		focus(names[0]!);
		await user.keyboard('{Shift>}{ArrowDown}{/Shift}{Control>}a{/Control}{Delete}');
		expect(link(names[1]!)).toHaveFocus();
		expect(search.selection.size).toBe(0);
		expect(trashed()).toEqual([]);
		await user.keyboard('{F2}');
		await user.keyboard('new{Enter}');
		await waitFor(() => expect(screen.queryByLabelText('New name')).toBeNull());
	});
});

describe('finding the keys', () => {
	it('shows them in the menus', async () => {
		await setup();
		await user.click(screen.getByRole('button', { name: 'More actions for 1.txt' }));
		const [rename, trash] = ['Rename', 'Trash'].map((name) => screen.getByRole('menuitem', { name }));
		expect(rename).toHaveTextContent('F2');
		expect(rename).toHaveAttribute('aria-keyshortcuts', 'F2');
		expect(trash).toHaveTextContent('Delete');
		expect(trash).toHaveAttribute('aria-keyshortcuts', 'Delete');
		expect(screen.getByRole('menuitem', { name: 'Copy' })).not.toHaveAttribute('aria-keyshortcuts');
	});

	it.each([
		['Win32', 'Ctrl', 'Delete'],
		['MacIntel', 'Cmd', 'CmdBackspaceorDelete']
	])('lists them in a dialog, written for %s', async (platform, command, trash) => {
		vi.spyOn(navigator, 'platform', 'get').mockReturnValue(platform);
		const { container } = await setup();
		const button = screen.getByRole('button', { name: 'Keyboard shortcuts' });
		await user.click(button);
		const dialog = screen.getByRole('dialog', { name: 'Keyboard shortcuts' });
		const keysOf = (what: string) => within(dialog).getByText(what).nextElementSibling!.textContent!.replace(/[\s+]/g, '');
		expect(keysOf('Select all listed items')).toBe(`${command}A`);
		expect(keysOf('Move to the trash')).toBe(trash);
		const { violations } = await axe.run(container, { rules: { 'color-contrast': { enabled: false } } });
		expect(violations.map((violation) => `${violation.id}: ${violation.nodes[0]?.html}`)).toEqual([]);
		await user.keyboard('{Escape}');
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(button).toHaveFocus();
	});
});
