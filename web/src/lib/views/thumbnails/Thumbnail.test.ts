/** @vitest-environment jsdom */
import { fireEvent, render, screen, within } from '@testing-library/svelte';
import axe from 'axe-core';
import { tick } from 'svelte';
import { beforeAll, describe, expect, it } from 'vitest';
import type { DriveFile } from '$lib/models/drive/types';
import { FakeObjectUrls } from '$lib/models/preview/FakePreview';
import { FakeThumbnailService } from '$lib/models/thumbnails/FakeThumbnailService';
import { FakeIntersectionObserver, intersect } from '$lib/testing/fakeIntersectionObserver';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { DriveSelection } from '$lib/viewmodels/drive/DriveSelection.svelte';
import { ThumbnailsVM } from '$lib/viewmodels/thumbnails/ThumbnailsVM.svelte';
import DriveItems from '../drive/DriveItems.svelte';
import { NEAR_SCREEN } from './visibility';

const AT = '2026-12-01T10:00:00Z';

function file(id: string, name: string, fields: Partial<DriveFile> = {}): DriveFile {
	return {
		id,
		name,
		kind: 'file',
		driveId: 'd1',
		parentId: 'root',
		size: 2048,
		etag: 'e1',
		starred: false,
		trashed: false,
		confidential: false,
		createdBy: 'ada',
		createdAt: AT,
		modifiedAt: AT,
		...fields
	};
}

const ITEMS: DriveFile[] = [
	file('photo', 'beach.jpg', { mimeType: 'image/jpeg', hasThumbnail: true }),
	file('zip', 'backup.zip', { mimeType: 'application/zip', hasThumbnail: false }),
	file('folder', 'Trips', { kind: 'folder', size: 0 })
];

const actions = {
	onRename: async () => true,
	onStar: () => undefined,
	onDownload: () => undefined,
	onVersions: () => undefined,
	onShare: () => undefined
};

beforeAll(() => {
	globalThis.IntersectionObserver = FakeIntersectionObserver;
});

function renderGrid(withThumbnails = true) {
	const service = new FakeThumbnailService();
	const objectUrls = new FakeObjectUrls();
	const thumbnails = new ThumbnailsVM({ service, objectUrls, timers: new FakeTimers() });
	const view = render(DriveItems, {
		items: ITEMS,
		layout: 'grid',
		sort: { orderBy: 'name', descending: false },
		selection: new DriveSelection(),
		onSort: () => undefined,
		actions,
		thumbnails: withThumbnails ? thumbnails : null
	});
	const grid = view.container.querySelector('ul.grid') as HTMLElement;
	return { ...view, grid, service, objectUrls, thumbnails };
}

/** Puts every thumbnail box on screen and lets the requests answer. */
async function onScreen(container: HTMLElement): Promise<void> {
	intersect([...container.querySelectorAll('[data-testid="thumbnail"]')]);
	await new Promise((resolve) => setTimeout(resolve, 0));
	await tick();
}

const ROLES = ['link', 'button', 'checkbox', 'img'] as const;

/** What a screen reader and the keyboard meet in the grid, in document order: role and name. */
function accessibleTiles(grid: HTMLElement): string[] {
	const named = ROLES.flatMap((role) =>
		within(grid)
			.queryAllByRole(role)
			.map((element) => ({ element, label: `${role}:${element.getAttribute('aria-label') ?? element.textContent?.trim()}` }))
	);
	named.sort((a, b) => (a.element.compareDocumentPosition(b.element) & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1));
	return named.map(({ label }) => label);
}

