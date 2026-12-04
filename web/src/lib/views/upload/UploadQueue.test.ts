/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeUploadService } from '$lib/models/upload/FakeUploadService';
import { UploadQueueVM } from '$lib/viewmodels/upload/UploadQueueVM.svelte';
import UploadQueue from './UploadQueue.svelte';
import { droppedFiles } from './uploadDrop';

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
	const item = (file: File, isDirectory = false) => ({
		kind: 'file',
		getAsFile: () => file,
		webkitGetAsEntry: () => ({ isDirectory })
	});

	it('keeps dropped files and skips dropped folders', () => {
		const a = new File(['a'], 'a.txt');
		const folder = new File([], 'photos');
		const data = { items: [item(a), item(folder, true)], files: [a, folder] } as unknown as DataTransfer;
		expect(droppedFiles(data)).toEqual([a]);
		expect(droppedFiles(null)).toEqual([]);
	});

	it('falls back to the file list when there are no items', () => {
		const a = new File(['a'], 'a.txt');
		expect(droppedFiles({ items: [], files: [a] } as unknown as DataTransfer)).toEqual([a]);
	});
});
