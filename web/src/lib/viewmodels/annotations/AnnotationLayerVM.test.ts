import { describe, expect, it } from 'vitest';
import { FakeAnnotationsApi } from '$lib/models/annotations/FakeAnnotationsApi';
import { anchorError } from '$lib/models/annotations/types';
import type { Change } from '$lib/models/changes/ChangesApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { anchorLabel, formatMs, normalizeBox, timelineSpan, toolFor } from './anchors';
import { AnnotationLayerVM } from './AnnotationLayerVM.svelte';

async function setup(access: 'read' | 'comment' | 'manage' = 'comment') {
	const api = new FakeAnnotationsApi();
	api.addFile('f', access, 'v1');
	const vm = new AnnotationLayerVM({ annotations: api, me: 'ada', timers: new FakeTimers() });
	await vm.open('f');
	return { api, vm };
}

/** Lets a reload started by a change finish. */
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
const change = (kind: string, fileId = 'f'): Change => ({ kind, fileId, at: '2026-12-05T10:00:00Z', fields: {} });

describe('normalizeBox', () => {
	const size = { width: 800, height: 400 };

	it('normalizes a drag to the drawn size, whatever the corner order', () => {
		const box = { type: 'bbox', page: 2, x: 0.1, y: 0.25, w: 0.4, h: 0.5 };
		expect(normalizeBox({ x: 80, y: 100 }, { x: 400, y: 300 }, size, 2)).toEqual(box);
		expect(normalizeBox({ x: 400, y: 300 }, { x: 80, y: 100 }, size, 2)).toEqual(box);
	});

	it('gives the same box at any zoom', () => {
		const small = normalizeBox({ x: 40, y: 50 }, { x: 200, y: 150 }, { width: 400, height: 200 }, 1);
		const large = normalizeBox({ x: 160, y: 200 }, { x: 800, y: 600 }, { width: 1600, height: 800 }, 1);
		expect(small).toEqual(large);
	});

	it('stops a drag past the edges at the page', () => {
		expect(normalizeBox({ x: -50, y: -10 }, { x: 900, y: 500 }, size, 1)).toEqual({ type: 'bbox', page: 1, x: 0, y: 0, w: 1, h: 1 });
	});

	it('treats a click or an undrawn page as no box', () => {
		expect(normalizeBox({ x: 10, y: 10 }, { x: 11, y: 200 }, size, 1)).toBeNull();
		expect(normalizeBox({ x: 10, y: 10 }, { x: 100, y: 100 }, { width: 0, height: 0 }, 1)).toBeNull();
	});

	it('always yields a box the API accepts', () => {
		let seed = 7;
		const random = () => (seed = (seed * 16_807) % 2_147_483_647) / 2_147_483_647;
		for (let i = 0; i < 2000; i++) {
			const drawn = { width: 1 + random() * 3000, height: 1 + random() * 3000 };
			const point = () => ({ x: (random() * 1.4 - 0.2) * drawn.width, y: (random() * 1.4 - 0.2) * drawn.height });
			const box = normalizeBox(point(), point(), drawn, 1);
			if (box) expect(anchorError(box)).toBeNull();
		}
	});
});

describe('anchor helpers', () => {
	it('picks the tool for each preview kind', () => {
		expect(['text', 'markdown', 'image', 'pdf', 'audio', 'video', 'none', null].map(toolFor)).toEqual([
			'text',
			'text',
			'box',
			'box',
			'time',
			'time',
			null,
			null
		]);
	});

	it('places a time range on the timeline in percent', () => {
		expect(timelineSpan({ type: 'time_range', startMs: 1000, endMs: 3000 }, 10_000)).toEqual({ left: 10, width: 20 });
		expect(timelineSpan({ type: 'time_range', startMs: 9000, endMs: 20_000 }, 10_000)).toEqual({ left: 90, width: 10 });
		expect(timelineSpan({ type: 'time_range', startMs: 0, endMs: 1 }, Number.NaN)).toBeNull();
	});

	it('labels anchors', () => {
		expect(formatMs(3_725_000)).toBe('1:02:05');
		expect(anchorLabel({ type: 'time_range', startMs: 1000, endMs: 65_000 })).toBe('0:01–1:05');
		expect(anchorLabel({ type: 'text_range', start: 3, end: 9 })).toBe('Characters 3–9');
		expect(anchorLabel({ type: 'bbox', page: 2, x: 0, y: 0, w: 1, h: 1 })).toBe('Box on page 2');
	});
});

