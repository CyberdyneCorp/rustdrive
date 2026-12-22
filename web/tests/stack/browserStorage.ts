import type { Page } from '@playwright/test';

/**
 * Everything the page could have persisted, contents included: web storage, cookies, every
 * record of every IndexedDB object store, and every Cache Storage entry's URL and body.
 */
export async function browserStorage(page: Page): Promise<string> {
	const stored = await page.evaluate(async () => {
		const request = <T>(req: IDBRequest<T>) =>
			new Promise<T>((resolve, reject) => {
				req.onsuccess = () => resolve(req.result);
				req.onerror = () => reject(req.error);
			});
		const indexedDb: unknown[] = [];
		for (const { name } of await indexedDB.databases()) {
			if (!name) continue;
			const db = await request(indexedDB.open(name));
			for (const store of Array.from(db.objectStoreNames)) {
				const records = await request(db.transaction(store).objectStore(store).getAll());
				indexedDb.push({ name, store, records });
			}
			db.close();
		}
		const cached: string[] = [];
		for (const name of await caches.keys()) {
			const cache = await caches.open(name);
			for (const key of await cache.keys()) {
				cached.push(key.url, (await (await cache.match(key))?.text()) ?? '');
			}
		}
		return {
			local: Object.entries(localStorage),
			session: Object.entries(sessionStorage),
			cookies: document.cookie,
			indexedDb,
			cached
		};
	});
	const cookies = await page.context().cookies();
	return JSON.stringify({ stored, cookies });
}
