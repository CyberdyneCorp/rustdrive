import { expect, test, type Browser, type BrowserContext, type Locator, type Page } from '@playwright/test';
import { createFolder, downloaded, openDriveRoot, openFolder, row, uploadText } from './drive.ts';
import { devUser, WEB_URL } from './env.ts';
import { signIn, subjectOf } from './session.ts';

/**
 * Sharing flows against the stack (tasks.md 8.4): a folder shared with another user, a password
 * link opened anonymously, and a file request answered anonymously. The owner is the seeded
 * member; the grantee is the seeded guest. Names are unique per run, so the suite can run again
 * on the same stack.
 */
const RUN = Date.now().toString(36);

// Copying a new link's URL writes to the clipboard, which the test then reads back.
test.use({ permissions: ['clipboard-read', 'clipboard-write'] });

/** The extra contexts a test opened; closed after each test. */
const opened: BrowserContext[] = [];
test.afterEach(async () => {
	await Promise.all(opened.splice(0).map((context) => context.close()));
});

/** A fresh browser context of its own: another person, signed in or not. */
async function newPage(browser: Browser): Promise<Page> {
	const context = await browser.newContext({ baseURL: WEB_URL });
	opened.push(context);
	return context.newPage();
}

/** The EICAR test file, assembled at run time so the source itself never trips a scanner. */
const EICAR = ['X5O!P%@AP[4\\PZX54(P^)7CC)7}$', 'EICAR-STANDARD-ANTIVIRUS-TEST-FILE!$H+H*'].join('');

/** Creates folder `name` in the personal drive's root with one text file, and returns to the root. */
async function folderWithFile(page: Page, name: string, file: string, text: string): Promise<void> {
	await openDriveRoot(page);
	await createFolder(page, name);
	await openFolder(page, name);
	await uploadText(page, file, text);
	await openDriveRoot(page);
}

/** Reloads `page` until `target` shows: for what the worker (here, the virus scan) adds later. */
async function shownAfterReload(page: Page, target: Locator): Promise<void> {
	await expect(async () => {
		await page.reload();
		await expect(target).toBeVisible({ timeout: 2_000 });
	}).toPass({ timeout: 60_000 });
}

function shareDialog(page: Page, name: string) {
	return page.getByRole('dialog', { name: `Share “${name}”` });
}

async function openShareDialog(page: Page, name: string) {
	await row(page, name).getByRole('button', { name: `Share ${name}` }).click();
	const dialog = shareDialog(page, name);
	await expect(dialog.getByRole('heading', { name: 'People with access' })).toBeVisible();
	return dialog;
}

test('the owner shares a folder and the grantee opens it from Shared with me', async ({ page, browser }) => {
	const FOLDER = `Plans ${RUN}`;
	const FILE = `roadmap ${RUN}.txt`;
	const guestPage = await newPage(browser);
	let guestSubject = '';

	await test.step('the grantee signs in once, so the tenant knows them', async () => {
		await signIn(guestPage, devUser('guest'));
		// Answered means the API has seen the guest, who can then be named in a grant.
		const [response] = await Promise.all([
			guestPage.waitForResponse((r) => new URL(r.url()).pathname === '/v1/shared-with-me' && r.ok()),
			guestPage.goto('/shared-with-me')
		]);
		guestSubject = await subjectOf(response.request());
		await expect(guestPage.getByRole('heading', { name: 'Shared with me' })).toBeVisible();
	});

	await test.step('the owner shares a folder with the grantee as viewer', async () => {
		await signIn(page, devUser('member'));
		await folderWithFile(page, FOLDER, FILE, `roadmap ${RUN}\n`);
		const dialog = await openShareDialog(page, FOLDER);
		const form = dialog.getByRole('form', { name: 'Share with' });
		await form.getByLabel('Share with').selectOption('user');
		await form.getByLabel('User ID').fill(guestSubject);
		await form.getByLabel('Role').selectOption('viewer');
		await form.getByRole('button', { name: 'Share' }).click();
		await expect(dialog.getByTestId('grant').filter({ hasText: `User ${guestSubject}` })).toBeVisible();
		await dialog.getByRole('button', { name: 'Close', exact: true }).click();
	});

	await test.step('the grantee sees it under Shared with me and opens it', async () => {
		const item = guestPage.getByTestId('shared-item').filter({ hasText: FOLDER });
		// The grant reaches the graph on the request path or, failing that, through the relay.
		await shownAfterReload(guestPage, item);
		await expect(item).toContainText('Viewer');
		await item.getByRole('link', { name: FOLDER }).click();
		await expect(guestPage.getByRole('navigation', { name: 'Breadcrumbs' })).toContainText(FOLDER);
		await expect(row(guestPage, FILE)).toBeVisible();
	});
});

