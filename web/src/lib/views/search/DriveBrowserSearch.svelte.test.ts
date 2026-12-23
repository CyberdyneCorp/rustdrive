/** @vitest-environment jsdom */
import { fireEvent, render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeLabelsApi } from '$lib/models/labels/FakeLabelsApi';
import { ApiError } from '$lib/models/problem';
import { FakeSearchApi } from '$lib/models/search/FakeSearchApi';
import { driveScreen } from '$lib/testing/driveScreen';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { DriveBrowserVM } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
import { FileLabelsVM } from '$lib/viewmodels/labels/FileLabelsVM.svelte';
import { SearchVM } from '$lib/viewmodels/search/SearchVM.svelte';
import DriveBrowserView from '../drive/DriveBrowserView.svelte';

/** The drive browser with its search box and labels panel, over fakes. */
async function setup() {
	const drives = new FakeDriveApi();
	const drive = drives.addDrive('My Drive');
	const report = drives.addFile(drive.rootId, 'Q4 report.pdf');
	const notes = drives.addFile(drive.rootId, 'notes.txt');
	const labelsApi = new FakeLabelsApi();
	const finance = await labelsApi.createLabel({ name: 'finance', color: '#2e7d32' });
	labelsApi.addFile(report.id);
	labelsApi.addFile(notes.id);
	await labelsApi.attachLabel(report.id, finance.id);
	drives.files.set(report.id, { ...report, labels: [finance] });

	const searchApi = new FakeSearchApi();
	const other = { ...report, id: 'elsewhere', name: 'Q4 budget.xlsx', driveId: 'drive-other', modifiedAt: '2026-12-02T00:00:00Z' };
	searchApi.files = [{ ...report, modifiedAt: '2026-12-01T00:00:00Z' }, other];
	searchApi.labels.set(report.id, [finance]);

	const browser = new DriveBrowserVM(drives, new FakeTimers());
	await browser.open(drive.id);
	const search = new SearchVM({ search: searchApi, labels: labelsApi, timers: new FakeTimers() });
	const props = $state({
		...driveScreen(drives, browser),
		search,
		labels: null as { vm: FileLabelsVM; fileName: string } | null,
		onOpenLabels: (file: { id: string; name: string }) => {
			const vm = new FileLabelsVM({ labels: labelsApi, onChanged: () => void browser.refresh(), timers: new FakeTimers() });
			props.labels = { vm, fileName: file.name };
			void vm.open(file.id);
		},
		onCloseLabels: () => (props.labels = null)
	});
	render(DriveBrowserView, props);
	return { drive, report, finance, browser, search, searchApi, labelsApi };
}

/** Labels is an item of the row's "More actions" menu. */
async function openLabels(name: string) {
	await userEvent.click(screen.getByRole('button', { name: `More actions for ${name}` }));
	await userEvent.click(screen.getByRole('menuitem', { name: `Labels of ${name}` }));
}

async function searchFor(query: string) {
	await userEvent.type(screen.getByRole('combobox', { name: 'Search files' }), `${query}{Enter}`);
}