describe('Thumbnail in the drive grid', () => {
	it('asks only once the tile comes near the screen, and only for files that have one', async () => {
		const { container, service } = renderGrid();
		expect(service.calls).toEqual([]);
		expect(FakeIntersectionObserver.instances.at(-1)?.rootMargin).toBe(NEAR_SCREEN);

		await onScreen(container);

		expect(service.calls).toEqual(['photo']);
		expect(container.querySelectorAll('[data-testid="thumbnail"]')).toHaveLength(1);
	});

	it('shows the picture with an empty alt once it has decoded, and the icon until then', async () => {
		const { container, grid, service } = renderGrid();
		service.ready('photo');
		await onScreen(container);
		const box = container.querySelector('[data-testid="thumbnail"]')!;
		const img = box.querySelector('img')!;

		expect(img).toHaveAttribute('alt', '');
		expect(img.getAttribute('src')).toMatch(/^blob:/);
		expect(box.querySelector('.type-icon')).not.toBeNull();
		await fireEvent.load(img);
		expect(box.querySelector('.type-icon')).toBeNull();
		expect(box).toHaveClass('shown');
		// Decorative: no image with a name anywhere in the grid.
		expect(within(grid).queryAllByRole('img')).toEqual([]);
		expect(within(grid).queryByRole('img', { name: /beach/ })).toBeNull();
	});

	it('keeps every accessible name and the keyboard order of a grid without thumbnails', async () => {
		const plain = renderGrid(false);
		const before = accessibleTiles(plain.grid);
		plain.unmount();

		const { container, grid, service } = renderGrid();
		service.ready('photo');
		await onScreen(container);
		await fireEvent.load(container.querySelector('[data-testid="thumbnail"] img')!);

		expect(accessibleTiles(grid)).toEqual(before);
		expect(before).toContain('link:beach.jpg');
		expect(before).toContain('button:More actions for beach.jpg');
		// Nothing in a tile is announced while it loads.
		expect(grid.querySelector('[aria-live], [role="status"]')).toBeNull();
	});

	it('goes back to the icon when the picture fails to decode, without an error', async () => {
		const { container, service, objectUrls } = renderGrid();
		service.ready('photo');
		await onScreen(container);
		const img = container.querySelector('[data-testid="thumbnail"] img')!;
		const url = img.getAttribute('src')!;

		await fireEvent.error(img);

		const box = container.querySelector('[data-testid="thumbnail"]')!;
		expect(box.querySelector('img')).toBeNull();
		expect(box.querySelector('.type-icon[data-type="image"]')).not.toBeNull();
		expect(objectUrls.revoked).toEqual([url]);
		expect(screen.queryByRole('alert')).toBeNull();
	});

	it('keeps the icon when there is no thumbnail or the request fails, without an error', async () => {
		const { container, service } = renderGrid();
		service.script.set('photo', [new TypeError('Failed to fetch')]);
		await onScreen(container);

		const box = container.querySelector('[data-testid="thumbnail"]')!;
		expect(box.querySelector('img')).toBeNull();
		expect(box.querySelector('.type-icon[data-type="image"]')).not.toBeNull();
		expect(screen.queryByRole('alert')).toBeNull();
	});

	it('loads inside the box the icon was in, so the tile keeps its layout', async () => {
		const { container, grid, service } = renderGrid();
		const tiles = () => [...grid.querySelectorAll('li')].map((tile) => [...tile.children].map((child) => child.className.split(' ')[0]));
		const media = () => [...grid.querySelectorAll('.tile-media')];
		const layoutBefore = tiles();
		const boxesBefore = media();
		service.ready('photo');
		await onScreen(container);
		const img = container.querySelector('[data-testid="thumbnail"] img')!;
		await fireEvent.load(img);

		// Every tile has the same parts, and the photo's picture sits in the same media box.
		expect(tiles()).toEqual(layoutBefore);
		expect(media()).toEqual(boxesBefore);
		expect(boxesBefore).toHaveLength(ITEMS.length);
		expect(img.closest('.tile-media')).toBe(boxesBefore[0]);
	});

	it('keeps the list view on icons', async () => {
		const { container, service, rerender } = renderGrid();
		await rerender({ layout: 'list' });
		await onScreen(container);

		expect(container.querySelector('[data-testid="thumbnail"]')).toBeNull();
		expect(service.calls).toEqual([]);
	});

	it('passes an axe check with a picture shown', async () => {
		const { container, grid, service } = renderGrid();
		service.ready('photo');
		await onScreen(container);
		await fireEvent.load(container.querySelector('[data-testid="thumbnail"] img')!);

		// jsdom does no layout, so contrast cannot be measured here.
		const results = await axe.run(grid, { rules: { 'color-contrast': { enabled: false } } });
		expect(results.violations.map((violation) => `${violation.id}: ${violation.help}`)).toEqual([]);
	});
});