test('the owner creates a password link and an anonymous visitor opens it with the password', async ({ page, browser }) => {
	const FOLDER = `Press kit ${RUN}`;
	const FILE = `logo ${RUN}.txt`;
	const TEXT = `logo ${RUN}\n`;
	const PASSWORD = `open sesame ${RUN}`;
	let url = '';

	await test.step('the owner creates the link; its URL is shown once and copied', async () => {
		await signIn(page, devUser('member'));
		await folderWithFile(page, FOLDER, FILE, TEXT);
		const dialog = await openShareDialog(page, FOLDER);
		const form = dialog.getByRole('form', { name: 'Create a link' });
		await form.getByLabel('Access').selectOption('view');
		await form.getByLabel('Password').fill(PASSWORD);
		await form.getByRole('button', { name: 'Create link' }).click();

		const field = dialog.getByLabel('New link');
		await expect(field).toHaveValue(/\/s\/[^/]+$/);
		url = await field.inputValue();
		await dialog.getByRole('button', { name: 'Copy link' }).click();
		await expect(dialog.getByRole('status').filter({ hasText: 'Copied.' })).toBeVisible();
		expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(url);

		await dialog.getByRole('button', { name: 'Done' }).click();
		await expect(dialog.getByLabel('New link')).toHaveCount(0);
		await expect(dialog.getByTestId('link').filter({ hasText: 'password' })).toHaveCount(1);
		await dialog.getByRole('button', { name: 'Close', exact: true }).click();
		// Opening the dialog again lists the link, never its URL.
		const again = await openShareDialog(page, FOLDER);
		await expect(again.getByTestId('link')).toHaveCount(1);
		await expect(again.getByLabel('New link')).toHaveCount(0);
		await again.getByRole('button', { name: 'Close', exact: true }).click();
	});

	await test.step('an anonymous visitor is refused with a wrong password', async () => {
		const visitor = await newPage(browser);
		await visitor.goto(url);
		const prompt = visitor.getByRole('form', { name: 'Link password' });
		await prompt.getByLabel('Password').fill('not the password');
		await prompt.getByRole('button', { name: 'Open' }).click();
		await expect(prompt.getByRole('alert')).toHaveText('That password is not right. Try again.');
		await expect(visitor.getByRole('heading', { name: FOLDER })).toHaveCount(0);

		await test.step('and sees the folder and its file with the right one', async () => {
			await prompt.getByLabel('Password').fill(PASSWORD);
			await prompt.getByRole('button', { name: 'Open' }).click();
			await expect(visitor.getByRole('heading', { name: 'Shared with you' })).toBeVisible();
			await expect(visitor.getByRole('heading', { name: FOLDER })).toBeVisible();
			expect(await downloaded(visitor, visitor.getByRole('button', { name: `Download ${FILE}` }))).toBe(TEXT);
		});
	});
});

test('an anonymous visitor answers a file request and the owner sees the file after the scan', async ({ page, browser }) => {
	const FOLDER = `Receipts ${RUN}`;
	const TITLE = `Send your receipts ${RUN}`;
	const UPLOADER = `Ann ${RUN}`;
	const FILE = `receipt ${RUN}.txt`;
	const TEXT = `receipt ${RUN}\n`;
	const INFECTED = `infected ${RUN}.txt`;
	let url = '';

	await test.step('the owner creates a file request for a folder', async () => {
		await signIn(page, devUser('member'));
		await openDriveRoot(page);
		await createFolder(page, FOLDER);
		await openFolder(page, FOLDER);
		await page.getByRole('button', { name: 'File requests' }).click();
		const dialog = page.getByRole('dialog', { name: `File requests for “${FOLDER}”` });
		const form = dialog.getByRole('form', { name: 'Create a file request' });
		await form.getByLabel('Title').fill(TITLE);
		await form.getByRole('button', { name: 'Create request' }).click();
		const field = dialog.getByLabel('Request link');
		await expect(field).toHaveValue(/\/r\/[^/]+$/);
		url = await field.inputValue();
		await dialog.getByRole('button', { name: 'Done' }).click();
		await expect(dialog.getByTestId('file-request').filter({ hasText: TITLE })).toContainText('Open');
		await dialog.getByRole('button', { name: 'Close', exact: true }).click();
	});

	await test.step('an anonymous visitor uploads a file', async () => {
		const visitor = await newPage(browser);
		await visitor.goto(url);
		await expect(visitor.getByRole('heading', { name: TITLE })).toBeVisible();
		await visitor.getByLabel('Your name').fill(UPLOADER);
		await visitor.getByLabel('Choose files').setInputFiles({ name: FILE, mimeType: 'text/plain', buffer: Buffer.from(TEXT) });
		await expect(visitor.getByTestId('upload').filter({ hasText: FILE })).toHaveAttribute('data-status', 'done');
		await expect(visitor.getByTestId('upload').filter({ hasText: FILE })).toContainText('Received');
		// The scanner flags this one: it is accepted, quarantined, and never shown to the owner.
		await visitor.getByLabel('Choose files').setInputFiles({ name: INFECTED, mimeType: 'text/plain', buffer: Buffer.from(EICAR) });
		await expect(visitor.getByTestId('upload').filter({ hasText: INFECTED })).toHaveAttribute('data-status', 'done');
	});

	await test.step('the owner finds it in the uploader’s subfolder once the scan released it', async () => {
		// Uploads land in "<name> (unverified) <day>"; the file shows once the scan released it.
		const subfolder = new RegExp(`${UPLOADER} \\(unverified\\) \\d{4}-\\d{2}-\\d{2}`);
		await shownAfterReload(page, row(page, subfolder));
		await openFolder(page, subfolder);
		await shownAfterReload(page, row(page, FILE));
		expect(await downloaded(page, row(page, FILE).getByRole('button', { name: 'Download' }))).toBe(TEXT);
		// Uploaded before the clean file was released, yet never shown: quarantine held it.
		await page.reload();
		await expect(row(page, FILE)).toBeVisible();
		await expect(row(page, INFECTED)).toHaveCount(0);
	});
});
