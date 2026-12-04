import { readFile } from 'node:fs/promises';
import { expect, test, type Locator, type Page } from '@playwright/test';
import { devUser } from './env.ts';
import { accessToken, fileId, signIn, uploadVersion } from './session.ts';

/** Names are unique per run, so the suite can run again on the same stack. */
const RUN = Date.now().toString(36);
const INBOX = `Inbox ${RUN}`;
const ARCHIVE = `Archive ${RUN}`;
const FILE = `notes ${RUN}.txt`;
const RENAMED = `minutes ${RUN}.txt`;
const FIRST = `first version ${RUN}\n`;
const SECOND = `second version ${RUN}\n`;

const contents = (page: Page) => page.getByRole('region', { name: 'Folder contents' });
const row = (page: Page, name: string) => contents(page).getByRole('row', { name });

async function openFolder(page: Page, name: string): Promise<void> {
	await contents(page).getByRole('link', { name }).click();
	await expect(page.getByRole('navigation', { name: 'Breadcrumbs' })).toContainText(name);
}

async function openDriveRoot(page: Page): Promise<void> {
	await page.goto('/');
	await page.getByRole('listitem').filter({ hasText: 'Personal' }).getByRole('link').click();
	await expect(contents(page)).toBeVisible();
}

async function createFolder(page: Page, name: string): Promise<void> {
	await page.getByRole('button', { name: 'New folder' }).click();
	await page.getByLabel('Folder name').fill(name);
	await page.getByRole('button', { name: 'Create' }).click();
	await expect(row(page, name)).toBeVisible();
}

async function select(page: Page, name: string): Promise<void> {
	await contents(page).getByRole('checkbox', { name: `Select ${name}` }).check();
}

/** Clicks `button` and returns the text of the file the browser saves. */
async function downloaded(page: Page, button: Locator): Promise<string> {
	const [download] = await Promise.all([page.waitForEvent('download'), button.click()]);
	return readFile(await download.path(), 'utf8');
}

/** The folder id of the open folder, from `/drives/{driveId}/folders/{folderId}`. */
function openFolderId(page: Page): string {
	const id = /\/folders\/([^/?#]+)/.exec(page.url())?.[1];
	if (!id) throw new Error(`not in a folder: ${page.url()}`);
	return decodeURIComponent(id);
}

test('a member works through the drive in the browser', async ({ page }) => {
	const member = devUser('member');

	await test.step('sign in through Pyloros and open the personal drive', async () => {
		await signIn(page, member);
		await openDriveRoot(page);
	});

	await test.step('create folders', async () => {
		await createFolder(page, INBOX);
		await createFolder(page, ARCHIVE);
	});

	await test.step('browse into a folder and upload a file', async () => {
		await openFolder(page, INBOX);
		await expect(page.getByText('This folder is empty.')).toBeVisible();
		await page.getByLabel('Upload files').setInputFiles({ name: FILE, mimeType: 'text/plain', buffer: Buffer.from(FIRST) });
		await expect(page.getByTestId('upload-entry').filter({ hasText: FILE })).toContainText('Done');
		await expect(row(page, FILE)).toBeVisible();
	});

	await test.step('rename the file', async () => {
		await row(page, FILE).getByRole('button', { name: 'Rename' }).click();
		await page.getByLabel('New name').fill(RENAMED);
		await page.getByRole('button', { name: 'Save' }).click();
		await expect(row(page, RENAMED)).toBeVisible();
		await expect(row(page, FILE)).toHaveCount(0);
	});

	await test.step('move it to the other folder', async () => {
		await select(page, RENAMED);
		await page.getByRole('button', { name: 'Move' }).click();
		const picker = page.getByRole('dialog', { name: 'Move to folder' });
		await picker.getByRole('button', { name: ARCHIVE, exact: true }).click();
		await picker.getByRole('button', { name: 'Move here' }).click();
		await expect(row(page, RENAMED)).toHaveCount(0);
		await openDriveRoot(page);
		await openFolder(page, ARCHIVE);
		await expect(row(page, RENAMED)).toBeVisible();
	});

	await test.step('trash it and restore it from the trash', async () => {
		await select(page, RENAMED);
		await page.getByRole('button', { name: 'Trash', exact: true }).click();
		await expect(row(page, RENAMED)).toHaveCount(0);
		await page.getByRole('link', { name: 'Trash', exact: true }).click();
		const trash = page.getByRole('region', { name: 'Trash' });
		await trash.getByRole('checkbox', { name: RENAMED }).check();
		await trash.getByRole('button', { name: 'Restore' }).click();
		await expect(trash.getByText(RENAMED)).toHaveCount(0);
		await page.goBack();
		await expect(row(page, RENAMED)).toBeVisible();
	});

	await test.step('download it', async () => {
		expect(await downloaded(page, row(page, RENAMED).getByRole('button', { name: 'Download' }))).toBe(FIRST);
	});

	await test.step('restore the first version after a second was uploaded', async () => {
		const token = accessToken(member);
		await uploadVersion(token, await fileId(token, openFolderId(page), RENAMED), SECOND);
		await page.reload();
		expect(await downloaded(page, row(page, RENAMED).getByRole('button', { name: 'Download' }))).toBe(SECOND);

		await row(page, RENAMED).getByRole('button', { name: 'Versions' }).click();
		const versions = page.getByRole('complementary', { name: 'Version history' }).getByTestId('version');
		await expect(versions).toHaveCount(2);
		await versions.filter({ hasText: '#1' }).getByRole('button', { name: 'Restore' }).click();
		// Restoring adds a third version, the current one, with the first version's content.
		await expect(versions).toHaveCount(3);
		await expect(versions.filter({ hasText: '#3' })).toContainText('current');
		expect(await downloaded(page, row(page, RENAMED).getByRole('button', { name: 'Download' }))).toBe(FIRST);
	});
});
