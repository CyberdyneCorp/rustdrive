import type { Page, Route } from '@playwright/test';
import { APP_ORIGIN } from './env.ts';

/**
 * A drive whose items a spec can move, rename, trash and restore: it answers `/v1/files` for one page
 * (`page.route`), so the fake API's shared root stays as other specs expect. Everything else, such
 * as the drive itself and uploads, still goes to the fake API.
 */
const AT = '2026-12-01T10:00:00Z';
const DRIVE = 'drive-e2e';
export const ROOT = 'root-e2e';

interface Item {
	id: string;
	name: string;
	kind: 'file' | 'folder';
	parentId: string | null;
	starred: boolean;
	trashed: boolean;
	[field: string]: unknown;
}

function item(id: string, name: string, kind: Item['kind'], parentId: string | null): Item {
	const size = kind === 'file' ? 48_200 : 0;
	const fixed = { driveId: DRIVE, etag: `e-${id}`, confidential: false, createdBy: 'e2e-user', createdAt: AT, modifiedAt: AT };
	return { id, name, kind, parentId, size, starred: false, trashed: false, ...fixed };
}

export class RoutedDrive {
	readonly #items = new Map<string, Item>([[ROOT, item(ROOT, 'E2E Drive', 'folder', null)]]);

	add(id: string, name: string, kind: Item['kind'], parentId = ROOT): this {
		this.#items.set(id, item(id, name, kind, parentId));
		return this;
	}

	/** The names in a folder, or those of its items in the trash. */
	names(parentId: string, trashed = false): string[] {
		return this.#children(parentId, trashed).map(({ name }) => name);
	}

	async serve(page: Page): Promise<this> {
		await page.route(/\/v1\/files(\/|\?)/, (route) => this.#answer(route));
		return this;
	}

	#children(parentId: string, trashed = false): Item[] {
		const folderFirst = (a: Item, b: Item) => Number(b.kind === 'folder') - Number(a.kind === 'folder') || a.name.localeCompare(b.name);
		return [...this.#items.values()].filter((file) => file.parentId === parentId && file.trashed === trashed).sort(folderFirst);
	}

	#answer(route: Route): Promise<void> {
		const request = route.request();
		const url = new URL(request.url());
		const [, , , id, action] = url.pathname.split('/');
		if (!id) return json(route, { files: this.#children(url.searchParams.get('parentId') ?? '') });
		const file = this.#items.get(id);
		if (!file) return json(route, { status: 404, code: 'not_found', title: 'Not found.' }, 404);
		if (action === 'trash' || action === 'restore') file.trashed = action === 'trash';
		if (request.method() === 'PATCH') return this.#update(route, file, request.postDataJSON() as Partial<Item>);
		return json(route, file);
	}

	#update(route: Route, file: Item, patch: Partial<Item>): Promise<void> {
		const next = { ...file, ...patch };
		const taken = this.#children(next.parentId ?? '').some((other) => other.name === next.name && other.id !== file.id);
		if (taken) return json(route, { status: 409, code: 'name_conflict', title: 'Conflict' }, 409);
		this.#items.set(file.id, next);
		return json(route, next);
	}
}

function json(route: Route, body: unknown, status = 200): Promise<void> {
	return route.fulfill({
		status,
		contentType: status >= 400 ? 'application/problem+json' : 'application/json',
		body: JSON.stringify(body),
		headers: { 'access-control-allow-origin': APP_ORIGIN }
	});
}
