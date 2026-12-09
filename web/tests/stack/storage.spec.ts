import { expect, test, type Page } from '@playwright/test';
import { createFolder, openDriveRoot, openFolder, row, uploadText } from './drive.ts';
import { devUser } from './env.ts';
import { grantCredits, mine, mint } from './publishing.ts';
import { signIn } from './session.ts';

/**
 * Phase-6 task 7.3, storage: the tenant admin pins a file and sees its CID appear in the storage
 * panel without a reload (the `ipfs.pinned` event), then archives it through the cost dialog and
 * sees the archive confirmed once arlocal mines (`arweave.confirmed`). The node pins on the compose
 * Kubo and archives on arlocal (serve-rustdrive.sh); the operator grants the credits with the
 * admin CLI.
 */
const RUN = Date.now().toString(36);
const FOLDER = `Storage ${RUN}`;
const FILE = `ledger ${RUN}.txt`;

const panel = (page: Page) => page.getByRole('region', { name: 'Storage' });

test('pin a file and see its CID, then archive it through the cost dialog', async ({ page }) => {
	test.setTimeout(240_000);
	await signIn(page, devUser('admin'));
	await openDriveRoot(page);
	await createFolder(page, FOLDER);
	await openFolder(page, FOLDER);
	await uploadText(page, FILE, `figures ${RUN}\n`);
	await row(page, FILE).getByRole('button', { name: `Storage of ${FILE}` }).click();
	await expect(panel(page)).toContainText('Not pinned.');

	await test.step('the pin shows its CID live', async () => {
		await panel(page).getByRole('button', { name: 'Pin to IPFS' }).click();
		const pin = panel(page).getByTestId('pin');
		await expect(pin).toContainText('pinned', { timeout: 60_000 });
		await expect(pin.locator('code')).toHaveText(/^baf[a-z2-7]{50,}$/);
	});

	await test.step('the archive dialog shows the cost and archives on confirmation', async () => {
		await mint();
		grantCredits(1_000_000_000_000n);
		await panel(page).getByRole('button', { name: 'Archive to Arweave…' }).click();
		const estimate = page.getByRole('definition').filter({ hasText: 'AR' }).first();
		await expect(page.getByLabel('Estimate')).toBeVisible();
		await expect(estimate).toBeVisible();
		await expect(page.getByRole('note').filter({ hasText: 'permanent' })).toBeVisible();
		await page.getByRole('button', { name: 'Archive permanently' }).click();
		await expect(page.getByRole('status').filter({ hasText: 'Archive requested' })).toBeVisible();
		await page.getByRole('button', { name: 'Done' }).click();
	});

	await test.step('the archive is confirmed once arlocal mines', async () => {
		const archive = panel(page).getByTestId('archive');
		await expect(archive).toBeVisible();
		await expect(async () => {
			await mine();
			await expect(archive).toContainText('confirmed', { timeout: 2_000 });
		}).toPass({ timeout: 120_000 });
	});
});
