import { expect, test } from '@playwright/test';
import { createFolder, openDriveRoot, openFolder, row } from './drive.ts';
import { devUser } from './env.ts';
import { siteUrl } from './publishing.ts';
import { signIn } from './session.ts';

/**
 * Phase-6 task 7.3, publishing: the tenant admin publishes a folder to the Rustdrive target
 * through the preview, loads the site at `<slug>.sites.localhost` in a browser that holds none of
 * the app's cookies or tokens and gets none, then unpublishes it from the sites page and the site
 * answers 404 within 60 s. serve-rustdrive.sh runs the `sites` process.
 */
const RUN = Date.now().toString(36);
const FOLDER = `Site ${RUN}`;
const SLUG = `handbook-${RUN}`;
const INDEX = `<h1>Handbook ${RUN}</h1>`;

test('publish a folder, load it on the sites domain, unpublish it', async ({ page, browser }) => {
	test.setTimeout(240_000);
	await signIn(page, devUser('admin'));
	await openDriveRoot(page);
	await createFolder(page, FOLDER);
	await openFolder(page, FOLDER);
	await page.getByLabel('Upload files').setInputFiles({ name: 'index.html', mimeType: 'text/html', buffer: Buffer.from(INDEX) });
	await expect(row(page, 'index.html')).toBeVisible();

	await test.step('preview, then publish', async () => {
		await page.getByRole('button', { name: 'Publish site' }).click();
		await page.getByRole('radio', { name: 'Rustdrive' }).check();
		await page.getByLabel('Slug').fill(SLUG);
		await page.getByRole('button', { name: 'Preview' }).click();
		await expect(page.getByTestId('preview-files')).toContainText('1');
		await page.getByRole('button', { name: 'Publish', exact: true }).click();
		await expect(page.getByRole('status').filter({ hasText: `${SLUG} is published.` })).toBeVisible();
		await page.getByRole('button', { name: 'Done' }).click();
	});

	const visitor = await browser.newContext();
	try {
		await test.step('the site loads without app cookies or tokens', async () => {
			const site = await visitor.newPage();
			const response = await site.goto(siteUrl(SLUG));
			expect(response?.status()).toBe(200);
			await expect(site.getByRole('heading', { name: `Handbook ${RUN}` })).toBeVisible();
			const headers = await response!.allHeaders();
			expect(headers['set-cookie']).toBeUndefined();
			expect(headers['content-security-policy']).toBeTruthy();
			const sent = await response!.request().allHeaders();
			expect(sent.cookie).toBeUndefined();
			expect(sent.authorization).toBeUndefined();
			expect(await visitor.cookies()).toEqual([]);
		});

		await test.step('unpublished, it answers 404 within 60 s', async () => {
			await page.goto('/sites');
			await page.getByRole('button', { name: `Unpublish ${SLUG}` }).click();
			await page.getByRole('alertdialog', { name: 'Unpublish site' }).getByRole('button', { name: 'Unpublish' }).click();
			await expect(page.getByRole('button', { name: `Unpublish ${SLUG}` })).toHaveCount(0);
			await expect
				.poll(async () => (await visitor.request.get(siteUrl(SLUG))).status(), { timeout: 60_000, intervals: [1_000] })
				.toBe(404);
		});
	} finally {
		await visitor.close();
	}
});
