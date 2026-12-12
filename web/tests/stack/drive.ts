/** Drive-browser steps shared by the stack flows. */
import { readFile } from 'node:fs/promises';
import { expect, type Locator, type Page } from '@playwright/test';

export const contents = (page: Page) => page.getByRole('region', { name: 'Folder contents' });
export const row = (page: Page, name: string | RegExp) => contents(page).getByRole('row', { name });

/** Chooses `action` in the row's "More actions" menu (Rename, Versions, Labels of …, Storage of …). */
export async function rowAction(page: Page, name: string, action: string): Promise<void> {
	await row(page, name).getByRole('button', { name: `More actions for ${name}` }).click();
	await page.getByRole('menu', { name: `More actions for ${name}` }).getByRole('menuitem', { name: action }).click();
}

export async function openFolder(page: Page, name: string | RegExp): Promise<void> {
	await contents(page).getByRole('link', { name }).click();
	await expect(page.getByRole('navigation', { name: 'Breadcrumbs' })).toContainText(name);
}

export async function openDriveRoot(page: Page): Promise<void> {
	await page.goto('/');
	await page.getByRole('listitem').filter({ hasText: 'Personal' }).getByRole('link').click();
	await expect(contents(page)).toBeVisible();
}

export async function createFolder(page: Page, name: string): Promise<void> {
	await page.getByRole('button', { name: 'New folder' }).click();
	await page.getByLabel('Folder name').fill(name);
	await page.getByRole('button', { name: 'Create' }).click();
	await expect(row(page, name)).toBeVisible();
}

/** Uploads a text file into the open folder through the "Upload files" picker. */
export async function uploadText(page: Page, name: string, text: string): Promise<void> {
	await page.getByLabel('Upload files').setInputFiles({ name, mimeType: 'text/plain', buffer: Buffer.from(text) });
	await expect(page.getByTestId('upload-entry').filter({ hasText: name })).toContainText('Done');
	await expect(row(page, name)).toBeVisible();
}

/** Clicks `button` and returns the text of the file the browser saves. */
export async function downloaded(page: Page, button: Locator): Promise<string> {
	const [download] = await Promise.all([page.waitForEvent('download'), button.click()]);
	return readFile(await download.path(), 'utf8');
}
