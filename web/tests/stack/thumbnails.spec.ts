import { expect, test, type Browser, type BrowserContext, type Locator, type Page } from '@playwright/test';
import { contents, createFolder, openDriveRoot, openFolder, row, uploadText } from './drive.ts';
import { devUser, WEB_URL } from './env.ts';
import { openSignedIn, signIn } from './session.ts';

/**
 * Thumbnails against the stack (thumbnails tasks.md 5.3): the member uploads a photo, sees its
 * picture in the grid, and shares the folder twice; a visitor sees the picture through the link
 * without a download cap and only icons through the one with a cap. The server must embed the
 * decoder module (RUSTDRIVE_THUMBNAIL_MODULE when it is built; see web/README.md), or thumbnails
 * are off. Names are unique per run, so the suite can run again on the same stack.
 */
const RUN = Date.now().toString(36);
const FOLDER = `Holiday ${RUN}`;
const PHOTO = `beach ${RUN}.jpg`;
const NOTE = `notes ${RUN}.txt`;

/** The extra contexts a test opened; closed after each test. */
const opened: BrowserContext[] = [];
test.afterEach(async () => {
	await Promise.all(opened.splice(0).map((context) => context.close()));
});

async function visitor(browser: Browser): Promise<Page> {
	const context = await browser.newContext({ baseURL: WEB_URL });
	opened.push(context);
	return context.newPage();
}

/** A 1600x1200 JPEG drawn in the page, so the suite needs no binary fixture. */
async function photo(page: Page): Promise<Buffer> {
	const dataUrl = await page.evaluate(() => {
		const canvas = document.createElement('canvas');
		canvas.width = 1600;
		canvas.height = 1200;
		const context = canvas.getContext('2d')!;
		const sky = context.createLinearGradient(0, 0, 0, 1200);
		sky.addColorStop(0, '#3a7bd5');
		sky.addColorStop(1, '#f5d76e');
		context.fillStyle = sky;
		context.fillRect(0, 0, 1600, 1200);
		context.fillStyle = '#e8c07d';
		context.fillRect(0, 800, 1600, 400);
		return canvas.toDataURL('image/jpeg', 0.9);
	});
	return Buffer.from(dataUrl.split(',')[1]!, 'base64');
}

/** The grid tile of `name`. */
function tile(page: Page, name: string): Locator {
	return contents(page).locator('ul.grid > li').filter({ has: page.getByRole('link', { name, exact: true }) });
}

/** A picture that has loaded and decoded: shown in its box, from a `blob:` URL, decorative. */
async function expectPicture(box: Locator): Promise<void> {
	const img = box.locator('[data-testid="thumbnail"].shown img');
	await expect(img).toBeVisible();
	await expect(img).toHaveAttribute('alt', '');
	await expect(img).toHaveAttribute('src', /^blob:/);
	expect(await img.evaluate((element: HTMLImageElement) => element.naturalWidth)).toBeGreaterThan(0);
}

/**
 * The thumbnail shows in the grid. The job is queued on the first view and the tile asks for
 * 15 s; on a slow runner the picture can be made after that, so the folder is opened again.
 */
async function pictureInGrid(page: Page, name: string): Promise<void> {
	const folder = page.url();
	await expect(async () => {
		if (!(await page.getByRole('button', { name: 'Grid', pressed: true }).isVisible())) {
			await openSignedIn(page, folder);
			await page.getByRole('button', { name: 'Grid' }).click();
		}
		await expectPicture(tile(page, name));
	}).toPass({ timeout: 90_000, intervals: [20_000] });
}

async function createLink(page: Page, downloadLimit?: number): Promise<string> {
	await row(page, FOLDER).getByRole('button', { name: `Share ${FOLDER}` }).click();
	const dialog = page.getByRole('dialog', { name: `Share “${FOLDER}”` });
	const form = dialog.getByRole('form', { name: 'Create a link' });
	await form.getByLabel('Access').selectOption('view');
	if (downloadLimit !== undefined) await form.getByLabel('Download limit').fill(String(downloadLimit));
	await form.getByRole('button', { name: 'Create link' }).click();
	const field = dialog.getByLabel('New link');
	await expect(field).toHaveValue(/\/s\/[^/]+$/);
	const url = await field.inputValue();
	await dialog.getByRole('button', { name: 'Done' }).click();
	await dialog.getByRole('button', { name: 'Close', exact: true }).click();
	return url;
}

