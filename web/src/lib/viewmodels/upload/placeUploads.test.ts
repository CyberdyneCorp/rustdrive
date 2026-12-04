import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { ApiError } from '$lib/models/problem';
import { placeUploads } from './placeUploads';

function setup() {
	const api = new FakeDriveApi();
	const drive = api.addDrive('My Drive');
	return { api, root: drive.rootId };
}

const file = (name: string) => new File([name], name);
const folderNamed = (api: FakeDriveApi, parentId: string, name: string) =>
	api.children(parentId).find((child) => child.name === name && child.kind === 'folder');

describe('placeUploads', () => {
	it('recreates nested folders once and sends each file to its folder', async () => {
		const { api, root } = setup();
		const [a, b, c, d] = ['a.jpg', 'b.jpg', 'c.jpg', 'd.txt'].map(file);

		const placement = await placeUploads(api, root, [
			{ file: a!, folders: ['photos'] },
			{ file: b!, folders: ['photos', '2024'] },
			{ file: c!, folders: ['photos', '2024'] },
			{ file: d!, folders: [] }
		]);

		const photos = folderNamed(api, root, 'photos')!;
		const year = folderNamed(api, photos.id, '2024')!;
		expect(placement.files.get(photos.id)).toEqual([a]);
		expect(placement.files.get(year.id)).toEqual([b, c]);
		expect(placement.files.get(root)).toEqual([d]);
		expect(placement.createdFolders).toBe(2);
		expect(api.calls.filter((call) => call.startsWith('createFolder'))).toEqual(['createFolder:photos', 'createFolder:2024']);
	});

	it('reuses a folder that already exists, also on a later page', async () => {
		const { api, root } = setup();
		api.addFile(root, 'aaa.txt');
		const existing = api.addFolder(root, 'photos');
		api.pageSize = 1;
		const a = file('a.jpg');

		const placement = await placeUploads(api, root, [{ file: a, folders: ['photos'] }]);

		expect(placement.files.get(existing.id)).toEqual([a]);
		expect(placement.createdFolders).toBe(0);
	});

	it('fails on a name taken by a file, and on other errors', async () => {
		const { api, root } = setup();
		api.addFile(root, 'photos');
		const picked = [{ file: file('a.jpg'), folders: ['photos'] }];

		await expect(placeUploads(api, root, picked)).rejects.toMatchObject({ status: 409 });

		api.failNext.set('createFolder', new ApiError({ status: 403, title: 'Forbidden' }));
		await expect(placeUploads(api, root, [{ file: file('b'), folders: ['docs'] }])).rejects.toMatchObject({ status: 403 });
	});
});
