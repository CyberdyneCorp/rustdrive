import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { expiresAfterDays } from './expiry';
import { httpFileRequestsApi } from './FileRequestsApi';
import { signedInUploads } from './fileRequestUploads';
import { httpLinksApi } from './LinksApi';
import { httpSharingApi } from './SharingApi';

interface Sent {
	path: string;
	method: string;
	body?: unknown;
	contentType: string | null;
}

/** An ApiFetch that records requests and answers each with `body` as JSON. */
function recordingApi(body: unknown = {}) {
	const sent: Sent[] = [];
	const api: ApiFetch = async (path, init) => {
		const headers = new Headers(init?.headers);
		sent.push({
			path,
			method: init?.method ?? 'GET',
			body: typeof init?.body === 'string' ? JSON.parse(init.body) : init?.body,
			contentType: headers.get('content-type')
		});
		return new Response(JSON.stringify(body), { headers: { 'content-type': 'application/json' } });
	};
	return { api, sent };
}

const requests = (sent: Sent[]) => sent.map(({ method, path, body }) => (body === undefined ? [method, path] : [method, path, body]));

describe('httpSharingApi', () => {
	it('sends grants, role changes, revocations and transfers to the node', async () => {
		const { api, sent } = recordingApi({ id: 'p1' });
		const sharing = httpSharingApi(api);

		await sharing.grant('f 1', { type: 'group', id: 'g1' }, 'editor');
		await sharing.changeRole('f 1', 'p/1', 'viewer');
		await sharing.revoke('f 1', 'p1');
		await sharing.transferOwnership('f 1', { newOwner: 'grace', previousOwnerRole: 'viewer' });

		expect(requests(sent)).toEqual([
			['POST', '/v1/files/f%201/permissions', { subject: { type: 'group', id: 'g1' }, role: 'editor' }],
			['PATCH', '/v1/files/f%201/permissions/p%2F1', { role: 'viewer' }],
			['DELETE', '/v1/files/f%201/permissions/p1'],
			['POST', '/v1/files/f%201/transfer-ownership', { newOwner: 'grace', previousOwnerRole: 'viewer' }]
		]);
	});

	it('pages permissions and shared-with-me, keeping the truncation flag', async () => {
		const { api, sent } = recordingApi({ permissions: [{ id: 'p1' }], items: [], nextPageToken: null, truncated: true });
		const sharing = httpSharingApi(api);

		expect(await sharing.listPermissions('f1', 'next')).toEqual({ items: [{ id: 'p1' }] });
		expect(await sharing.listSharedWithMe()).toEqual({ items: [], truncated: true });
		expect(sent.map((s) => s.path)).toEqual(['/v1/files/f1/permissions?pageToken=next', '/v1/shared-with-me']);
	});
});

describe('httpLinksApi and httpFileRequestsApi', () => {
	it('manage links and requests at their documented paths', async () => {
		const { api, sent } = recordingApi({ links: [], requests: [] });
		const links = httpLinksApi(api);
		const fileRequests = httpFileRequestsApi(api);

		await links.listLinks('f1');
		await links.createLink('f1', { role: 'view' });
		await links.revokeLink('l1');
		await fileRequests.listFileRequests('d1', 'p2');
		await fileRequests.createFileRequest('d1', { title: 'Receipts' });
		await fileRequests.updateFileRequest('r1', { closed: true });
		await fileRequests.deleteFileRequest('r1');

		expect(requests(sent)).toEqual([
			['GET', '/v1/files/f1/links'],
			['POST', '/v1/files/f1/links', { role: 'view' }],
			['DELETE', '/v1/links/l1'],
			['GET', '/v1/folders/d1/requests?pageToken=p2'],
			['POST', '/v1/folders/d1/requests', { title: 'Receipts' }],
			['PATCH', '/v1/requests/r1', { closed: true }],
			['DELETE', '/v1/requests/r1']
		]);
	});
});

describe('signedInUploads', () => {
	it('opens and uploads through the bearer-token fetch, sending no uploader name', async () => {
		const { api, sent } = recordingApi({ title: 'T' });
		const uploads = signedInUploads(api);
		const body = new Blob(['abc']);

		await uploads.open('tok/1');
		await uploads.upload('tok/1', { name: 'a b.pdf', uploaderName: 'ignored' }, body);

		expect(sent).toEqual([
			{ path: '/v1/r/tok%2F1', method: 'GET', contentType: null, body: undefined },
			{ path: '/v1/r/tok%2F1/uploads?name=a+b.pdf', method: 'POST', contentType: 'application/octet-stream', body }
		]);
	});
});

describe('expiresAfterDays', () => {
	it('adds whole days, or means no expiry', () => {
		expect(expiresAfterDays(Date.parse('2026-12-04T10:00:00Z'), 7)).toBe('2026-12-11T10:00:00.000Z');
		expect(expiresAfterDays(0, null)).toBeNull();
	});
});
