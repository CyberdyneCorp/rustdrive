import { describe, expect, it } from 'vitest';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { ApiError } from '../problem';
import { ChangeFeed, type ChangeBatch } from './ChangeFeed';
import type { Change } from './ChangesApi';
import { FakeChangesApi, FakeLiveChangesApi } from './FakeChangesApi';

const change = (fileId: string): Change => ({ kind: 'file.renamed', at: '2026-12-04T10:00:00Z', fields: {}, fileId, driveId: 'd1' });

async function settle(): Promise<void> {
	await new Promise((resolve) => setTimeout(resolve, 0));
}

function setup() {
	const api = new FakeChangesApi();
	const timers = new FakeTimers();
	const feed = new ChangeFeed(api, timers, 5_000);
	const batches: ChangeBatch[] = [];
	return { api, timers, feed, batches, listen: (batch: ChangeBatch) => batches.push(batch) };
}

/** Fires the pending poll timer and lets the poll finish. */
async function tick(timers: FakeTimers): Promise<void> {
	timers.flush();
	await settle();
}

describe('ChangeFeed', () => {
	it('starts at the end of the feed and delivers later changes in order', async () => {
		const { api, timers, feed, batches, listen } = setup();
		api.events.push(change('old'));

		feed.subscribe(listen);
		await settle();
		expect(api.requests).toEqual(['start']);
		expect([...timers.pending.values()].map((t) => t.ms)).toEqual([5_000]);

		api.events.push(change('f1'), change('f2'));
		await tick(timers);

		expect(batches).toEqual([{ changes: [change('f1'), change('f2')], resync: false }]);
		await tick(timers);
		expect(batches).toHaveLength(1);
		expect(api.requests).toEqual(['start', 'c1', 'c3']);
	});

	it('delivers each batch to every subscriber and stops polling when the last one leaves', async () => {
		const { api, timers, feed } = setup();
		const a: ChangeBatch[] = [];
		const b: ChangeBatch[] = [];
		const stopA = feed.subscribe((batch) => a.push(batch));
		const stopB = feed.subscribe((batch) => b.push(batch));
		await settle();

		api.events.push(change('f1'));
		await tick(timers);
		expect(a).toHaveLength(1);
		expect(b).toHaveLength(1);

		stopA();
		expect(timers.pending.size).toBe(1);
		stopB();
		expect(timers.pending.size).toBe(0);
	});

	it('keeps polling after a failed poll', async () => {
		const { api, timers, feed, batches, listen } = setup();
		feed.subscribe(listen);
		await settle();
		api.failWith = new TypeError('offline');
		await tick(timers);
		expect(timers.pending.size).toBe(1);

		api.failWith = null;
		api.events.push(change('f1'));
		await tick(timers);
		expect(batches).toHaveLength(1);
	});

	it('asks for a resync after an expired cursor and carries on from a new one', async () => {
		const { api, timers, feed, batches, listen } = setup();
		feed.subscribe(listen);
		await settle();
		api.events.push(change('f1'));
		api.expiredBefore = 1;

		await tick(timers);

		expect(batches).toEqual([{ changes: [], resync: true }]);
		expect(api.requests.slice(-2)).toEqual(['c0', 'start']);
		api.events.push(change('f2'));
		await tick(timers);
		expect(batches.at(-1)).toEqual({ changes: [change('f2')], resync: false });
	});

	it('runs a single polling loop after unsubscribing and subscribing again', async () => {
		const { timers, feed, listen } = setup();
		const stop = feed.subscribe(listen);
		stop();
		feed.subscribe(listen);
		await settle();
		expect(timers.pending.size).toBe(1);
	});
});

