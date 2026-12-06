import type { PreviousUpload } from 'tus-js-client';
import { describe, expect, it } from 'vitest';
import type { TokenSource } from '../auth/AuthService';
import { ApiError } from '../problem';
import { MemoryStorage } from '$lib/testing/memoryStorage';
import { blobFileReader, FakeTusServer } from './fakeTusServer';
import { hookRejectionReason } from './hookRejection';
import { assertChunkSize, CHUNK_MULTIPLE, DEFAULT_CHUNK_SIZE, TusUploadService } from './TusUploadService';
import type { UploadEvents } from './UploadService';
import { UploadUrlStorage } from './uploadStorage';

const MiB = 1024 * 1024;
const API = 'https://api.example.com';

class FakeTokens implements TokenSource {
	generation = 1;
	refreshes = 0;
	async accessToken(options?: { forceRefresh?: boolean }): Promise<string> {
		if (options?.forceRefresh) {
			this.refreshes += 1;
			this.generation += 1;
		}
		return `token-${this.generation}`;
	}
}

/** Collects one upload's events and resolves when it ends. */
function recorder() {
	const progress: number[] = [];
	let settle: (outcome: 'success' | unknown) => void = () => undefined;
	const ended = new Promise<'success' | unknown>((resolve) => (settle = resolve));
	const events: UploadEvents = {
		onProgress: (sent) => progress.push(sent),
		onSuccess: () => settle('success'),
		onError: (error) => settle(error)
	};
	return { events, progress, ended };
}

function setup(storage = new MemoryStorage(), server = new FakeTusServer()) {
	const tokens = new FakeTokens();
	const service = new TusUploadService({
		apiBaseUrl: API,
		tokens,
		urlStorage: new UploadUrlStorage(storage),
		retryDelays: [0],
		transport: { httpStack: server, fileReader: blobFileReader }
	});
	return { service, server, storage, tokens };
}

const file = (size: number, name = 'report.bin') => new File([new Uint8Array(size)], name, { lastModified: 1 });
/** Holds the PATCH at `offset` until released, like a slow network. */
function holdPatchAt(server: FakeTusServer, offset: number) {
	let held: () => void = () => undefined;
	let release: () => void = () => undefined;
	const heldPromise = new Promise<void>((resolve) => (held = resolve));
	const released = new Promise<void>((resolve) => (release = resolve));
	server.gate = async (req) => {
		if (req.method !== 'PATCH' || req.headers['Upload-Offset'] !== String(offset)) return;
		held();
		await released;
	};
	return {
		held: heldPromise,
		async release() {
			server.gate = null;
			release();
			await new Promise((resolve) => setTimeout(resolve, 0));
		}
	};
}

/** The fingerprint part of a stored upload's key: `rustdrive.upload::<fingerprint>::<n>`. */
const fingerprintOf = (upload: PreviousUpload) =>
	upload.urlStorageKey.slice('rustdrive.upload::'.length, upload.urlStorageKey.lastIndexOf('::'));

const patches = (server: FakeTusServer) => server.requests.filter((r) => r.method === 'PATCH');

