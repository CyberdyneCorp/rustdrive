import { describe, expect, it } from 'vitest';
import { FakeUploadService } from '$lib/models/upload/FakeUploadService';
import { ApiError } from '$lib/models/problem';
import { UploadQueueVM } from './UploadQueueVM.svelte';

const file = (name: string, size = 100) => new File([new Uint8Array(size)], name);

function setup(maxActive = 2) {
	const service = new FakeUploadService();
	const uploaded: string[] = [];
	const queue = new UploadQueueVM(service, maxActive);
	queue.onUploaded((parentId) => uploaded.push(parentId));
	return { service, queue, uploaded };
}

describe('UploadQueueVM', () => {
	it('runs a few uploads at a time and starts the next when one finishes', () => {
		const { service, queue, uploaded } = setup(2);

		queue.add([file('a'), file('b'), file('c')], 'folder-1');

		expect(queue.entries.map((e) => e.status)).toEqual(['uploading', 'uploading', 'queued']);
		expect(service.started.map((u) => [u.file.name, u.target.parentId])).toEqual([
			['a', 'folder-1'],
			['b', 'folder-1']
		]);

		service.started[0]!.events.onProgress(40, 100);
		expect(queue.entries[0]!.percent).toBe(40);
		service.started[0]!.events.onSuccess();

		expect(queue.entries[0]!.status).toBe('done');
		expect(queue.entries[0]!.percent).toBe(100);
		expect(uploaded).toEqual(['folder-1']);
		expect(queue.entries[2]!.status).toBe('uploading');
	});

	it('pauses, frees the slot, and resumes the same upload', async () => {
		const { service, queue } = setup(1);
		queue.add([file('a'), file('b')], 'f');
		const [a, b] = queue.entries;

		await queue.pause(a!);

		expect(a!.status).toBe('paused');
		expect(service.started[0]!.state).toBe('paused');
		expect(b!.status).toBe('uploading');

		queue.resume(a!);
		expect(a!.status).toBe('queued');
		service.started[1]!.events.onSuccess();

		expect(a!.status).toBe('uploading');
		expect(service.started[0]!.resumes).toBe(1);
		expect(service.started).toHaveLength(2);
	});

	it('cancels a running upload and a queued one', async () => {
		const { service, queue } = setup(1);
		queue.add([file('a'), file('b'), file('c')], 'f');
		const [a, b, c] = queue.entries;

		await queue.cancel(c!);
		await queue.cancel(a!);

		expect(service.started[0]!.state).toBe('cancelled');
		expect(a!.status).toBe('cancelled');
		expect(c!.status).toBe('cancelled');
		expect(b!.status).toBe('uploading');
		expect(service.started).toHaveLength(2);

		queue.clearFinished();
		expect(queue.entries.map((e) => e.name)).toEqual(['b']);
	});

	it('shows a failure and retries it on resume', () => {
		const { service, queue } = setup();
		queue.add([file('a')], 'f');
		const [a] = queue.entries;

		service.started[0]!.events.onError(new ApiError({ status: 413, title: 'That is too large.', code: 'payload_too_large' }));

		expect(a!.status).toBe('failed');
		expect(a!.error?.title).toBe('That is too large.');

		queue.resume(a!);
		expect(a!.status).toBe('uploading');
		expect(a!.error).toBeNull();
		expect(service.started[0]!.resumes).toBe(1);
	});

	it('lists uploads left from before a reload and resumes one when its file is chosen again', async () => {
		const { service, queue } = setup();
		service.storedUploads = [
			{ key: 'k1', name: 'big.iso', size: 100, parentId: 'f', url: 'https://api.example.com/v1/uploads/u1' },
			{ key: 'k2', name: 'old.zip', size: 7, parentId: 'f', url: 'https://api.example.com/v1/uploads/u2' }
		];

		await queue.restore();
		await queue.restore();

		expect(queue.entries.map((e) => [e.name, e.status])).toEqual([
			['big.iso', 'interrupted'],
			['old.zip', 'interrupted']
		]);

		queue.add([file('big.iso', 100)], 'f');
		expect(queue.entries).toHaveLength(2);
		expect(queue.entries[0]!.status).toBe('uploading');
		expect(service.started[0]!.file.name).toBe('big.iso');

		await queue.cancel(queue.entries[1]!);
		expect(service.discarded).toEqual(['k2']);
	});

	it('does not resume an interrupted upload with a file of another size or folder', async () => {
		const { service, queue } = setup();
		service.storedUploads = [{ key: 'k1', name: 'a', size: 100, parentId: 'f', url: 'u' }];
		await queue.restore();

		queue.add([file('a', 99)], 'f');
		queue.add([file('a', 100)], 'g');

		expect(queue.entries.map((e) => e.status)).toEqual(['interrupted', 'uploading', 'uploading']);
	});
});
