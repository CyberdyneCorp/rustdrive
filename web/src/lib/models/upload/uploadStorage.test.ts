import { describe, expect, it } from 'vitest';
import { MemoryStorage } from '$lib/testing/memoryStorage';
import { UploadUrlStorage } from './uploadStorage';

const upload = (url: string) => ({
	size: 10,
	metadata: { name: 'a', parentId: 'p' },
	creationTime: '2026-12-04T10:00:00Z',
	urlStorageKey: '',
	uploadUrl: url,
	parallelUploadUrls: null
});

describe('UploadUrlStorage', () => {
	it('finds uploads by fingerprint and lists them all', async () => {
		const storage = new MemoryStorage();
		const urls = new UploadUrlStorage(storage);

		const k1 = await urls.addUpload('fp1', upload('u1'));
		await urls.addUpload('fp2', upload('u2'));
		storage.setItem('unrelated', 'x');

		expect((await urls.findUploadsByFingerprint('fp1')).map((u) => [u.uploadUrl, u.urlStorageKey])).toEqual([['u1', k1]]);
		expect((await urls.findAllUploads()).map((u) => u.uploadUrl).sort()).toEqual(['u1', 'u2']);

		await urls.removeUpload(k1);
		expect((await urls.findAllUploads()).map((u) => u.uploadUrl)).toEqual(['u2']);
	});

	it('skips a malformed entry', async () => {
		const storage = new MemoryStorage();
		storage.setItem('rustdrive.upload::fp::1', '{not json');
		storage.setItem('rustdrive.upload::fp::2', 'null');
		expect(await new UploadUrlStorage(storage).findAllUploads()).toEqual([]);
	});
});
