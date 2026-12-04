import { describe, expect, it } from 'vitest';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { ChangeFeed, type ChangeBatch } from './ChangeFeed';
import type { Change } from './ChangesApi';
import { FakeChangesApi } from './FakeChangesApi';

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
