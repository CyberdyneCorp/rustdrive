import { describe, expect, it } from 'vitest';
import { ChangeFeed } from '$lib/models/changes/ChangeFeed';
import type { Change } from '$lib/models/changes/ChangesApi';
import { FakeChangesApi } from '$lib/models/changes/FakeChangesApi';
import { FakeCommentsApi } from '$lib/models/comments/FakeCommentsApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { CommentsVM } from './CommentsVM.svelte';
import { insertMention, mentionAt, suggestMentions } from './mentions';

/** The users the API answers can read file `f`: not everyone the fake server knows. */
const FILE_READERS = ['ada', 'grace'];

async function setup(access: 'read' | 'comment' | 'manage' = 'comment') {
	const api = new FakeCommentsApi();
	api.addFile('f', access);
	api.readers.add('linus');
	const asked: string[] = [];
	const vm = new CommentsVM({
		comments: api,
		readers: {
			readersOf: async (fileId, driveId) => {
				asked.push(`${fileId}@${driveId}`);
				return FILE_READERS;
			}
		},
		me: 'ada',
		timers: new FakeTimers()
	});
	await vm.open('f');
	await vm.loadReaders('d');
	return { api, vm, asked };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
const bodies = (vm: CommentsVM) => vm.threads.map((t) => [t.root.body, ...t.replies.map((r) => r.body)]);

describe('mention helpers', () => {
	it('finds the mention being typed at the caret', () => {
		expect(mentionAt('Hi @gr', 6)).toEqual({ start: 3, prefix: 'gr' });
		expect(mentionAt('@', 1)).toEqual({ start: 0, prefix: '' });
		expect(mentionAt('mail bob@ex', 11)).toBeNull();
		expect(mentionAt('Hi @grace and', 13)).toBeNull();
	});

	it('suggests matching readers, case ignored', () => {
		expect(suggestMentions(['ada', 'Grace', 'gregor'], 'cc @GR', 6)).toEqual(['Grace', 'gregor']);
		expect(suggestMentions(['ada'], 'no mention', 10)).toEqual([]);
	});

	it('never suggests an id a mention cannot spell', () => {
		const readers = ['auth0|123', 'a@example.com', 'ada', 'x'.repeat(256), 'auth0:123'];
		expect(suggestMentions(readers, '@', 1)).toEqual(['ada', 'auth0:123']);
		expect(suggestMentions(readers, '@auth', 5)).toEqual(['auth0:123']);
	});

	it('completes the mention and moves the caret after it', () => {
		expect(insertMention('Hi @gr, thanks', 6, 'grace')).toEqual({ text: 'Hi @grace, thanks', caret: 9 });
		expect(insertMention('Hi @gr', 6, 'grace')).toEqual({ text: 'Hi @grace ', caret: 10 });
		expect(insertMention('Hi @gra see', 5, 'grace')).toEqual({ text: 'Hi @grace see', caret: 9 });
		expect(insertMention('no mention', 3, 'grace')).toEqual({ text: 'no mention', caret: 3 });
	});
});

describe('CommentsVM', () => {
	it('shows threads newest first with replies, and posts, replies and edits', async () => {
		const { vm } = await setup();

		vm.draft.set('First');
		await vm.post();
		vm.draft.set('Second');
		await vm.post();
		vm.startReply(vm.threads[1]!);
		vm.reply.set('A reply');
		await vm.sendReply();

		expect(bodies(vm)).toEqual([['Second'], ['First', 'A reply']]);
		expect(vm.draft.text).toBe('');
		expect(vm.replyingTo).toBeNull();

		const first = vm.threads[1]!.root;
		expect(vm.canEdit(first)).toBe(true);
		vm.startEdit(first);
		expect(vm.edit.text).toBe('First');
		vm.edit.set('First, edited');
		await vm.saveEdit();
		expect(vm.threads[1]!.root).toMatchObject({ body: 'First, edited', editedAt: expect.any(String) });
		expect(vm.editingId).toBeNull();
	});

	it('offers mentions only from the users the API says can read the file', async () => {
		const { vm, asked } = await setup();
		expect(asked).toEqual(['f@d']);

		vm.draft.set('Thanks @');
		expect(vm.draft.suggestions).toEqual(['grace']);
		vm.draft.set('Thanks @li');
		expect(vm.draft.suggestions).toEqual([]);

		vm.draft.set('Thanks @gr');
		vm.draft.pick('grace');
		expect(vm.draft.text).toBe('Thanks @grace ');
		await vm.post();
		expect(vm.threads[0]!.root.mentions).toEqual(['grace']);
	});

	it('keeps the text and names the users when the server refuses a mention', async () => {
		const { api, vm } = await setup();
		vm.draft.set('Hi @mallory and @grace');

		await vm.post();

		expect(vm.invalidMentions).toEqual(['mallory']);
		expect(vm.errors.error).toMatchObject({ status: 422, code: 'invalid_mention' });
		expect(vm.draft.text).toBe('Hi @mallory and @grace');
		expect(api.comments.size).toBe(0);

		vm.draft.set('Hi @grace');
		await vm.post();
		expect(vm.invalidMentions).toEqual([]);
	});

	it('shows a comment.created from the change feed without a reload', async () => {
		const { api, vm } = await setup();
		vm.draft.set('Can you check the totals?');
		await vm.post();
		const changes = new FakeChangesApi();
		const feed = new ChangeFeed(changes, new FakeTimers());
		const stop = vm.follow(feed);
		await settle();

		// Another user replies; the server records the event in the feed.
		api.me = 'grace';
		const reply = await api.createComment('f', { body: 'Done, @ada', parentId: vm.threads[0]!.root.id });
		const event: Change = {
			kind: 'comment.created',
			fileId: 'f',
			actor: 'grace',
			at: '2026-12-05T10:01:00Z',
			// The event names the thread, the comment and the mentioned users (never the body).
			fields: { threadId: reply.threadId, commentId: reply.id, mentions: ['ada'] } as unknown as Change['fields']
		};
		changes.events.push(event);
		await feed.poll();
		await settle();

		expect(bodies(vm)).toEqual([['Can you check the totals?', 'Done, @ada']]);
		stop();
	});

	it('ignores other files and other kinds, and reloads on a resync', async () => {
		const { api, vm } = await setup();
		api.me = 'grace';
		await api.createComment('f', { body: 'Quiet' });
		const at = '2026-12-05T10:00:00Z';

		vm.onChanges({ changes: [{ kind: 'comment.created', fileId: 'g', at, fields: {} }], resync: false });
		vm.onChanges({ changes: [{ kind: 'file.renamed', fileId: 'f', at, fields: {} }], resync: false });
		await settle();
		expect(vm.threads).toEqual([]);

		vm.onChanges({ changes: [], resync: true });
		await settle();
		expect(bodies(vm)).toEqual([['Quiet']]);
	});

	it('resolves and reopens threads and filters them', async () => {
		const { vm } = await setup();
		vm.draft.set('Open me');
		await vm.post();

		await vm.setResolved(vm.threads[0]!, true);
		expect(vm.threads[0]).toMatchObject({ resolvedBy: 'ada' });
		await vm.setFilter('open');
		expect(vm.threads).toEqual([]);
		await vm.setFilter('resolved');
		await vm.setResolved(vm.threads[0]!, false);
		expect(vm.threads).toEqual([]);
		await vm.setFilter('all');
		expect(vm.threads[0]).toMatchObject({ resolvedAt: null });
	});

	it('deletes own comments; a root with replies stays as a placeholder', async () => {
		const { api, vm } = await setup();
		vm.draft.set('Root');
		await vm.post();
		api.me = 'grace';
		await api.createComment('f', { body: 'Reply', parentId: vm.threads[0]!.root.id });
		await vm.setFilter('all');

		const [reply] = vm.threads[0]!.replies;
		expect(vm.canEdit(reply!)).toBe(false);
		api.me = 'ada';
		await vm.remove(vm.threads[0]!.root);

		expect(vm.threads[0]!.root).toMatchObject({ deleted: true, body: null });
		expect(vm.canEdit(vm.threads[0]!.root)).toBe(false);
		expect(bodies(vm)).toEqual([[null, 'Reply']]);
	});

	it('pages threads and keeps the loaded pages on a reload', async () => {
		const { api, vm } = await setup();
		for (const body of ['one', 'two', 'three']) await api.createComment('f', { body });
		api.pageSize = 2;
		await vm.setFilter('all');
		expect(bodies(vm)).toEqual([['three'], ['two']]);

		await vm.loadMore();
		expect(bodies(vm)).toEqual([['three'], ['two'], ['one']]);
		vm.onChanges({ changes: [], resync: true });
		await settle();
		expect(vm.threads).toHaveLength(3);
		expect(vm.nextPageToken).toBeUndefined();
	});

	it('drops a next page that lands after the filter changed', async () => {
		const { api, vm } = await setup();
		for (const body of ['one', 'two', 'three']) await api.createComment('f', { body });
		api.pageSize = 2;
		await vm.setFilter('all');
		let release = () => {};
		const held = new Promise<void>((resolve) => (release = resolve));
		const list = api.listThreads.bind(api);
		api.listThreads = async (fileId, filter, pageToken) => {
			const page = await list(fileId, filter, pageToken);
			if (pageToken) await held;
			return page;
		};

		const more = vm.loadMore();
		await vm.setFilter('open');
		release();
		await more;

		expect(bodies(vm)).toEqual([['three'], ['two']]);
		expect(new Set(vm.threads.map((t) => t.root.id)).size).toBe(vm.threads.length);
	});

	it('loads readers for the open file only', async () => {
		const { vm, asked } = await setup();
		vm.close();
		await vm.loadReaders('d');
		expect(asked).toEqual(['f@d']);
		expect(vm.readers).toEqual([]);
	});

	it('renders bodies as Markdown without raw HTML', async () => {
		const { vm } = await setup();
		vm.draft.set('**Bold** <img src=x onerror="alert(1)">');
		await vm.post();
		const html = vm.html(vm.threads[0]!.root);
		expect(html).toContain('<strong>Bold</strong>');
		expect(html).not.toContain('<img');
	});

	it('shows a refusal and a missing file', async () => {
		const { vm } = await setup('read');
		vm.draft.set('x');
		await vm.post();
		expect(vm.errors.error).toMatchObject({ status: 403 });
		expect(vm.draft.text).toBe('x');

		await vm.open('missing');
		expect(vm.notFound).toBe(true);
		expect(vm.draft.text).toBe('');
	});
});
