/** @vitest-environment jsdom */
import { fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import type { Drive } from '$lib/models/drive/types';
import { FakeUploadService } from '$lib/models/upload/FakeUploadService';
import { driveScreen } from '$lib/testing/driveScreen';
import { dragOver, dropOn, FakeDataTransfer, pickUp } from '$lib/testing/fakeDataTransfer';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { DriveBrowserVM, type Layout } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
import DriveBrowserView from './DriveBrowserView.svelte';

vi.mock('$lib/di', () => ({ services: () => ({}) }));

/** Root > Work > (Reports > Old, Plans, report.pdf, a.txt, b.txt); Work is open. */
async function setup(layout: Layout = 'list', access: Drive['access'] = 'write') {
	const api = new FakeDriveApi();
	const drive = api.addDrive('My Drive', access);
	const work = api.addFolder(drive.rootId, 'Work');
	const reports = api.addFolder(work.id, 'Reports');
	api.addFolder(reports.id, 'Old');
	const plans = api.addFolder(work.id, 'Plans');
	for (const name of ['report.pdf', 'a.txt', 'b.txt']) api.addFile(work.id, name);
	const browser = new DriveBrowserVM(api, new FakeTimers());
	await browser.open(drive.id, work.id);
	browser.setLayout(layout);
	const uploads = new FakeUploadService();
	const timers = new FakeTimers();
	const props = driveScreen(api, browser, uploads, timers);
	render(DriveBrowserView, props);
	return { api, drive, work, reports, plans, browser, uploads, timers, ops: props.ops };
}

const contents = () => screen.getByRole('region', { name: 'Folder contents' });
const item = (name: string) => within(contents()).getByRole('checkbox', { name: `Select ${name}` }).closest<HTMLElement>('tr, li')!;
const treeFolder = (name: string) => within(screen.getByRole('navigation', { name: 'Folders' })).getByRole('link', { name });
const crumb = (name: string) => within(screen.getByRole('navigation', { name: 'Breadcrumbs' })).getByText(name);
const names = (api: FakeDriveApi, id: string) => api.children(id).map((file) => file.name).sort();
const highlighted = () => [...document.querySelectorAll('[data-drop-over]')];
/** The toast that says what moved. */
const movedMessage = async () => (await screen.findByText(/^Moved/)).closest<HTMLElement>('[role="status"]')!;
const desktopFiles = (...files: string[]) => new FakeDataTransfer(files.map((name) => new File(['x'], name)));

describe.each<Layout>(['list', 'grid'])('dragging in the %s', (layout) => {
	it('moves a file into a folder, says so and undoes it', async () => {
		const { api, work, reports } = await setup(layout);

		const drag = (await pickUp(item('report.pdf')))!;
		expect(drag.picture).toBe('report.pdf');
		expect(await dragOver(item('Reports'), drag)).toBe(true);
		expect(highlighted()).toEqual([item('Reports')]);
		await dropOn(item('Reports'), drag);

		const message = await movedMessage();
		expect(message).toHaveTextContent('Moved report.pdf to Reports.');
		expect(message).toHaveAttribute('aria-live', 'polite');
		expect(names(api, reports.id)).toEqual(['Old', 'report.pdf']);
		expect(within(contents()).queryByText('report.pdf')).toBeNull();
		expect(highlighted()).toEqual([]);

		await userEvent.click(within(message).getByRole('button', { name: 'Undo' }));
		await waitFor(() => expect(within(contents()).getByText('report.pdf')).toBeInTheDocument());
		expect(names(api, work.id)).toContain('report.pdf');
		expect(screen.queryByText(/^Moved/)).toBeNull();
		expect(contents()).toHaveFocus();
	});

	it('moves the whole selection from one of its items', async () => {
		const { api, reports, browser } = await setup(layout);
		for (const name of ['report.pdf', 'a.txt', 'b.txt']) await userEvent.click(screen.getByLabelText(`Select ${name}`));

		const drag = (await pickUp(item('a.txt')))!;
		expect(drag.picture).toBe('3 items');
		await dropOn(item('Reports'), drag);

		expect(await screen.findByText('Moved 3 items to Reports.')).toBeInTheDocument();
		expect(names(api, reports.id)).toEqual(['Old', 'a.txt', 'b.txt', 'report.pdf']);
		expect(browser.selection.size).toBe(0);
	});

	it('uploads desktop files dropped on a folder into it', async () => {
		const { reports, uploads } = await setup(layout);
		const drag = desktopFiles('one.txt', 'two.txt');

		await dragOver(item('Reports'), drag);
		expect(drag.dropEffect).toBe('copy');
		expect(highlighted()).toEqual([item('Reports')]);
		await dropOn(item('Reports'), drag);

		await waitFor(() => expect(uploads.started).toHaveLength(2));
		expect(uploads.started.map((upload) => upload.target.parentId)).toEqual([reports.id, reports.id]);
	});
});

describe('dragging in the drive browser', () => {
	it('drags only the item under the pointer when it is not selected', async () => {
		const { api, reports, browser } = await setup();
		await userEvent.click(screen.getByLabelText('Select a.txt'));

		await dropOn(item('Reports'), (await pickUp(item('b.txt')))!);

		await screen.findByText('Moved b.txt to Reports.');
		expect(names(api, reports.id)).toEqual(['Old', 'b.txt']);
		expect(browser.selectedItems.map((file) => file.name)).toEqual(['a.txt']);
	});

	it('lists the item whose name is taken and moves the others', async () => {
		const { api, work, reports } = await setup();
		api.addFile(reports.id, 'a.txt');
		for (const name of ['a.txt', 'b.txt']) await userEvent.click(screen.getByLabelText(`Select ${name}`));

		await dropOn(item('Reports'), (await pickUp(item('a.txt')))!);

		expect(await screen.findByText('Moved b.txt to Reports.')).toBeInTheDocument();
		expect(screen.getByTestId('operation-failures')).toHaveTextContent('a.txt');
		expect(names(api, work.id)).toEqual(['Plans', 'Reports', 'a.txt', 'report.pdf']);
	});

	it('does nothing when a folder is dropped on itself or on a file', async () => {
		const { api } = await setup();
		await userEvent.click(screen.getByRole('button', { name: 'Expand Work' }));
		const drag = (await pickUp(item('Reports')))!;

		for (const target of [item('Reports'), item('a.txt'), contents(), treeFolder('Reports'), treeFolder('Work')]) {
			expect(await dragOver(target, drag)).toBe(false);
			expect(highlighted()).toEqual([]);
			await dropOn(target, drag);
		}

		expect(api.calls.filter((call) => call.startsWith('updateFile'))).toEqual([]);
	});

	// Regression: any drag, even of selected text, lit up the list and started an empty upload.
	it('ignores a drag that is neither items nor files', async () => {
		const { uploads, ops } = await setup();
		const upload = vi.spyOn(ops, 'upload');
		const drag = FakeDataTransfer.text('report.pdf');
		await userEvent.click(screen.getByRole('button', { name: 'Expand Work' }));

		for (const target of [contents(), item('Reports'), treeFolder('Reports'), crumb('My Drive')]) {
			expect(await fireEvent.dragOver(target, { dataTransfer: drag }), 'left to the browser').toBe(true);
			expect(highlighted()).toEqual([]);
			await fireEvent.drop(target, { dataTransfer: drag });
		}

		expect(upload).not.toHaveBeenCalled();
		expect(uploads.started).toEqual([]);
	});

	it('uploads files dropped beside the folders into the open folder', async () => {
		const { work, uploads } = await setup();
		const drag = desktopFiles('one.txt');

		await dragOver(item('a.txt'), drag);
		expect(highlighted()).toEqual([contents()]);
		// From the list onto a folder: only the folder is lit.
		await dragOver(item('Reports'), drag);
		expect(highlighted()).toEqual([item('Reports')]);
		await dropOn(item('a.txt'), drag);

		await waitFor(() => expect(uploads.started.map((upload) => upload.target.parentId)).toEqual([work.id]));
	});

	it('keeps files dropped beside the list from opening in the browser', async () => {
		const { uploads } = await setup();
		const drag = desktopFiles('one.txt');
		expect(await fireEvent.dragOver(document.body, { dataTransfer: drag })).toBe(false);
		expect(drag.dropEffect).toBe('none');
		expect(await fireEvent.drop(document.body, { dataTransfer: drag })).toBe(false);
		expect(uploads.started).toEqual([]);
	});

	it('drops on the folder tree and the breadcrumbs, but not on the open folder there', async () => {
		const { api, drive, plans, reports, uploads } = await setup();
		await userEvent.click(screen.getByRole('button', { name: 'Expand Work' }));

		const drag = (await pickUp(item('a.txt')))!;
		expect(await dragOver(treeFolder('Work'), drag)).toBe(false);
		expect(await dragOver(crumb('Work'), drag)).toBe(false);
		await dropOn(treeFolder('Plans'), drag);
		await screen.findByText('Moved a.txt to Plans.');
		expect(names(api, plans.id)).toEqual(['a.txt']);

		await dropOn(crumb('My Drive'), (await pickUp(item('b.txt')))!);
		await screen.findByText('Moved b.txt to My Drive.');
		expect(names(api, drive.rootId)).toEqual(['Work', 'b.txt']);

		await dropOn(treeFolder('Reports'), desktopFiles('one.txt'));
		await waitFor(() => expect(uploads.started.map((upload) => upload.target.parentId)).toEqual([reports.id]));
	});

	it('opens a closed tree folder under a resting drag', async () => {
		const { timers } = await setup();
		await userEvent.click(screen.getByRole('button', { name: 'Expand Work' }));
		await dragOver(treeFolder('Reports'), (await pickUp(item('a.txt')))!);
		expect(within(screen.getByRole('navigation', { name: 'Folders' })).queryByRole('link', { name: 'Old' })).toBeNull();
		timers.flush();
		await waitFor(() => expect(treeFolder('Old')).toBeInTheDocument());
	});

	it('does not drag from controls, the rename form, selected text or by touch', async () => {
		await setup();
		const row = item('a.txt');
		expect(await pickUp(row, within(row).getByRole('checkbox'))).toBeNull();
		expect(await pickUp(row, within(row).getByRole('button', { name: 'Star a.txt' }))).toBeNull();
		expect(await pickUp(within(row).getByText('a.txt'))).toBeNull();
		await fireEvent.pointerDown(row, { pointerType: 'touch' });
		expect(await fireEvent.dragStart(row, { dataTransfer: new FakeDataTransfer() })).toBe(false);
		expect(within(row).getByRole('link', { name: 'a.txt' })).toHaveAttribute('draggable', 'false');
		expect(await pickUp(row)).not.toBeNull();

		await userEvent.click(within(row).getByRole('button', { name: 'More actions for a.txt' }));
		await userEvent.click(screen.getByRole('menuitem', { name: 'Rename' }));
		expect(row).not.toHaveAttribute('draggable');
	});

	it('drags nothing in a drive the user may only read', async () => {
		await setup('list', 'read');
		expect(item('a.txt')).not.toHaveAttribute('draggable');
		expect(within(item('a.txt')).getByRole('link', { name: 'a.txt' })).not.toHaveAttribute('draggable');
	});

	it('keeps the moved message until it is dismissed', async () => {
		await setup();
		await dropOn(item('Reports'), (await pickUp(item('a.txt')))!);
		await userEvent.click(within(await movedMessage()).getByRole('button', { name: 'Dismiss' }));
		expect(screen.queryByText(/^Moved/)).toBeNull();
	});
});