describe('ChangeFeed over the live stream', () => {
	function live() {
		const api = new FakeLiveChangesApi();
		const timers = new FakeTimers();
		const feed = new ChangeFeed(api, timers, 5_000);
		const batches: ChangeBatch[] = [];
		const stop = feed.subscribe((batch) => batches.push(batch));
		return { api, timers, feed, batches, stop };
	}

	it('opens the stream at a start cursor and delivers each change as it is committed', async () => {
		const { api, timers, feed, batches } = live();
		await settle();
		expect(feed.transport).toBe('stream');
		expect(api.requests).toEqual(['start']);
		expect(api.watches).toEqual(['c0']);

		api.commit(change('f1'));
		await settle();
		api.commit(change('f2'));
		await settle();

		expect(batches).toEqual([
			{ changes: [change('f1')], resync: false },
			{ changes: [change('f2')], resync: false }
		]);
		// Nothing polls while the stream is open.
		expect(timers.pending.size).toBe(0);
		expect(api.requests).toEqual(['start']);
	});

	it('hands the stream consistency token back before the subscribers see the batch', async () => {
		const api = new FakeLiveChangesApi();
		const feed = new ChangeFeed(api, new FakeTimers(), 5_000);
		const seen: string[][] = [];
		feed.subscribe(() => seen.push([...api.consistency]));
		await settle();

		api.events.push(change('f1'));
		api.send(`: consistency 0/7\nid: c1\ndata: ${JSON.stringify(change('f1'))}\n\n`);
		await settle();

		// A listing reloaded for this batch already sends the token.
		expect(seen).toEqual([['0/7']]);
	});

	it('reconnects after the server closes the stream, resuming with the last cursor', async () => {
		const { api, timers, batches } = live();
		await settle();
		api.commit(change('f1'));
		await settle();

		api.end();
		await settle();
		expect([...timers.pending.values()].map((t) => t.ms)).toEqual([2_000]);
		api.events.push(change('g1'), change('g2'));
		await tick(timers);

		expect(api.watches).toEqual(['c0', 'c1']);
		expect(api.open).toBe(true);
		// What was committed while reconnecting arrives first, as one batch.
		expect(batches.map((b) => b.changes.map((c) => c.fileId))).toEqual([['f1'], ['g1', 'g2']]);

		api.end();
		await settle();
		await tick(timers);
		expect(api.watches).toEqual(['c0', 'c1', 'c3']);
		expect(batches).toHaveLength(2);
	});

	it('waits for the retry the server sent before reconnecting', async () => {
		const { api, timers } = live();
		await settle();
		api.send('retry: 7000\n\n');
		await settle();
		api.end();
		await settle();
		expect([...timers.pending.values()].map((t) => t.ms)).toEqual([7_000]);
	});

	it('turns an expired cursor into a resync and streams on from a new cursor', async () => {
		const { api, timers, batches } = live();
		await settle();
		api.commit(change('f1'));
		await settle();
		api.end();
		await settle();
		api.expiredBefore = 5;
		api.events.push(change('a'), change('b'), change('c'), change('d'));
		await tick(timers);
		expect([...timers.pending.values()].map((t) => t.ms)).toEqual([0]);
		await tick(timers);

		expect(api.watches).toEqual(['c0', 'c1', 'c5']);
		expect(api.requests).toEqual(['start', 'start']);
		expect(batches.at(-1)).toEqual({ changes: [], resync: true });
		api.commit(change('f6'));
		await settle();
		expect(batches.at(-1)).toEqual({ changes: [change('f6')], resync: false });
	});

	it('falls back to polling from its cursor after three connections in a row fail', async () => {
		const offline = new TypeError('offline');
		const api = new FakeLiveChangesApi();
		api.refuse = [offline, offline, offline];
		const timers = new FakeTimers();
		const feed = new ChangeFeed(api, timers, 5_000);
		const batches: ChangeBatch[] = [];
		feed.subscribe((batch) => batches.push(batch));
		await settle();
		await tick(timers);
		expect(feed.transport).toBe('stream');
		await tick(timers);

		expect(api.watches).toEqual(['c0', 'c0', 'c0']);
		expect(feed.transport).toBe('poll');
		api.events.push(change('f1'));
		await tick(timers);
		expect(batches).toEqual([{ changes: [change('f1')], resync: false }]);
		expect(api.requests).toEqual(['start', 'c0', 'c0']);
		expect(api.watches).toHaveLength(3);
	});

	it('counts only failures in a row: an opened stream resets the count', async () => {
		const { api, timers, feed } = live();
		await settle();
		api.refuse = [new TypeError('offline'), new TypeError('offline')];
		api.end();
		await settle();
		await tick(timers);
		await tick(timers);
		await tick(timers);
		expect(api.watches).toHaveLength(4);
		expect(api.open).toBe(true);
		expect(feed.transport).toBe('stream');
	});

	it('polls at once, and keeps polling, when the server has no stream (501)', async () => {
		const api = new FakeLiveChangesApi();
		api.refuse = [new ApiError({ status: 501, title: 'Not implemented' })];
		const timers = new FakeTimers();
		const feed = new ChangeFeed(api, timers, 5_000);
		const stop = feed.subscribe(() => undefined);
		await settle();

		expect(feed.transport).toBe('poll');
		expect([...timers.pending.values()].map((t) => t.ms)).toEqual([5_000]);
		stop();
		feed.subscribe(() => undefined);
		await settle();
		expect(feed.transport).toBe('poll');
		expect(api.watches).toEqual(['c0']);
	});

	it("waits for a refusal's Retry-After before the next connection", async () => {
		const api = new FakeLiveChangesApi();
		api.refuse = [new ApiError({ status: 429, title: 'Too many streams' }, 30)];
		const timers = new FakeTimers();
		new ChangeFeed(api, timers, 5_000).subscribe(() => undefined);
		await settle();

		expect([...timers.pending.values()].map((t) => t.ms)).toEqual([30_000]);
		await tick(timers);
		expect(api.open).toBe(true);
	});

	it('counts a stream that closes before sending anything as a failed connection', async () => {
		const api = new FakeLiveChangesApi();
		api.closeAtOnce = 3;
		const timers = new FakeTimers();
		const feed = new ChangeFeed(api, timers, 5_000);
		feed.subscribe(() => undefined);
		await settle();
		await tick(timers);
		await tick(timers);

		expect(api.watches).toEqual(['c0', 'c0', 'c0']);
		expect(feed.transport).toBe('poll');
	});

	it('closes the stream when the last subscriber leaves and opens it again for the next', async () => {
		const { api, timers, feed, stop } = live();
		await settle();
		expect(api.open).toBe(true);

		stop();
		await settle();
		expect(api.open).toBe(false);
		expect(timers.pending.size).toBe(0);

		feed.subscribe(() => undefined);
		await settle();
		expect(api.open).toBe(true);
		expect(api.watches).toEqual(['c0', 'c0']);
	});
});