/** The paths of the link thumbnail requests `page` sends from now on. */
function thumbnailRequests(page: Page): string[] {
	const paths: string[] = [];
	page.on('request', (request) => {
		const path = new URL(request.url()).pathname;
		if (/^\/v1\/s\/[^/]+\/thumbnail$/.test(path)) paths.push(path);
	});
	return paths;
}

test('a photo shows its thumbnail in the grid and through a link without a download cap', async ({ page, browser }) => {
	await test.step('the member uploads a photo and a text file', async () => {
		await signIn(page, devUser('member'));
		await openDriveRoot(page);
		await createFolder(page, FOLDER);
		await openFolder(page, FOLDER);
		await page.getByLabel('Upload files').setInputFiles({ name: PHOTO, mimeType: 'image/jpeg', buffer: await photo(page) });
		await expect(page.getByTestId('upload-entry').filter({ hasText: PHOTO })).toContainText('Done');
		await uploadText(page, NOTE, `notes ${RUN}\n`);
	});

	await test.step('the grid shows the picture in place of the icon, and nothing moves', async () => {
		const served = page.waitForResponse((r) => /\/v1\/files\/[^/]+\/thumbnail$/.test(new URL(r.url()).pathname) && r.status() === 200, {
			timeout: 90_000
		});
		await page.getByRole('button', { name: 'Grid' }).click();
		const media = tile(page, PHOTO).locator('.tile-media');
		await expect(media).toBeVisible();
		const before = await media.boundingBox();

		await pictureInGrid(page, PHOTO);
		const response = await served;
		expect(response.headers()['content-type']).toBe('image/jpeg');
		expect(await tile(page, PHOTO).locator('.tile-media').boundingBox()).toEqual(before);
		// The text file keeps its icon, and the list view keeps icons for both.
		await expect(tile(page, NOTE).locator('[data-testid="thumbnail"]')).toHaveCount(0);
		await expect(tile(page, NOTE).locator('.type-icon')).toBeVisible();
		await page.getByRole('button', { name: 'List' }).click();
		await expect(row(page, PHOTO).locator('img')).toHaveCount(0);
	});

	let open = '';
	let capped = '';
	await test.step('the member creates a link without a cap and one with a download cap', async () => {
		await openDriveRoot(page);
		open = await createLink(page);
		capped = await createLink(page, 1);
	});

	await test.step('a visitor sees the picture through the link without a cap, which counts no download', async () => {
		const guest = await visitor(browser);
		const asked = thumbnailRequests(guest);
		await guest.goto(open);
		await expect(guest.getByRole('heading', { name: FOLDER })).toBeVisible();
		const item = guest.getByRole('listitem').filter({ hasText: PHOTO });
		await expect(async () => {
			await guest.goto(open);
			await expectPicture(item);
		}).toPass({ timeout: 60_000, intervals: [5_000] });
		expect(asked.length).toBeGreaterThan(0);
		await expect(guest.getByRole('listitem').filter({ hasText: NOTE }).locator('.type-icon')).toBeVisible();
		await expect(guest.getByRole('button', { name: `Download ${PHOTO}` })).toBeEnabled();

		await row(page, FOLDER).getByRole('button', { name: `Share ${FOLDER}` }).click();
		const dialog = page.getByRole('dialog', { name: `Share “${FOLDER}”` });
		await expect(dialog.getByTestId('link').filter({ hasText: '0 downloads' })).toHaveCount(1);
		await expect(dialog.getByTestId('link').filter({ hasText: '0 of 1 downloads' })).toHaveCount(1);
		await dialog.getByRole('button', { name: 'Close', exact: true }).click();
	});

	await test.step('a visitor sees only icons through the link with a cap, and nothing is asked for', async () => {
		const guest = await visitor(browser);
		const asked = thumbnailRequests(guest);
		await guest.goto(capped);
		await expect(guest.getByRole('heading', { name: FOLDER })).toBeVisible();
		await expect(guest.getByText('1 downloads left on this link.')).toBeVisible();
		const item = guest.getByRole('listitem').filter({ hasText: PHOTO });
		await expect(item.locator('.type-icon[data-type="image"]')).toBeVisible();
		await expect(guest.locator('[data-testid="thumbnail"]')).toHaveCount(0);
		await expect(guest.locator('img')).toHaveCount(0);
		expect(asked).toEqual([]);
	});
});
