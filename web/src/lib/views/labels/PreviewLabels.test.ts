/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeLabelsApi } from '$lib/models/labels/FakeLabelsApi';
import { FakeFileContent, FakeObjectUrls, fakePdfLoader } from '$lib/models/preview/FakePreview';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { FileLabelsVM } from '$lib/viewmodels/labels/FileLabelsVM.svelte';
import { PreviewVM } from '$lib/viewmodels/preview/PreviewVM.svelte';
import PreviewView from '../preview/PreviewView.svelte';

async function openPreview() {
	const files = new FakeDriveApi();
	const drive = files.addDrive('D');
	const file = files.addFile(drive.rootId, 'notes.txt', 5);
	const content = new FakeFileContent();
	content.set(file.id, 'hello');
	const vm = new PreviewVM({
		files,
		content,
		downloader: { download: async () => undefined },
		objectUrls: new FakeObjectUrls(),
		loadPdf: fakePdfLoader(1),
		timers: new FakeTimers()
	});
	const api = new FakeLabelsApi();
	const finance = await api.createLabel({ name: 'finance', color: '#2e7d32' });
	api.addFile(file.id);
	const labels = new FileLabelsVM({ labels: api, timers: new FakeTimers() });
	await Promise.all([vm.open(file.id), labels.open(file.id)]);
	render(PreviewView, { vm, driveId: drive.id, labels });
	return { api, file, finance };
}

describe('labels in the preview', () => {
	it('attaches a label from the catalog and shows it as a chip, with its color', async () => {
		const { api, file } = await openPreview();
		const box = screen.getByTestId('file-labels');
		expect(within(box).getByText('No labels')).toBeInTheDocument();

		await userEvent.type(within(box).getByLabelText('Add label'), 'finance');
		await userEvent.click(within(box).getByRole('button', { name: 'Add' }));

		const chips = within(box).getByRole('list', { name: 'Labels' });
		expect(within(chips).getByText('finance')).toBeInTheDocument();
		expect((chips.querySelector('.swatch') as HTMLElement).style.backgroundColor).toBe('rgb(46, 125, 50)');
		expect((await api.labelsOf(file.id)).map((l) => l.name)).toEqual(['finance']);
		expect(within(box).getByLabelText('Add label')).toHaveValue('');
	});
});
