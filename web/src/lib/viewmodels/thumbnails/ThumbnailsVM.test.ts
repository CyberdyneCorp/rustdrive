import { describe, expect, it } from 'vitest';
import { FakeObjectUrls } from '$lib/models/preview/FakePreview';
import { FakeThumbnailService, picture } from '$lib/models/thumbnails/FakeThumbnailService';
import { ApiError } from '$lib/models/problem';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { THUMBNAIL_CONCURRENCY, ThumbnailsVM, type ThumbnailTarget } from './ThumbnailsVM.svelte';

const PENDING = { kind: 'pending' } as const;

function setup() {
	const service = new FakeThumbnailService();
	const objectUrls = new FakeObjectUrls();
	const timers = new FakeTimers();
	const vm = new ThumbnailsVM({ service, objectUrls, timers });
	return { service, objectUrls, timers, vm };
}

function photos(count: number): ThumbnailTarget[] {
	return Array.from({ length: count }, (_, i) => ({ id: `p${i + 1}`, hasThumbnail: true, modifiedAt: 't1' }));
}

/** Lets settled requests run their continuations. */
const settled = () => new Promise((resolve) => setTimeout(resolve, 0));

describe('ThumbnailsVM', () => {
	it('asks only for the tiles shown, and none for files without a thumbnail', async () => {
		const { service, vm } = setup();
		const all = photos(500);
		for (const tile of all.slice(0, 3)) vm.show(tile);
		vm.show({ id: 'archive', hasThumbnail: false });
		vm.show({ id: 'unknown' });

		expect(service.calls).toEqual(['p1', 'p2', 'p3']);
	});

	it('runs six requests at a time, in the order the tiles were shown', async () => {
		const { service, vm } = setup();
		const tiles = photos(10);
		for (const tile of tiles) vm.show(tile);

		expect(THUMBNAIL_CONCURRENCY).toBe(6);
		expect(service.running).toEqual(['p1', 'p2', 'p3', 'p4', 'p5', 'p6']);
		service.settle('p2', picture('p2'));
		await settled();
		expect(service.running).toEqual(['p1', 'p3', 'p4', 'p5', 'p6', 'p7']);
		for (const id of ['p1', 'p3', 'p4', 'p5', 'p6', 'p7']) service.settle(id, picture(id));
		await settled();
		expect(service.running).toEqual(['p8', 'p9', 'p10']);
	});

	it('shows a ready picture as a blob: URL of a JPEG', async () => {
		const { service, objectUrls, vm } = setup();
		service.ready('p1');
		vm.show(photos(1)[0]!);
		await settled();

		const url = vm.url('p1');
		expect(url).toMatch(/^blob:/);
		expect(objectUrls.live.get(url!)?.type).toBe('image/jpeg');
	});

	it('asks again after 1, 2, 4 and 8 s while the picture is made, then keeps the icon', async () => {
		const { service, timers, vm } = setup();
		service.script.set('p1', [PENDING]);
		vm.show(photos(1)[0]!);
		const waits: number[] = [];
		for (let round = 0; round < 6; round++) {
			await settled();
			waits.push(...[...timers.pending.values()].map((timer) => timer.ms));
			timers.flush();
		}

		expect(waits).toEqual([1000, 2000, 4000, 8000]);
		expect(service.calls).toEqual(['p1', 'p1', 'p1', 'p1', 'p1']);
		expect(vm.url('p1')).toBeUndefined();
	});

	it('shows the picture made while it waited', async () => {
		const { service, timers, vm } = setup();
		service.script.set('p1', [PENDING, PENDING, picture('p1')]);
		vm.show(photos(1)[0]!);
		await settled();
		timers.flush();
		await settled();
		timers.flush();
		await settled();

		expect(service.calls).toHaveLength(3);
		expect(vm.url('p1')).toMatch(/^blob:/);
		expect(timers.pending.size).toBe(0);
	});

	it('keeps the icon, and does not ask again, after a 404 or any failure', async () => {
		const { service, timers, vm } = setup();
		service.script.set('p1', [{ kind: 'none' }]);
		service.script.set('p2', [new ApiError({ status: 500, code: 'internal', title: 'Oops' })]);
		service.script.set('p3', [new TypeError('Failed to fetch')]);
		for (const tile of photos(3)) vm.show(tile);
		await settled();
		for (const tile of photos(3)) vm.show(tile);
		await settled();

		expect(service.calls).toEqual(['p1', 'p2', 'p3']);
		expect(['p1', 'p2', 'p3'].map((id) => vm.url(id))).toEqual([undefined, undefined, undefined]);
		expect(timers.pending.size).toBe(0);
	});

	it('does not start a hidden tile until it is shown again', async () => {
		const { service, vm } = setup();
		const tiles = photos(8);
		for (const tile of tiles) vm.show(tile);
		vm.hide('p7');
		service.settle('p1', picture('p1'));
		await settled();
		expect(service.running).toContain('p8');
		expect(service.running).not.toContain('p7');

		vm.show(tiles[6]!);
		service.settle('p2', picture('p2'));
		await settled();
		expect(service.running).toContain('p7');
	});

	it('stops everything and releases every picture when the folder is left while requests run', async () => {
		const { service, objectUrls, timers, vm } = setup();
		service.ready('p1');
		service.script.set('p2', [PENDING]);
		vm.show(photos(1)[0]!);
		vm.show(photos(2)[1]!);
		await settled();
		const shown = vm.url('p1')!;
		for (const tile of photos(12).slice(2)) vm.show(tile);
		expect(service.running).toHaveLength(6);
		expect(timers.pending.size).toBe(1);

		vm.reset();

		expect(service.aborted).toEqual(service.running);
		expect(objectUrls.revoked).toEqual([shown]);
		expect(vm.url('p1')).toBeUndefined();
		expect(timers.pending.size).toBe(0);
		// Answers that arrive after leaving are dropped, and the queued tiles never start.
		const calls = service.calls.length;
		for (const id of service.running) service.settle(id, picture(id));
		await settled();
		expect(objectUrls.live.size).toBe(0);
		expect(service.calls).toHaveLength(calls);
		expect(service.running).toEqual([]);
	});

	it('serves the next folder after a reset', async () => {
		const { service, vm } = setup();
		for (const tile of photos(6)) vm.show(tile);
		vm.reset();
		service.ready('q1');
		vm.show({ id: 'q1', hasThumbnail: true });
		await settled();

		expect(vm.url('q1')).toMatch(/^blob:/);
	});

	it('releases a picture the browser could not decode, and keeps the icon', async () => {
		const { service, objectUrls, vm } = setup();
		service.ready('p1');
		vm.show(photos(1)[0]!);
		await settled();
		const url = vm.url('p1')!;

		vm.fail('p1');
		vm.show(photos(1)[0]!);
		await settled();

		expect(objectUrls.revoked).toEqual([url]);
		expect(vm.url('p1')).toBeUndefined();
		expect(service.calls).toEqual(['p1']);
	});

	it('replaces the picture of a file that changed', async () => {
		const { service, objectUrls, vm } = setup();
		service.ready('p1');
		vm.show({ id: 'p1', hasThumbnail: true, modifiedAt: 't1' });
		await settled();
		const old = vm.url('p1')!;
		vm.show({ id: 'p1', hasThumbnail: true, modifiedAt: 't1' });
		vm.show({ id: 'p1', hasThumbnail: true, modifiedAt: 't2' });
		await settled();

		expect(service.calls).toEqual(['p1', 'p1']);
		expect(objectUrls.revoked).toEqual([old]);
		expect(vm.url('p1')).not.toBe(old);
		expect(vm.url('p1')).toMatch(/^blob:/);
	});
});
