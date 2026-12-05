import { describe, expect, it } from 'vitest';
import { FakeAnnotationsApi } from './FakeAnnotationsApi';
import { anchorError, type Anchor } from './types';

describe('anchorError', () => {
	it.each<Anchor>([
		{ type: 'text_range', start: 0, end: 10 },
		{ type: 'bbox', page: 3, x: 0.12, y: 0.4, w: 0.2, h: 0.05 },
		{ type: 'bbox', page: 1, x: 0, y: 0, w: 1, h: 1 },
		{ type: 'time_range', startMs: 1000, endMs: 5000 }
	])('accepts %o', (anchor) => {
		expect(anchorError(anchor)).toBeNull();
	});

	it.each<Anchor>([
		{ type: 'text_range', start: 10, end: 5 },
		{ type: 'text_range', start: -1, end: 5 },
		{ type: 'time_range', startMs: 5000, endMs: 1000 },
		{ type: 'bbox', page: 0, x: 0, y: 0, w: 0.1, h: 0.1 },
		{ type: 'bbox', page: 1, x: 0.9, y: 0, w: 0.2, h: 0.1 },
		{ type: 'bbox', page: 1, x: -0.1, y: 0, w: 0.1, h: 0.1 },
		{ type: 'bbox', page: 1, x: Number.NaN, y: 0, w: 0.1, h: 0.1 },
		{ type: 'circle' } as unknown as Anchor
	])('rejects %o', (anchor) => {
		expect(anchorError(anchor)).not.toBeNull();
	});
});

describe('FakeAnnotationsApi', () => {
	const box: Anchor = { type: 'bbox', page: 3, x: 0.12, y: 0.4, w: 0.2, h: 0.05 };

	it('stores the current version and marks older ones after a new version', async () => {
		const api = new FakeAnnotationsApi();
		api.addFile('f', 'comment', 'v1');
		const created = await api.createAnnotation('f', box, { text: 'Check' });

		expect(created).toMatchObject({ versionId: 'v1', onCurrentVersion: true, authorId: 'ada' });
		api.newVersion('f', 'v2');
		const { items } = await api.listAnnotations('f');
		expect(items).toMatchObject([{ id: created.id, versionId: 'v1', onCurrentVersion: false }]);
		expect((await api.listAnnotations('f', { versionId: 'v2' })).items).toEqual([]);
	});

	it('applies the permission rules', async () => {
		const api = new FakeAnnotationsApi();
		api.addFile('viewer', 'read');
		api.addFile('f', 'comment');
		await expect(api.createAnnotation('viewer', box, {})).rejects.toMatchObject({ status: 403 });
		await expect(api.createAnnotation('f', { type: 'time_range', startMs: 5, endMs: 1 }, {})).rejects.toMatchObject({
			status: 422,
			problem: { code: 'invalid_anchor' }
		});
		const created = await api.createAnnotation('f', box, {});

		api.me = 'grace';
		await expect(api.updateAnnotation('f', created.id, { text: 'mine now' })).rejects.toMatchObject({ status: 403 });
		const resolved = await api.setResolved('f', created.id, true);
		expect(resolved).toMatchObject({ resolvedBy: 'grace' });
		expect((await api.listAnnotations('f', { resolved: false })).items).toEqual([]);
		await expect(api.deleteAnnotation('f', created.id)).rejects.toMatchObject({ status: 403 });
		api.addFile('f', 'manage');
		await api.deleteAnnotation('f', created.id);
		await expect(api.updateAnnotation('f', created.id, {})).rejects.toMatchObject({ status: 404 });
	});
});