describe('AnnotationLayerVM', () => {
	it('stores a dragged box with normalized coordinates and draws it at the same place after a reload', async () => {
		const { api, vm } = await setup();

		vm.startBox({ x: 100, y: 50 }, { width: 1000, height: 500 }, 1);
		vm.moveBox({ x: 300, y: 150 });
		expect(vm.dragBox).toEqual({ type: 'bbox', page: 1, x: 0.1, y: 0.1, w: 0.2, h: 0.2 });
		vm.endBox();
		vm.note = '  Logo is blurry ';
		await vm.save();

		expect([...api.annotations.values()]).toMatchObject([
			{ anchor: { type: 'bbox', page: 1, x: 0.1, y: 0.1, w: 0.2, h: 0.2 }, body: { text: 'Logo is blurry' } }
		]);
		expect(vm.draft).toBeNull();

		const reloaded = new AnnotationLayerVM({ annotations: api, me: 'grace', timers: new FakeTimers() });
		await reloaded.open('f');
		expect(reloaded.boxesOn(1).map((item) => item.annotation.anchor)).toEqual([
			{ type: 'bbox', page: 1, x: 0.1, y: 0.1, w: 0.2, h: 0.2 }
		]);
		expect(reloaded.boxesOn(2)).toEqual([]);
		expect(reloaded.items[0]).toMatchObject({ mine: false, text: 'Logo is blurry', older: false });
	});

	it('a click is not a box', async () => {
		const { vm } = await setup();
		vm.startBox({ x: 100, y: 50 }, { width: 1000, height: 500 }, 1);
		vm.endBox();
		expect(vm.draft).toBeNull();
		expect(vm.drag).toBeNull();
	});

	it('drafts a text range from a selection and a time range from two marks in any order', async () => {
		const { vm } = await setup();

		vm.selectText(4, 4);
		expect(vm.draft).toBeNull();
		vm.selectText(4, 12);
		expect(vm.draftLabel).toBe('Characters 4–12');

		vm.markTime(5000.4);
		vm.markTime(2000);
		expect(vm.draft).toEqual({ type: 'time_range', startMs: 2000, endMs: 5000 });
		vm.markTime(9000);
		expect(vm.draft).toEqual({ type: 'time_range', startMs: 9000, endMs: 9000 });
	});

	it('ends a time range marked twice at the same instant', async () => {
		const { vm } = await setup();
		vm.markTime(3000);
		expect(vm.markingEnd).toBe(true);
		vm.markTime(3000);
		expect(vm.markingEnd).toBe(false);
		expect(vm.draft).toEqual({ type: 'time_range', startMs: 3000, endMs: 3000 });
		vm.markTime(4000);
		expect(vm.draft).toEqual({ type: 'time_range', startMs: 4000, endMs: 4000 });
		expect(vm.markingEnd).toBe(true);
		vm.selectText(0, 2);
		expect(vm.markingEnd).toBe(false);
	});

	it('lists a saved annotation once when a reload lands before the create answer', async () => {
		const { api, vm } = await setup();
		const create = api.createAnnotation.bind(api);
		api.createAnnotation = async (fileId, anchor, body) => {
			const created = await create(fileId, anchor, body);
			await vm.open('f');
			return created;
		};
		vm.selectText(0, 5);
		await vm.save();
		expect(vm.annotations).toHaveLength(1);
	});

	it('marks annotations made on an older version after a new version arrives', async () => {
		const { api, vm } = await setup();
		vm.selectText(0, 5);
		await vm.save();
		expect(vm.items.map((item) => item.older)).toEqual([false]);

		api.newVersion('f', 'v2');
		vm.onChanges({ changes: [change('version.created')], resync: false });
		await settle();

		expect(vm.items).toMatchObject([{ older: true, annotation: { versionId: 'v1' } }]);
		vm.selectText(0, 2);
		await vm.save();
		expect(vm.items.map((item) => [item.annotation.versionId, item.older])).toEqual([
			['v1', true],
			['v2', false]
		]);
	});

	it('reloads on annotation changes to the shown file only', async () => {
		const { api, vm } = await setup();
		api.me = 'grace';
		await api.createAnnotation('f', { type: 'text_range', start: 0, end: 3 }, { text: 'From Grace' });

		vm.onChanges({ changes: [change('annotation.created', 'other')], resync: false });
		await settle();
		expect(vm.items).toEqual([]);

		vm.onChanges({ changes: [change('annotation.created')], resync: false });
		await settle();
		expect(vm.items).toMatchObject([{ text: 'From Grace', mine: false }]);
	});

	it('edits, resolves, hides resolved ones and deletes', async () => {
		const { vm } = await setup('manage');
		vm.selectText(0, 5);
		vm.note = 'First';
		await vm.save();
		const [item] = vm.items;

		vm.startEdit(item!);
		vm.editText = 'Second';
		await vm.saveEdit();
		expect(vm.items[0]).toMatchObject({ text: 'Second' });
		expect(vm.editingId).toBeNull();

		await vm.setResolved(vm.items[0]!, true);
		expect(vm.items).toEqual([]);
		vm.showResolved = true;
		expect(vm.items).toMatchObject([{ resolved: true }]);

		await vm.remove(vm.items[0]!);
		expect(vm.annotations).toEqual([]);
	});

	it('shows a refusal without changing anything', async () => {
		const { api, vm } = await setup('read');
		vm.selectText(0, 5);
		await vm.save();

		expect(vm.errors.error).toMatchObject({ status: 403 });
		expect(vm.draft).not.toBeNull();
		expect(api.annotations.size).toBe(0);
	});

	it('drops a load superseded by another file', async () => {
		const { api, vm } = await setup();
		api.addFile('g', 'comment', 'g1');
		await api.createAnnotation('g', { type: 'text_range', start: 0, end: 1 }, {});
		const first = vm.open('f');
		const second = vm.open('g');
		await Promise.all([first, second]);
		expect(vm.fileId).toBe('g');
		expect(vm.items).toHaveLength(1);
	});
});
