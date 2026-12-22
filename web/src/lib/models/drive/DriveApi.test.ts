import { describe, expect, it } from 'vitest';
import { httpChangesApi } from '../changes/ChangesApi';
import type { ApiFetch } from '../http/apiFetch';
import { httpVersionsApi } from '../versions/VersionsApi';
import { loadAncestors, MAX_ANCESTORS } from './ancestors';
import { httpDriveApi } from './DriveApi';
import { browserSaveFile, createDownloader } from './download';
import { FakeDriveApi } from './FakeDriveApi';
import { withQuery } from './request';
import { FIELDS_WITH_LABELS, FILE_PROPERTIES } from './types';
import openapi from '../../../../../openapi/rustdrive.json';

interface Sent {
	path: string;
	method: string;
	body?: unknown;
	accept: string | null;
}

/** An ApiFetch that records requests and answers each with `body` as JSON. */
function recordingApi(body: unknown = {}) {
	const sent: Sent[] = [];
	const api: ApiFetch = async (path, init) => {
		const headers = new Headers(init?.headers);
		sent.push({
			path,
			method: init?.method ?? 'GET',
			body: typeof init?.body === 'string' ? JSON.parse(init.body) : undefined,
			accept: headers.get('accept')
		});
		return new Response(JSON.stringify(body), { headers: { 'content-type': 'application/json' } });
	};
	return { api, sent };
}

describe('httpDriveApi', () => {
	it('lists children with the sort, paging and folders-first options as query parameters', async () => {
		const { api, sent } = recordingApi({ files: [{ id: 'f1' }], nextPageToken: 'p2' });

		const page = await httpDriveApi(api).listChildren('parent 1', { orderBy: 'size', descending: true, pageToken: 'p1' });

		expect(page).toEqual({ items: [{ id: 'f1' }], nextPageToken: 'p2' });
		expect(sent[0]).toEqual({
			path: '/v1/files?parentId=parent+1&orderBy=size&descending=true&pageToken=p1',
			method: 'GET',
			accept: 'application/json'
		});
	});

	it('asks for whole files plus labels with withLabels', async () => {
		const { api, sent } = recordingApi({ files: [] });

		await httpDriveApi(api).listChildren('p1', { withLabels: true });

		expect(sent[0]!.path).toBe(withQuery('/v1/files', { parentId: 'p1', fields: FIELDS_WITH_LABELS }));
	});

	it('names every File property but the expansions in FILE_PROPERTIES', () => {
		const properties = Object.keys(openapi.components.schemas.File.properties);
		const expansions = ['labels', 'metadata'];
		expect([...FILE_PROPERTIES].sort()).toEqual(properties.filter((p) => !expansions.includes(p)).sort());
	});

	it('maps a null next page token to the last page', async () => {
		const { api } = recordingApi({ drives: [], nextPageToken: null });
		expect(await httpDriveApi(api).listDrives()).toEqual({ items: [] });
	});

	it("reads a file past the browser's HTTP cache, whose 304 keeps an old canDescribe", async () => {
		const inits: Array<RequestInit | undefined> = [];
		const api: ApiFetch = async (_path, init) => {
			inits.push(init);
			return new Response('{}');
		};
		await httpDriveApi(api).getFile('f1');
		expect(inits[0]?.cache).toBe('no-store');
	});

	it('sends each file operation to its endpoint', async () => {
		const { api, sent } = recordingApi({ id: 'x', deleted: 4, kept: 2 });
		const drives = httpDriveApi(api);

		await drives.getDrive('d/1');
		await drives.getFile('f1');
		await drives.listTrash('d1', 't');
		await drives.createFolder('p1', 'New');
		await drives.updateFile('f1', { name: 'b' });
		await drives.copyFile('f1', { parentId: 'p2' });
		await drives.trashFile('f1');
		await drives.restoreFile('f1');
		await drives.deleteFile('f1');
		expect(await drives.emptyTrash('d1')).toMatchObject({ deleted: 4, kept: 2 });

		expect(sent.map(({ method, path, body }) => [method, path, body])).toEqual([
			['GET', '/v1/drives/d%2F1', undefined],
			['GET', '/v1/files/f1', undefined],
			['GET', '/v1/trash?driveId=d1&pageToken=t', undefined],
			['POST', '/v1/files', { kind: 'folder', parentId: 'p1', name: 'New' }],
			['PATCH', '/v1/files/f1', { name: 'b' }],
			['POST', '/v1/files/f1/copy', { parentId: 'p2' }],
			['POST', '/v1/files/f1/trash', undefined],
			['POST', '/v1/files/f1/restore', undefined],
			['DELETE', '/v1/files/f1', undefined],
			['DELETE', '/v1/trash?driveId=d1', undefined]
		]);
	});
});

