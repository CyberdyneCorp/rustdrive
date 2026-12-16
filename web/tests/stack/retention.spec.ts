import { expect, test, type Browser, type BrowserContext, type Page } from '@playwright/test';
import { createFolder, openDriveRoot, openFolder, row, rowAction, uploadText } from './drive.ts';
import { devUser, WEB_URL } from './env.ts';
import { bearerToken, fileId, openSignedIn, signIn, uploadVersion } from './session.ts';

/**
 * Retention task 5.4: an admin places a legal hold on a member's folder in Admin → Retention. The
 * member then cannot delete a file in it, or a version of it, for good, and is told only that the
 * retention rules keep it. Emptying the trash leaves it and deletes the rest. Once the hold is
 * lifted the file is deleted.
 */
const RUN = Date.now().toString(36);
const HOLD = `Case ${RUN}`;
const KEPT = "This content is kept by your organization's retention rules.";

const opened: BrowserContext[] = [];
test.afterEach(async () => {
	await Promise.all(opened.splice(0).map((context) => context.close()));
});

async function newPage(browser: Browser): Promise<Page> {
	const context = await browser.newContext({ baseURL: WEB_URL });
	opened.push(context);
	return context.newPage();
}

const trashed = (page: Page, name: string) => page.getByRole('region', { name: 'Trash' }).getByRole('checkbox', { name });

/** Selects `name` in the open trash and deletes it for good. */
async function deleteForever(page: Page, name: string): Promise<void> {
	await trashed(page, name).check();
	await page.getByRole('button', { name: 'Delete forever' }).click();
}

test('a hold stops permanent deletes until it is lifted', async ({ browser }) => {
	test.setTimeout(180_000);
	const member = await newPage(browser);
	const admin = await newPage(browser);
	const held = `held ${RUN}.txt`;
	const free = `free ${RUN}.txt`;
	const folder = `Evidence ${RUN}`;
	let folderId = '';
	let trashPath = '';

	await test.step('the member stores a file with two versions in a folder, and a file outside it', async () => {
		await signIn(member, devUser('member'));
		await openDriveRoot(member);
		trashPath = `${new URL(member.url()).pathname}/trash`;
		await uploadText(member, free, 'free');
		await createFolder(member, folder);
		const listing = member.waitForRequest((request) => new URL(request.url()).searchParams.has('parentId'));
		await openFolder(member, folder);
		const token = await bearerToken(await listing);
		folderId = new URL(member.url()).pathname.split('/').at(-1)!;
		await uploadText(member, held, 'one');
		await uploadVersion(token, await fileId(token, folderId, held), 'two');
	});

	await test.step('the admin places a hold on the folder', async () => {
		await signIn(admin, devUser('admin'));
		await openSignedIn(admin, '/admin/retention');
		await admin.getByRole('button', { name: 'Place a hold' }).click();
		const form = admin.getByRole('dialog', { name: 'Place a hold' });
		await form.getByLabel('Name', { exact: true }).fill(HOLD);
		await form.getByLabel('Reason').fill('Dispute');
		await form.getByLabel('ID', { exact: true }).fill(folderId);
		await form.getByRole('button', { name: 'Add target' }).click();
		await form.getByRole('button', { name: 'Place hold' }).click();
		await expect(admin.getByTestId('hold-notice')).toContainText(`Hold “${HOLD}” placed on 1 target.`);
		await admin.getByRole('button', { name: `Show the targets of ${HOLD}` }).click();
		await expect(admin.getByTestId('held-target')).toContainText(`Folder ${folderId}`);
		await admin.getByRole('button', { name: 'Close' }).click();
	});

	await test.step('the member cannot delete the old version', async () => {
		await rowAction(member, held, 'Versions');
		const versions = member.getByTestId('version');
		await expect(versions).toHaveCount(2);
		await versions.last().getByRole('button', { name: 'Delete' }).click();
		await expect(member.getByRole('alert')).toContainText(KEPT);
		await expect(versions).toHaveCount(2);
		await member.getByRole('button', { name: 'Close' }).click();
	});

	await test.step('the member can trash the file but not delete it for good', async () => {
		for (const name of [held, free]) {
			if (name === free) await openDriveRoot(member);
			await row(member, name).getByRole('checkbox').check();
			await member.getByRole('button', { name: 'Trash', exact: true }).click();
			await expect(row(member, name)).toHaveCount(0);
		}
		await openSignedIn(member, trashPath);
		await deleteForever(member, held);
		await expect(member.getByTestId('operation-failures')).toContainText(`${held}: ${KEPT}`);
	});

	await test.step('emptying the trash keeps the held file and deletes the rest', async () => {
		await member.getByRole('button', { name: 'Empty trash…' }).click();
		await member.getByRole('button', { name: 'Empty trash', exact: true }).click();
		// More than one only when an earlier, failed run left its held file here.
		await expect(member.getByTestId('trash-kept')).toContainText(/^\s*\d+ items? (was|were) not deleted/);
		await expect(trashed(member, free)).toHaveCount(0);
		await expect(trashed(member, held)).toHaveCount(1);
		await expect(member.locator('main')).not.toContainText(/legal|Case/);
	});

	await test.step('the admin lifts the hold with a reason and its name', async () => {
		await admin.getByRole('button', { name: `Lift ${HOLD}` }).click();
		await admin.getByLabel('Reason').fill('Settled');
		await expect(admin.getByRole('button', { name: 'Lift hold' })).toBeDisabled();
		await admin.getByLabel("Type the hold's name to confirm").fill(HOLD);
		await admin.getByRole('button', { name: 'Lift hold' }).click();
		await expect(admin.getByTestId('hold-notice')).toContainText(`Hold “${HOLD}” lifted.`);
		await expect(admin.getByTestId('hold').filter({ hasText: HOLD })).toHaveCount(0);
	});

	await test.step('the member deletes the file for good', async () => {
		await deleteForever(member, held);
		await expect(trashed(member, held)).toHaveCount(0);
		await expect(member.getByTestId('operation-failures')).toHaveCount(0);
	});
});
