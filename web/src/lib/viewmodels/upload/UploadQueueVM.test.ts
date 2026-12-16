import { describe, expect, it } from 'vitest';
import { FakeUploadService } from '$lib/models/upload/FakeUploadService';
import { blobFileReader, FakeTusServer } from '$lib/models/upload/fakeTusServer';
import { TusUploadService } from '$lib/models/upload/TusUploadService';
import { UploadUrlStorage } from '$lib/models/upload/uploadStorage';
import { ApiError, apiErrorFromResponse } from '$lib/models/problem';
import { MemoryStorage } from '$lib/testing/memoryStorage';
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
		expect(a!.rejection).toBeNull();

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

	describe('a file an upload hook rejects', () => {
		const rejection = (reason: string) =>
			JSON.stringify({ title: 'Upload rejected', status: 422, code: 'hook_rejected', reason });

		it('is marked failed with the reason from the 422 of a simple upload', async () => {
			const { service, queue, uploaded } = setup();
			queue.add([file('setup.exe')], 'f');
			const [entry] = queue.entries;
			const response = new Response(rejection('executables are not allowed'), {
				status: 422,
				headers: { 'content-type': 'application/problem+json' }
			});

			service.started[0]!.events.onError(await apiErrorFromResponse(response));

			expect(entry!.status).toBe('failed');
			expect(entry!.rejection).toBe('executables are not allowed');
			expect(entry!.error).toMatchObject({ status: 422, code: 'hook_rejected', retryable: false });
			expect(uploaded).toEqual([]);

			queue.resume(entry!);
			expect(entry!.rejection).toBeNull();
		});

		it('drops the reason when the rejected entry is cancelled', async () => {
			const { service, queue } = setup();
			queue.add([file('setup.exe')], 'f');
			const [entry] = queue.entries;
			const response = new Response(rejection('executables are not allowed'), {
				status: 422,
				headers: { 'content-type': 'application/problem+json' }
			});
			service.started[0]!.events.onError(await apiErrorFromResponse(response));

			await queue.cancel(entry!);

			expect(entry!.status).toBe('cancelled');
			expect(entry!.rejection).toBeNull();
		});

		it('is marked failed with the reason from the completing tus PATCH', async () => {
			const server = new FakeTusServer();
			server.intercept = (req) =>
				req.method === 'PATCH'
					? { status: 422, headers: { 'Content-Type': 'application/problem+json' }, body: rejection('missing invoice number') }
					: undefined;
			const service = new TusUploadService({
				apiBaseUrl: 'https://api.example.com',
				tokens: { accessToken: async () => 'token' },
				urlStorage: new UploadUrlStorage(new MemoryStorage()),
				retryDelays: [0],
				transport: { httpStack: server, fileReader: blobFileReader }
			});
			const queue = new UploadQueueVM(service);

			queue.add([file('invoice.pdf', 1024)], 'f');
			const [entry] = queue.entries;

			await expect.poll(() => entry!.status).toBe('failed');
			expect(entry!.rejection).toBe('missing invoice number');
			expect(entry!.error?.code).toBe('hook_rejected');
			expect(await service.stored()).toEqual([]);
		});
	});

	describe('a file a storage limit refuses', () => {
		const GIB = 1024 ** 3;
		const refusal = (scope: string) =>
			JSON.stringify({
				title: 'Storage quota exceeded',
				status: 507,
				code: 'quota_exceeded',
				scope,
				limitBytes: 10 * GIB,
				usedBytes: 9 * GIB,
				requiredBytes: 2 * GIB
			});

		it('is marked failed with the scope and figures, without a retry, until the user resumes it', async () => {
			const { service, queue, uploaded } = setup();
			queue.add([file('big.iso')], 'f');
			const [entry] = queue.entries;
			const response = new Response(refusal('user'), { status: 507, headers: { 'content-type': 'application/problem+json' } });

			service.started[0]!.events.onError(await apiErrorFromResponse(response));

			expect(entry!.status).toBe('failed');
			expect(entry!.quota).toEqual({ scope: 'user', limitBytes: 10 * GIB, usedBytes: 9 * GIB, requiredBytes: 2 * GIB });
			expect(entry!.error).toMatchObject({ status: 507, code: 'quota_exceeded', retryable: false });
			expect(service.started).toHaveLength(1);
			expect(uploaded).toEqual([]);

			queue.resume(entry!);
			expect(entry!.quota).toBeNull();
		});

		it('sends the tus creation once when the server answers 507', async () => {
			const server = new FakeTusServer();
			server.intercept = (req) =>
				req.method === 'POST'
					? { status: 507, headers: { 'Content-Type': 'application/problem+json' }, body: refusal('tenant') }
					: undefined;
			const service = new TusUploadService({
				apiBaseUrl: 'https://api.example.com',
				tokens: { accessToken: async () => 'token' },
				urlStorage: new UploadUrlStorage(new MemoryStorage()),
				retryDelays: [0, 0, 0],
				transport: { httpStack: server, fileReader: blobFileReader }
			});
			const queue = new UploadQueueVM(service);

			queue.add([file('big.iso', 1024)], 'f');
			const [entry] = queue.entries;

			await expect.poll(() => entry!.status).toBe('failed');
			expect(entry!.quota?.scope).toBe('tenant');
			expect(server.requests.filter((r) => r.method === 'POST')).toHaveLength(1);
		});
	});
});
