/** Steps of the metadata, annotation, comment, label and search flows (metadata.spec.ts). */
import { expect, type Page } from '@playwright/test';
import { contents, row } from './drive.ts';
import { API_URL } from './env.ts';
import { api } from './session.ts';

/**
 * The bearer token the signed-in app sends to the API, read from its next request while it
 * opens the drive list: API setup in the flows then needs no further password sign-in, of which
 * Pyloros allows 10 per address per minute.
 */
export async function bearerOf(page: Page): Promise<string> {
	const [request] = await Promise.all([
		page.waitForRequest(async (r) => r.url().startsWith(API_URL) && !!(await r.allHeaders()).authorization),
		page.goto('/')
	]);
	const token = /^Bearer (.+)$/.exec((await request.allHeaders()).authorization ?? '')?.[1];
	if (!token) throw new Error(`${request.url()} carries no bearer token`);
	return token;
}

/** Sends `body` as JSON with `method` and returns the parsed answer. */
export async function sendJson<T>(token: string, method: string, path: string, body: unknown): Promise<T> {
	const response = await api(token, path, { method, headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
	return (await response.json()) as T;
}

/** Reads `path` as JSON. */
export async function getJson<T>(token: string, path: string): Promise<T> {
	return (await (await api(token, path)).json()) as T;
}

/** Uploads a file into the open folder through the "Upload files" picker. */
export async function uploadFile(page: Page, name: string, mimeType: string, buffer: Buffer): Promise<void> {
	await page.getByLabel('Upload files').setInputFiles({ name, mimeType, buffer });
	await expect(page.getByTestId('upload-entry').filter({ hasText: name })).toContainText('Done');
	await expect(row(page, name)).toBeVisible();
}

/** Opens the preview of file `name` in the open folder and returns the file's ID. */
export async function openPreview(page: Page, name: string): Promise<string> {
	await contents(page).getByRole('link', { name }).click();
	await expect(page.getByRole('heading', { name })).toBeVisible();
	return idFromUrl(page.url(), 'files');
}

/** The ID after `/<kind>/` in an app URL or path, e.g. a folder link's `href`. */
export function idFromUrl(url: string, kind: 'files' | 'folders'): string {
	const id = new RegExp(`/${kind}/([^/?#]+)`).exec(url)?.[1];
	if (!id) throw new Error(`no ${kind} ID in ${url}`);
	return id;
}

/** Grants `subject` (a user's identity-provider subject) `role` on node `id`. */
export async function shareWithUser(token: string, id: string, subject: string, role: 'viewer' | 'commenter'): Promise<void> {
	await sendJson(token, 'POST', `/v1/files/${id}/permissions`, { subject: { type: 'user', id: subject }, role });
}

/** Runs `query` in the drive browser's search box and returns the results region. */
export async function search(page: Page, query: string) {
	await page.getByRole('combobox', { name: 'Search files' }).fill(query);
	await page.getByRole('button', { name: 'Search', exact: true }).click();
	const results = page.getByRole('region', { name: 'Search results' });
	await expect(results).toContainText(query);
	return results;
}
