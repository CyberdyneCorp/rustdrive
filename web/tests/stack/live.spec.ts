import { expect, test } from '@playwright/test';
import { createFolder, openDriveRoot, openFolder, row, uploadText } from './drive.ts';
import { API_URL, devUser, WEB_URL } from './env.ts';
import { signIn } from './session.ts';

/**
 * Phase-5 task 7.3, live updates: a second browser with the same folder open sees a rename made
 * in the first one without reloading, through the change stream (`GET /v1/changes/watch`). The
 * second browser reuses the first one's Pyloros session cookie, so it signs in without another
 * password sign-in. The feed's polling fallback runs every 10 s; the rename must show sooner.
 */
const RUN = Date.now().toString(36);
const FOLDER = `Live ${RUN}`;
const FILE = `draft ${RUN}.txt`;
const RENAMED = `final ${RUN}.txt`;

test('a second browser sees a rename live', async ({ page, browser }) => {
	test.setTimeout(240_000);
	await signIn(page, devUser('admin'));

	await test.step('the first browser makes a folder with a file', async () => {
		await openDriveRoot(page);
		await createFolder(page, FOLDER);
		await openFolder(page, FOLDER);
		await uploadText(page, FILE, `live ${RUN}\n`);
	});

	const second = await browser.newContext({ baseURL: WEB_URL, storageState: await page.context().storageState() });
	try {
		const other = await second.newPage();
		await test.step('the second browser opens the same folder and streams changes', async () => {
			// A failed stream (401, CORS, 5xx) would fall back to polling, which could still show the
			// rename in time: require the stream itself to be open.
			const watching = other.waitForResponse(
				(r) => r.url().startsWith(`${API_URL}/v1/changes/watch`) && r.status() === 200
			);
			await other.goto('/');
			await expect(other.getByTestId('user-name')).toBeVisible();
			await openDriveRoot(other);
			await openFolder(other, FOLDER);
			await expect(row(other, FILE)).toBeVisible();
			const stream = await watching;
			expect(stream.headers()['content-type']).toContain('text/event-stream');
		});

		await test.step('a rename in the first browser shows in the second without a reload', async () => {
			await row(page, FILE).getByRole('button', { name: 'Rename' }).click();
			await page.getByLabel('New name').fill(RENAMED);
			await page.getByRole('button', { name: 'Save' }).click();
			await expect(row(page, RENAMED)).toBeVisible();
			await expect(row(other, RENAMED)).toBeVisible({ timeout: 5_000 });
			await expect(row(other, FILE)).toHaveCount(0);
		});
	} finally {
		await second.close();
	}
});
