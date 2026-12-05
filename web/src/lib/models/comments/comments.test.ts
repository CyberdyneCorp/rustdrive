import { describe, expect, it } from 'vitest';
import { FakeCommentsApi } from './FakeCommentsApi';
import { InvalidMentionError, parseMentions } from './types';

describe('parseMentions', () => {
	// The same vectors as the domain's `mentions` tests (crates/domain/src/comment.rs).
	it.each([
		['@alice please check with @bob-2 and @alice.', ['alice', 'bob-2']],
		['(@0190a5e0-0000-7000-8000-000000000001)', ['0190a5e0-0000-7000-8000-000000000001']],
		['cc @org:user.name: thanks', ['org:user.name']],
		['mail bob@example.com', []],
		['@ alone, @@x, and @', ['x']],
		[`@${'a'.repeat(256)}`, []],
		[`@${'a'.repeat(255)}`, ['a'.repeat(255)]],
		['héllo @é', []],
		['@grace look, and @linus: @grace again', ['grace', 'linus']]
	])('parses %s', (body, expected) => {
		expect(parseMentions(body)).toEqual(expected);
	});
});

describe('FakeCommentsApi', () => {
	it('threads replies one level deep, newest thread first', async () => {
		const api = new FakeCommentsApi();
		api.addFile('f', 'comment');
		const first = await api.createComment('f', { body: 'First' });
		const reply = await api.createComment('f', { body: 'Reply', parentId: first.id });
		const nested = await api.createComment('f', { body: 'Reply to reply', parentId: reply.id });
		const second = await api.createComment('f', { body: 'Second' });

		expect(nested).toMatchObject({ threadId: first.id, parentId: first.id });
		const { items } = await api.listThreads('f');
		expect(items.map((t) => t.root.id)).toEqual([second.id, first.id]);
		expect(items[1]!.replies.map((c) => c.id)).toEqual([reply.id, nested.id]);
		api.pageSize = 1;
		const page = await api.listThreads('f', {});
		expect((await api.listThreads('f', {}, page.nextPageToken)).items.map((t) => t.root.id)).toEqual([first.id]);
	});

	it('rejects mentions of users who cannot read the file and stores nothing', async () => {
		const api = new FakeCommentsApi();
		api.addFile('f', 'comment');

		const error = await api.createComment('f', { body: 'Hi @grace and @mallory' }).catch((e: unknown) => e);

		expect(error).toBeInstanceOf(InvalidMentionError);
		expect(error).toMatchObject({ status: 422, users: ['mallory'] });
		expect(api.comments.size).toBe(0);
		await expect(api.createComment('f', { body: 'Hi @grace' })).resolves.toMatchObject({ mentions: ['grace'] });
	});

	it('applies the edit, delete and resolve rules', async () => {
		const api = new FakeCommentsApi();
		api.addFile('f', 'comment');
		api.addFile('viewer', 'read');
		await expect(api.createComment('viewer', { body: 'x' })).rejects.toMatchObject({ status: 403 });
		await expect(api.createComment('f', { body: 'x'.repeat(10_001) })).rejects.toMatchObject({ status: 400 });
		const root = await api.createComment('f', { body: 'Root' });
		await api.createComment('f', { body: 'Reply', parentId: root.id });

		api.me = 'grace';
		await expect(api.updateComment('f', root.id, 'edited')).rejects.toMatchObject({ status: 403 });
		await expect(api.deleteComment('f', root.id)).rejects.toMatchObject({ status: 403 });
		expect(await api.setResolved('f', root.id, true)).toMatchObject({ resolvedBy: 'grace' });
		expect((await api.listThreads('f', { resolved: false })).items).toEqual([]);

		api.me = 'ada';
		expect(await api.updateComment('f', root.id, 'Edited')).toMatchObject({ body: 'Edited', editedAt: expect.any(String) });
		await api.deleteComment('f', root.id);
		const [thread] = (await api.listThreads('f')).items;
		expect(thread!.root).toMatchObject({ deleted: true, body: null });
		expect(thread!.replies).toHaveLength(1);
	});
});
