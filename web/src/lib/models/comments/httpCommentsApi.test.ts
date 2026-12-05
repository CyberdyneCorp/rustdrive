import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { apiErrorFromResponse } from '../problem';
import { httpCommentsApi } from './httpCommentsApi';
import { httpMentionReaders } from './httpMentionReaders';
import { InvalidMentionError } from './types';

interface Sent {
	method: string;
	path: string;
	body?: unknown;
}

const json = (body: unknown, status = 200) =>
	new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

/** An ApiFetch that records requests and answers each with `answer(path)` (204 when undefined). */
function recordingApi(answer: (path: string) => unknown) {
	const sent: Sent[] = [];
	const api: ApiFetch = async (path, init) => {
		const request: Sent = { method: init?.method ?? 'GET', path };
		if (typeof init?.body === 'string') request.body = JSON.parse(init.body);
		sent.push(request);
		const body = answer(path);
		return body === undefined ? new Response(null, { status: 204 }) : json(body);
	};
	return { api, sent };
}

const ROOT = {
	id: 'c1',
	fileId: 'f1',
	threadId: 'c1',
	author: 'ada',
	body: 'Hi @grace',
	mentions: ['grace'],
	createdAt: '2026-12-05T10:00:00Z',
	editedAt: null,
	resolution: { resolvedBy: 'grace', resolvedAt: '2026-12-05T11:00:00Z' }
};
const DELETED_ROOT = { ...ROOT, body: undefined, mentions: [], deletedAt: '2026-12-05T12:00:00Z', resolution: null };
const REPLY = {
	id: 'c2',
	fileId: 'f1',
	threadId: 'c1',
	parentId: 'c1',
	author: 'grace',
	body: 'Done',
	anchor: { type: 'time_range', start_ms: 5, end_ms: 9 },
	mentions: [],
	createdAt: '2026-12-05T10:05:00Z',
	editedAt: '2026-12-05T10:06:00Z'
};

describe('httpCommentsApi', () => {
	it('maps threads, the resolution on the root, deleted roots and anchors', async () => {
		const { api, sent } = recordingApi(() => ({
			threads: [
				{ root: ROOT, replies: [REPLY] },
				{ root: DELETED_ROOT, replies: [] }
			],
			nextPageToken: null
		}));

		const page = await httpCommentsApi(api).listThreads('f 1', { resolved: true }, 'p2');

		expect(sent).toEqual([{ method: 'GET', path: '/v1/files/f%201/comments?resolved=true&pageToken=p2' }]);
		expect(page.nextPageToken).toBeUndefined();
		const [open, deleted] = page.items;
		expect(open).toEqual({
			root: {
				id: 'c1',
				fileId: 'f1',
				threadId: 'c1',
				parentId: null,
				authorId: 'ada',
				body: 'Hi @grace',
				deleted: false,
				anchor: null,
				mentions: ['grace'],
				createdAt: '2026-12-05T10:00:00Z',
				editedAt: null
			},
			replies: [
				expect.objectContaining({
					id: 'c2',
					parentId: 'c1',
					authorId: 'grace',
					anchor: { type: 'time_range', startMs: 5, endMs: 9 },
					editedAt: '2026-12-05T10:06:00Z'
				})
			],
			resolvedAt: '2026-12-05T11:00:00Z',
			resolvedBy: 'grace'
		});
		expect(deleted).toMatchObject({ root: { deleted: true, body: null }, resolvedAt: null, resolvedBy: null });
	});

	it('posts, replies, edits, resolves and deletes', async () => {
		const { api, sent } = recordingApi((path) => (path.endsWith('/c3') ? undefined : ROOT));
		const comments = httpCommentsApi(api);

		await comments.createComment('f1', { body: 'Hi', anchor: { type: 'time_range', startMs: 1, endMs: 2 } });
		await comments.createComment('f1', { body: 'Reply', parentId: 'c1' });
		await comments.updateComment('f1', 'c1', 'Edited');
		const thread = await comments.setResolved('f1', 'c1', true);
		await comments.deleteComment('f1', 'c3');

		expect(thread).toMatchObject({ root: { id: 'c1' }, replies: [], resolvedBy: 'grace' });
		expect(sent).toEqual([
			{ method: 'POST', path: '/v1/files/f1/comments', body: { body: 'Hi', anchor: { type: 'time_range', start_ms: 1, end_ms: 2 } } },
			{ method: 'POST', path: '/v1/files/f1/comments', body: { body: 'Reply', parentId: 'c1' } },
			{ method: 'PATCH', path: '/v1/files/f1/comments/c1', body: { body: 'Edited' } },
			{ method: 'PATCH', path: '/v1/files/f1/comments/c1', body: { resolved: true } },
			{ method: 'DELETE', path: '/v1/files/f1/comments/c3' }
		]);
	});

	it('turns a 422 invalid_mention into InvalidMentionError naming the users', async () => {
		const problem = { title: 'Some mentioned users cannot read this file.', status: 422, code: 'invalid_mention', users: ['mallory'] };
		const api: ApiFetch = async () => {
			throw await apiErrorFromResponse(json(problem, 422));
		};
		const comments = httpCommentsApi(api);

		const created = await comments.createComment('f1', { body: '@mallory' }).catch((e: unknown) => e);
		const edited = await comments.updateComment('f1', 'c1', '@mallory').catch((e: unknown) => e);

		for (const error of [created, edited]) {
			expect(error).toBeInstanceOf(InvalidMentionError);
			expect(error).toMatchObject({ status: 422, users: ['mallory'], problem: { code: 'invalid_mention' } });
		}
	});

	it('passes other failures through', async () => {
		const api: ApiFetch = async () => {
			throw await apiErrorFromResponse(json({ title: 'Forbidden', status: 403, code: 'forbidden' }, 403));
		};
		const error = await httpCommentsApi(api).createComment('f1', { body: 'x' }).catch((e: unknown) => e);
		expect(error).not.toBeInstanceOf(InvalidMentionError);
		expect(error).toMatchObject({ status: 403 });
	});
});

describe('httpMentionReaders', () => {
	const grant = (type: string, id: string) => ({ id: `p-${id}`, subject: { type, id }, role: 'viewer' });

	it('offers the users granted a role on the file and the drive members, once each', async () => {
		const { api, sent } = recordingApi((path) =>
			path.includes('pageToken')
				? { members: [{ subject: 'linus' }], nextPageToken: null }
				: { members: [{ subject: 'grace' }], nextPageToken: 'm2' }
		);
		const sharing = {
			listPermissions: async (_fileId: string, pageToken?: string) =>
				pageToken
					? { items: [grant('user', 'ada')] }
					: { items: [grant('user', 'grace'), grant('group', 'g1'), grant('org', 'o1')], nextPageToken: 'p2' }
		} as unknown as Parameters<typeof httpMentionReaders>[0];

		const readers = await httpMentionReaders(sharing, api).readersOf('f1', 'd 1');

		expect(readers).toEqual(['ada', 'grace', 'linus']);
		expect(sent.map((s) => s.path)).toEqual(['/v1/drives/d%201/members', '/v1/drives/d%201/members?pageToken=m2']);
	});

	it('offers nobody from a source that fails', async () => {
		const api: ApiFetch = async () => {
			throw await apiErrorFromResponse(json({ title: 'Not found', status: 404 }, 404));
		};
		const sharing = { listPermissions: async () => ({ items: [grant('user', 'grace')] }) } as unknown as Parameters<
			typeof httpMentionReaders
		>[0];

		expect(await httpMentionReaders(sharing, api).readersOf('f1', 'd1')).toEqual(['grace']);
	});
});