describe('TusUploadService', () => {
	it('uses chunks that are a multiple of 5 MiB', () => {
		expect(DEFAULT_CHUNK_SIZE % CHUNK_MULTIPLE).toBe(0);
		expect(() => assertChunkSize(4 * MiB)).toThrow();
		expect(() => assertChunkSize(0)).toThrow();
		expect(assertChunkSize(15 * MiB)).toBe(15 * MiB);
		expect(() => new TusUploadService({ apiBaseUrl: API, tokens: new FakeTokens(), urlStorage: new UploadUrlStorage(new MemoryStorage()), chunkSize: 6 * MiB })).toThrow();
	});

	it('uploads in 5 MiB-multiple chunks with the bearer token, the name and the folder', async () => {
		const { service, server, storage } = setup();
		const { events, progress, ended } = recorder();

		service.start(file(23 * MiB), { parentId: 'folder-1' }, events);

		expect(await ended).toBe('success');
		expect(patches(server).map((r) => r.bodySize)).toEqual([10 * MiB, 10 * MiB, 3 * MiB]);
		expect(server.requests.every((r) => r.headers.Authorization === 'Bearer token-1')).toBe(true);
		const create = server.requests[0]!;
		expect(create.method).toBe('POST');
		expect(create.url).toBe(`${API}/v1/uploads`);
		expect(create.headers['Upload-Metadata']).toContain(`name ${btoa('report.bin')}`);
		expect(create.headers['Upload-Metadata']).toContain(`parentId ${btoa('folder-1')}`);
		expect(progress.at(-1)).toBe(23 * MiB);
		// Finished uploads are forgotten; nothing written ever held a token.
		expect(storage.length).toBe(0);
		expect(storage.writes.join()).not.toContain('token');
	});

	it('resumes from the server offset after a reload', async () => {
		const storage = new MemoryStorage();
		const server = new FakeTusServer();
		let patchCount = 0;
		server.intercept = (req) => (req.method === 'PATCH' && ++patchCount >= 2 ? 'network-error' : undefined);
		const first = setup(storage, server);
		const interrupted = recorder();
		first.service.start(file(23 * MiB), { parentId: 'folder-1' }, interrupted.events);
		expect(await interrupted.ended).toBeInstanceOf(TypeError);
		expect(await first.service.stored()).toEqual([
			expect.objectContaining({ name: 'report.bin', parentId: 'folder-1', size: 23 * MiB })
		]);

		server.intercept = () => undefined;
		const reloaded = setup(storage, server);
		const resumed = recorder();
		reloaded.service.start(file(23 * MiB), { parentId: 'folder-1' }, resumed.events);

		expect(await resumed.ended).toBe('success');
		expect(server.requests.filter((r) => r.method === 'POST')).toHaveLength(1);
		const after = server.requests.slice(server.requests.findLastIndex((r) => r.method === 'HEAD'));
		expect(after.filter((r) => r.method === 'PATCH').map((r) => r.headers['Upload-Offset'])).toEqual([
			String(10 * MiB),
			String(20 * MiB)
		]);
	});

	it('does not resume an upload of the same file into another folder', async () => {
		const { service, server } = setup();
		server.intercept = (req) => (req.method === 'PATCH' ? { status: 500 } : undefined);
		const first = recorder();
		service.start(file(6 * MiB), { parentId: 'a' }, first.events);
		await first.ended;
		server.intercept = () => undefined;

		const second = recorder();
		service.start(file(6 * MiB), { parentId: 'b' }, second.events);

		expect(await second.ended).toBe('success');
		expect(server.requests.filter((r) => r.method === 'POST')).toHaveLength(2);
	});

	it('pauses and resumes from the server offset', async () => {
		const { service, server } = setup();
		const second = holdPatchAt(server, 10 * MiB);
		const { events, ended } = recorder();
		const handle = service.start(file(23 * MiB), { parentId: 'f' }, events);
		await second.held;

		await handle.pause();
		await second.release();
		handle.resume();

		expect(await ended).toBe('success');
		expect(server.requests.filter((r) => r.method === 'POST')).toHaveLength(1);
		expect(patches(server).at(-1)!.headers['Upload-Offset']).toBe(String(20 * MiB));
		expect(server.uploads.get('u1')!.offset).toBe(23 * MiB);
	});

	it('looks for an earlier upload again on resume when the first lookup failed', async () => {
		const server = new FakeTusServer();
		const urlStorage = new UploadUrlStorage(new MemoryStorage());
		const find = urlStorage.findUploadsByFingerprint.bind(urlStorage);
		let failures = 1;
		urlStorage.findUploadsByFingerprint = async (fingerprint) => {
			if (failures-- > 0) throw new Error('storage unavailable');
			return find(fingerprint);
		};
		const service = new TusUploadService({
			apiBaseUrl: API,
			tokens: new FakeTokens(),
			urlStorage,
			retryDelays: [0],
			transport: { httpStack: server, fileReader: blobFileReader }
		});
		const errors: unknown[] = [];
		let done = false;
		const handle = service.start(file(MiB), { parentId: 'f' }, {
			onProgress: () => undefined,
			onSuccess: () => (done = true),
			onError: (error) => errors.push(error)
		});
		await expect.poll(() => errors).toHaveLength(1);
		expect(server.requests).toEqual([]);

		handle.resume();

		await expect.poll(() => done).toBe(true);
		expect(server.uploads.get('u1')!.offset).toBe(MiB);
		expect(errors).toHaveLength(1);
	});

	it('refreshes the token once after a 401 and carries on', async () => {
		const { service, server, tokens } = setup();
		server.intercept = (req) =>
			req.method === 'POST' && req.headers.Authorization === 'Bearer token-1' ? { status: 401 } : undefined;
		const { events, ended } = recorder();

		service.start(file(1024), { parentId: 'f' }, events);

		expect(await ended).toBe('success');
		expect(tokens.refreshes).toBe(1);
		expect(patches(server)[0]!.headers.Authorization).toBe('Bearer token-2');
	});

	it('reports a problem+json answer as an ApiError', async () => {
		const { service, server } = setup();
		server.intercept = (req) =>
			req.method === 'POST'
				? {
						status: 404,
						headers: { 'Content-Type': 'application/problem+json' },
						body: JSON.stringify({ title: 'Folder not found', status: 404, code: 'not_found' })
					}
				: undefined;
		const { events, ended } = recorder();

		service.start(file(1024), { parentId: 'gone' }, events);

		const error = await ended;
		expect(error).toBeInstanceOf(ApiError);
		expect((error as ApiError).problem).toMatchObject({ title: 'Folder not found', code: 'not_found' });
	});

	it('reports a hook rejection of the completing PATCH with its reason, without retrying, and forgets the upload', async () => {
		const { service, server, storage } = setup();
		server.intercept = (req) =>
			req.method === 'PATCH' && req.headers['Upload-Offset'] === String(10 * MiB)
				? {
						status: 422,
						headers: { 'Content-Type': 'application/problem+json' },
						body: JSON.stringify({ title: 'Upload rejected', status: 422, code: 'hook_rejected', reason: 'missing invoice number' })
					}
				: undefined;
		const { events, ended } = recorder();

		service.start(file(13 * MiB), { parentId: 'f' }, events);

		const error = await ended;
		expect(error).toBeInstanceOf(ApiError);
		expect(hookRejectionReason(error)).toBe('missing invoice number');
		expect(patches(server).map((r) => r.headers['Upload-Offset'])).toEqual(['0', String(10 * MiB)]);
		// The server aborted it: nothing is left to resume after a reload.
		expect(await service.stored()).toEqual([]);
		expect(storage.length).toBe(0);
	});

	it('forgets only the rejected upload, not another stored upload of the same file', async () => {
		const { service, server, storage } = setup();
		const held = holdPatchAt(server, 0);
		server.intercept = (req) =>
			req.method === 'PATCH'
				? {
						status: 422,
						headers: { 'Content-Type': 'application/problem+json' },
						body: JSON.stringify({ title: 'Upload rejected', status: 422, code: 'hook_rejected', reason: 'no' })
					}
				: undefined;
		const { events, ended } = recorder();
		const same = file(1024);
		service.start(same, { parentId: 'f' }, events);
		await held.held;
		const [rejected] = await service.stored();
		const other = { size: 1024, metadata: { name: same.name, parentId: 'f' }, creationTime: 'then', urlStorageKey: '', parallelUploadUrls: null, uploadUrl: `${API}/v1/uploads/other` };
		const urlStorage = new UploadUrlStorage(storage);
		const [stored] = await urlStorage.findAllUploads();
		await urlStorage.addUpload(fingerprintOf(stored!), other);

		await held.release();
		await ended;

		const left = await service.stored();
		expect(left.map((u) => u.url)).toEqual([`${API}/v1/uploads/other`]);
		expect(rejected!.url).not.toBe(`${API}/v1/uploads/other`);
	});

	it('keeps an upload that failed for another reason, so it can resume', async () => {
		const { service, server } = setup();
		server.intercept = (req) =>
			req.method === 'PATCH'
				? { status: 422, headers: { 'Content-Type': 'application/problem+json' }, body: JSON.stringify({ title: 'Too deep', status: 422, code: 'depth_limit' }) }
				: undefined;
		const { events, ended } = recorder();

		service.start(file(1024), { parentId: 'f' }, events);

		expect(hookRejectionReason(await ended)).toBeNull();
		expect(await service.stored()).toHaveLength(1);
	});

	it('never sends the token to another origin', async () => {
		const { service, server } = setup();
		server.intercept = (req) =>
			req.method === 'POST' ? { status: 201, headers: { Location: 'https://evil.example.net/u1' } } : undefined;
		const { events, ended } = recorder();

		service.start(file(1024), { parentId: 'f' }, events);

		expect(await ended).toBeInstanceOf(Error);
		expect(server.requests.filter((r) => r.url.startsWith('https://evil'))).toHaveLength(0);
	});

	it('cancel deletes the upload on the server and forgets it', async () => {
		const { service, server, storage } = setup();
		const second = holdPatchAt(server, 10 * MiB);
		const handle = service.start(file(23 * MiB), { parentId: 'f' }, recorder().events);
		await second.held;

		await handle.cancel();
		await second.release();

		expect(server.requests.some((r) => r.method === 'DELETE')).toBe(true);
		expect(server.uploads.size).toBe(0);
		expect(storage.length).toBe(0);
	});

	it('discards a stored upload, also when the server already dropped it', async () => {
		const { service, server, storage } = setup();
		server.intercept = (req) => (req.method === 'PATCH' ? { status: 500 } : undefined);
		const { events, ended } = recorder();
		service.start(file(6 * MiB), { parentId: 'f' }, events);
		await ended;
		const [stored] = await service.stored();

		await service.discard(stored!);

		expect(server.requests.at(-1)!.method).toBe('DELETE');
		expect(storage.length).toBe(0);
		server.uploads.clear();
		await expect(service.discard(stored!)).resolves.toBeUndefined();
	});
});