describe('httpVersionsApi and httpChangesApi', () => {
	it('send version operations to their endpoints', async () => {
		const { api, sent } = recordingApi({ versions: [], cursor: 'c0', changes: [], nextCursor: 'c1' });
		const versions = httpVersionsApi(api);
		const changes = httpChangesApi(api);

		await versions.listVersions('f1', 'p');
		await versions.updateVersion('f1', 'v1', { label: 'x' });
		await versions.restoreVersion('f1', 'v1');
		await versions.deleteVersion('f1', 'v1');
		expect(await changes.startCursor()).toBe('c0');
		await changes.listChanges('c0', 500);

		expect(sent.map(({ method, path, body }) => [method, path, body])).toEqual([
			['GET', '/v1/files/f1/versions?pageToken=p', undefined],
			['PATCH', '/v1/files/f1/versions/v1', { label: 'x' }],
			['POST', '/v1/files/f1/versions/v1/restore', undefined],
			['DELETE', '/v1/files/f1/versions/v1', undefined],
			['GET', '/v1/changes/start-cursor', undefined],
			['GET', '/v1/changes?cursor=c0&pageSize=500', undefined]
		]);
	});
});

describe('withQuery', () => {
	it('leaves out undefined parameters', () => {
		expect(withQuery('/v1/x', { a: undefined })).toBe('/v1/x');
		expect(withQuery('/v1/x', { a: 'b c', d: false })).toBe('/v1/x?a=b+c&d=false');
	});
});

describe('loadAncestors', () => {
	it('walks from a folder up to the drive root', async () => {
		const api = new FakeDriveApi();
		const drive = api.addDrive('D');
		const a = api.addFolder(drive.rootId, 'a');
		const b = api.addFolder(a.id, 'b');
		expect((await loadAncestors(api, b)).map((f) => f.name)).toEqual(['D', 'a', 'b']);
	});

	it('gives up on a path deeper than any drive allows', async () => {
		const loop = { id: 'x', parentId: 'x', name: 'x' } as never;
		await expect(loadAncestors({ getFile: async () => loop }, loop)).rejects.toThrow();
		expect(MAX_ANCESTORS).toBeGreaterThan(64);
	});
});

describe('download', () => {
	it('fetches the content of a version and saves it under the file name', async () => {
		const paths: string[] = [];
		const api: ApiFetch = async (path) => {
			paths.push(path);
			return new Response(new Uint8Array([1, 2, 3]));
		};
		const saved: Array<[number[], string]> = [];
		const downloader = createDownloader(api, (blob, name) => {
			void blob.arrayBuffer().then((buffer) => saved.push([[...new Uint8Array(buffer)], name]));
		});

		await downloader.download('f1', 'report.pdf');
		await downloader.download('f1', 'report.pdf', 'v2');
		await new Promise((resolve) => setTimeout(resolve, 0));

		expect(paths).toEqual(['/v1/files/f1/content', '/v1/files/f1/content?versionId=v2']);
		expect(saved).toEqual([
			[[1, 2, 3], 'report.pdf'],
			[[1, 2, 3], 'report.pdf']
		]);
	});

	it('saves through a download link and frees the object URL', async () => {
		const clicks: Array<{ href: string; download: string }> = [];
		const revoked: string[] = [];
		const link = {
			href: '',
			download: '',
			rel: '',
			click() {
				clicks.push({ href: this.href, download: this.download });
			},
			remove() {}
		};
		const doc = { createElement: () => link, body: { append() {} } } as unknown as Document;
		const save = browserSaveFile(doc, { createObjectURL: () => 'blob:1', revokeObjectURL: (url) => void revoked.push(url) });

		save(new Blob(['x']), '<b>name</b>.txt');
		await new Promise((resolve) => setTimeout(resolve, 0));

		expect(clicks).toEqual([{ href: 'blob:1', download: '<b>name</b>.txt' }]);
		expect(revoked).toEqual(['blob:1']);
	});
});
