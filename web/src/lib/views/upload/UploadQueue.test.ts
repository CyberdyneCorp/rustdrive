/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeUploadService } from '$lib/models/upload/FakeUploadService';
import { UploadQueueVM } from '$lib/viewmodels/upload/UploadQueueVM.svelte';
import UploadQueue from './UploadQueue.svelte';
import { droppedFiles } from './uploadDrop';
import { pickedFromInput } from '$lib/models/upload/pickedFile';
import { ApiError } from '$lib/models/problem';

describe('UploadQueue', () => {
	it('shows progress and pauses, resumes and cancels', async () => {
		const service = new FakeUploadService();
		const queue = new UploadQueueVM(service);
		queue.add([new File([new Uint8Array(200)], 'video.mp4')], 'f');
		service.started[0]!.events.onProgress(50, 200);
		render(UploadQueue, { queue });

		const row = screen.getByTestId('upload-entry');
		expect(within(row).getByRole('progressbar').getAttribute('value')).toBe('25');
		expect(row.textContent).toContain('Uploading · 25% of 200 B');

		await userEvent.click(within(row).getByRole('button', { name: 'Pause' }));
		expect(service.started[0]!.state).toBe('paused');
		await userEvent.click(within(row).getByRole('button', { name: 'Resume' }));
		expect(service.started[0]!.state).toBe('running');
		await userEvent.click(within(row).getByRole('button', { name: 'Cancel' }));
		expect(service.started[0]!.state).toBe('cancelled');
		expect(row.textContent).toContain('Cancelled');
	});

	it("shows an upload hook's reason for refusing a file", async () => {
		const service = new FakeUploadService();
		const queue = new UploadQueueVM(service);
		queue.add([new File([new Uint8Array(10)], 'setup.exe')], 'f');
		service.started[0]!.events.onError(
			new ApiError({ status: 422, title: 'Upload rejected', code: 'hook_rejected' }, undefined, { reason: 'executables are not allowed' })
		);
		render(UploadQueue, { queue });

		const row = screen.getByTestId('upload-entry');
		expect(row.textContent).toContain('Rejected by an upload hook');
		expect(within(row).getByTestId('upload-rejection').textContent).toBe('executables are not allowed');
		expect(row.textContent).not.toContain('Upload rejected');
		expect(within(row).getByRole('status').textContent).toContain('executables are not allowed');
	});

	it('shows a cancelled hook-rejected upload as cancelled', async () => {
		const service = new FakeUploadService();
		const queue = new UploadQueueVM(service);
		queue.add([new File([new Uint8Array(10)], 'setup.exe')], 'f');
		service.started[0]!.events.onError(
			new ApiError({ status: 422, title: 'Upload rejected', code: 'hook_rejected' }, undefined, { reason: 'executables are not allowed' })
		);
		render(UploadQueue, { queue });
		const row = screen.getByTestId('upload-entry');

		await userEvent.click(within(row).getByRole('button', { name: 'Cancel' }));

		expect(row.textContent).toContain('Cancelled');
		expect(row.textContent).not.toContain('Rejected by an upload hook');
		expect(within(row).queryByTestId('upload-rejection')).toBeNull();
	});

	it('shows the title of any other failure', async () => {
		const service = new FakeUploadService();
		const queue = new UploadQueueVM(service);
		queue.add([new File([new Uint8Array(10)], 'big.iso')], 'f');
		service.started[0]!.events.onError(new ApiError({ status: 413, title: 'That is too large.' }));
		render(UploadQueue, { queue });

		const row = screen.getByTestId('upload-entry');
		expect(row.textContent).toContain('Failed');
		expect(row.textContent).toContain('That is too large.');
		expect(within(row).queryByTestId('upload-rejection')).toBeNull();
	});

	it('tells the user how to resume an upload interrupted by a reload', async () => {
		const service = new FakeUploadService();
		service.storedUploads = [{ key: 'k', name: 'big.iso', size: 10, parentId: 'f', url: 'u' }];
		const queue = new UploadQueueVM(service);
		await queue.restore();
		render(UploadQueue, { queue });

		expect(screen.getByTestId('upload-entry').textContent).toContain('Interrupted: choose the file again to resume');
	});
});

describe('droppedFiles', () => {
	type FakeEntry = { name: string; isFile: boolean; isDirectory: boolean; [key: string]: unknown };
	const fileEntry = (file: File): FakeEntry => ({
		name: file.name,
		isFile: true,
		isDirectory: false,
		file: (resolve: (file: File) => void) => resolve(file)
	});
	/** A folder whose reader answers in batches of one, as browsers may. */
	const folderEntry = (name: string, children: FakeEntry[]): FakeEntry => ({
		name,
		isFile: false,
		isDirectory: true,
		createReader: () => {
			const left = [...children];
			return { readEntries: (resolve: (batch: FakeEntry[]) => void) => resolve(left.splice(0, 1)) };
		}
	});
	const item = (entry: FakeEntry, file: File | null = null) => ({
		kind: 'file',
		getAsFile: () => file,
		webkitGetAsEntry: () => entry
	});

	it('reads dropped files and the files inside dropped folders with their path', async () => {
		const a = new File(['a'], 'a.txt');
		const b = new File(['b'], 'b.jpg');
		const c = new File(['c'], 'c.jpg');
		const photos = folderEntry('photos', [fileEntry(b), folderEntry('2024', [fileEntry(c)]), folderEntry('empty', [])]);
		const data = { items: [item(fileEntry(a), a), item(photos)], files: [] } as unknown as DataTransfer;

		expect(await droppedFiles(data)).toEqual([
			{ file: a, folders: [] },
			{ file: b, folders: ['photos'] },
			{ file: c, folders: ['photos', '2024'] }
		]);
		expect(await droppedFiles(null)).toEqual([]);
	});

	it('falls back to the file list when there are no items or entries', async () => {
		const a = new File(['a'], 'a.txt');
		expect(await droppedFiles({ items: [], files: [a] } as unknown as DataTransfer)).toEqual([{ file: a, folders: [] }]);
		const noEntry = { kind: 'file', getAsFile: () => a };
		expect(await droppedFiles({ items: [noEntry], files: [a] } as unknown as DataTransfer)).toEqual([{ file: a, folders: [] }]);
	});
});

describe('pickedFromInput', () => {
	it('takes the folder path from a folder picker and none from a file picker', () => {
		const nested = new File(['x'], 'a.jpg');
		Object.defineProperty(nested, 'webkitRelativePath', { value: 'photos/2024/a.jpg' });
		const loose = new File(['y'], 'b.txt');

		expect(pickedFromInput([nested, loose])).toEqual([
			{ file: nested, folders: ['photos', '2024'] },
			{ file: loose, folders: [] }
		]);
	});

	it('names the storage limit that refused a file and the free space', () => {
		const service = new FakeUploadService();
		const queue = new UploadQueueVM(service);
		queue.add([new File([new Uint8Array(10)], 'big.iso')], 'f');
		const body = { scope: 'tenant', limitBytes: 100 * 1024 ** 3, usedBytes: 99 * 1024 ** 3, requiredBytes: 2 * 1024 ** 3 };
		service.started[0]!.events.onError(new ApiError({ status: 507, title: 'Storage quota exceeded', code: 'quota_exceeded' }, undefined, body));
		render(UploadQueue, { queue });

		const row = screen.getByTestId('upload-entry');
		expect(row.textContent).toContain('Failed: storage quota exceeded');
		expect(screen.getByTestId('upload-quota').textContent).toBe("The organization's storage is full: 1.0 GB free.");
	});
});