describe('drive browser search and labels', () => {
	it('shows label chips on listed items', async () => {
		await setup();

		const row = screen.getByText(/Q4 report\.pdf/).closest('tr')!;
		expect(within(within(row).getByRole('list', { name: 'Labels' })).getByText('finance')).toBeInTheDocument();
		expect(within(screen.getByText(/notes\.txt/).closest('tr')!).queryByRole('list', { name: 'Labels' })).toBeNull();
	});

	it('replaces the folder with results in the list view, linking each into its own drive', async () => {
		const { report, drive } = await setup();

		await searchFor('name ~ "q4"');

		const results = screen.getByRole('region', { name: 'Search results' });
		const rows = within(results).getAllByRole('row').slice(1);
		expect(rows.map((r) => within(r).getByRole('link').textContent)).toEqual(['Q4 budget.xlsx', 'Q4 report.pdf']);
		expect(within(results).getByRole('link', { name: /Q4 budget/ }).getAttribute('href')).toBe('/drives/drive-other/files/elsewhere');
		expect(within(results).getByRole('link', { name: /Q4 report/ }).getAttribute('href')).toBe(`/drives/${drive.id}/files/${report.id}`);
		expect(within(rows[1]!).getByText('finance')).toBeInTheDocument();
		expect(screen.queryByText(/notes\.txt/)).toBeNull();
		expect(results.textContent).not.toMatch(/\d+ results?/);
	});

	it('shows results in the grid view too, and goes back to the folder', async () => {
		const { browser } = await setup();
		browser.setLayout('grid');

		await searchFor('name ~ "budget"');

		const results = screen.getByRole('region', { name: 'Search results' });
		expect(within(results).getAllByRole('listitem').map((li) => li.querySelector('.item-name')?.textContent)).toEqual([
			'Q4 budget.xlsx'
		]);
		await userEvent.click(screen.getByRole('button', { name: 'Back to folder' }));
		expect(screen.queryByRole('region', { name: 'Search results' })).toBeNull();
		expect(screen.getByText(/notes\.txt/)).toBeInTheDocument();
	});

	it('offers no drag, Move, Copy or Trash on results, in no menu', async () => {
		const { browser, search } = await setup();
		await searchFor('name ~ "q4"');
		const results = screen.getByRole('region', { name: 'Search results' });
		for (const item of search.items) search.selection.toggle(item.id);
		const row = within(results).getByText('Q4 report.pdf').closest('tr')!;
		const offered = () => screen.getAllByRole('menuitem').map((item) => item.querySelector('span')?.textContent);

		expect(row).not.toHaveAttribute('draggable');
		await fireEvent.contextMenu(row);
		expect(screen.getByRole('menu', { name: 'Actions for Q4 report.pdf' })).toBeInTheDocument();
		expect(offered()).toEqual(['Open', 'Star', 'Share', 'Download', 'Rename', 'Labels', 'Versions']);
		await userEvent.keyboard('{Escape}');
		await userEvent.click(within(row).getByRole('button', { name: 'More actions for Q4 report.pdf' }));
		expect(offered()).toEqual(['Rename', 'Labels', 'Versions']);
		await userEvent.keyboard('{Escape}');

		// Results are of no folder: beside them there is nothing to add to.
		await fireEvent.contextMenu(screen.getByRole('region', { name: 'Folder contents' }));
		expect(screen.queryByRole('menu')).toBeNull();
		expect(browser.selection.size).toBe(0);
	});

	it('says when nothing matches', async () => {
		await setup();

		await searchFor('name ~ "nothing"');

		expect(within(screen.getByRole('region', { name: 'Search results' })).getByText('No files match.')).toBeInTheDocument();
	});

	it('shows a failed first search with a retry that brings the results up', async () => {
		const { searchApi } = await setup();
		const real = searchApi.search.bind(searchApi);
		searchApi.search = () => Promise.reject(new ApiError({ status: 503, title: 'Search is unavailable.', code: 'unavailable' }));

		await searchFor('name ~ "q4"');

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('Search is unavailable.');
		expect(screen.queryByRole('region', { name: 'Search results' })).toBeNull();
		expect(screen.getByRole('button', { name: 'Search' })).toBeEnabled();

		searchApi.search = real;
		await userEvent.click(within(alert).getByRole('button', { name: 'Retry' }));
		const results = await screen.findByRole('region', { name: 'Search results' });
		expect(within(results).getAllByRole('row')).toHaveLength(3);
		expect(screen.queryByRole('alert')).toBeNull();
	});

	it('attaches and detaches labels from the labels panel, and the listing follows', async () => {
		const { labelsApi, report } = await setup();
		await labelsApi.createLabel({ name: 'legal', color: '#000000' });

		await openLabels('notes.txt');
		const panel = screen.getByRole('complementary', { name: 'Labels of notes.txt' });
		expect(await within(panel).findByText('No labels')).toBeInTheDocument();
		expect(within(panel).queryByRole('alert')).toBeNull();
		await userEvent.click(within(panel).getByRole('button', { name: 'Close' }));

		await openLabels('Q4 report.pdf');
		const reportPanel = await screen.findByRole('complementary', { name: 'Labels of Q4 report.pdf' });
		await within(reportPanel).findByText('finance');
		await userEvent.type(within(reportPanel).getByLabelText('Add label'), 'legal');
		await userEvent.click(within(reportPanel).getByRole('button', { name: 'Add' }));
		expect((await labelsApi.labelsOf(report.id)).map((l) => l.name)).toEqual(['finance', 'legal']);

		await userEvent.click(within(reportPanel).getByRole('button', { name: 'Remove label finance' }));
		expect((await labelsApi.labelsOf(report.id)).map((l) => l.name)).toEqual(['legal']);
		expect(within(reportPanel).queryByText('finance')).toBeNull();
	});

	it('shows a viewer the labels without the controls', async () => {
		const { labelsApi, report } = await setup();
		labelsApi.readOnly.add(report.id);

		await openLabels('Q4 report.pdf');
		const panel = await screen.findByRole('complementary', { name: 'Labels of Q4 report.pdf' });
		await userEvent.click(await within(panel).findByRole('button', { name: 'Remove label finance' }));

		expect(await within(panel).findByText('You can see these labels but not change them.')).toBeInTheDocument();
		expect(within(panel).queryByRole('button', { name: /Remove label/ })).toBeNull();
		expect(within(panel).queryByLabelText('Add label')).toBeNull();
		expect(within(panel).getByText('finance')).toBeInTheDocument();
	});
});
