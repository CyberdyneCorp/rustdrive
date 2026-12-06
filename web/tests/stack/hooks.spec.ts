import { existsSync } from 'node:fs';
import { resolve } from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { contents, createFolder, openDriveRoot, openFolder, row, uploadText } from './drive.ts';
import { API_URL, devUser } from './env.ts';
import { signIn } from './session.ts';

/**
 * Phase-5 task 7.3, upload hooks: the admin uploads the reject-executables example in Admin →
 * Upload hooks, tests it on an executable, binds it before commit to a folder of this run, and an
 * executable uploaded there is rejected with the hook's reason while a text file passes. The
 * stack serves `rustdrive serve --role hooks` next to the node (serve-rustdrive.sh). The binding
 * is scoped to the run's folder and removed at the end, so nothing else on the stack runs it.
 *
 * The component: `RUSTDRIVE_HOOK_COMPONENT`, default `build/hooks/reject-executables.wasm` at the
 * repository root (`scripts/build_hooks.sh` writes it there).
 */
const RUN = Date.now().toString(36);
const FOLDER = `Hooked ${RUN}`;
const COMPONENT = resolve(process.env.RUSTDRIVE_HOOK_COMPONENT ?? '../build/hooks/reject-executables.wasm');
const REASON = 'ELF executables are not allowed';
const EXECUTABLE = { name: `tool ${RUN}.bin`, mimeType: 'application/octet-stream', buffer: Buffer.from('\x7fELF\x02\x01\x01\x00stack executable\n', 'latin1') };

/** Uploads the component in the form and returns its new version (every earlier one stays). */
async function uploadComponent(page: Page): Promise<number> {
	const versions = page.getByTestId('hook-component').filter({ hasText: 'reject_executables' }).locator('td:nth-child(2)');
	const form = page.getByRole('form', { name: 'Upload a component' });
	await expect(page.getByText('No components uploaded yet.').or(page.getByTestId('hook-component').first())).toBeVisible();
	const before = await versions.count();
	await form.getByLabel('Name').fill('reject_executables');
	await form.getByLabel('Component (.wasm)').setInputFiles(COMPONENT);
	const [response] = await Promise.all([
		page.waitForResponse((r) => r.url().startsWith(`${API_URL}/v1/hooks?`) && r.request().method() === 'POST'),
		form.getByRole('button', { name: 'Upload' }).click()
	]);
	expect(response.status()).toBe(201);
	await expect(versions).toHaveCount(before + 1);
	return Math.max(...(await versions.allInnerTexts()).map(Number));
}

/** Picks this run's folder in the binding form's folder picker. */
async function chooseFolder(page: Page): Promise<void> {
	const form = page.getByRole('form', { name: 'New binding' });
	await form.getByRole('button', { name: 'Choose folder' }).click();
	const picker = form.getByRole('group', { name: 'Choose a root folder' });
	// The personal drive is "My Drive"; the picker opens its root.
	await picker.getByLabel('Drive').selectOption({ label: 'My Drive' });
	await picker.getByRole('button', { name: FOLDER, exact: true }).click();
	await picker.getByRole('button', { name: 'Use this folder' }).click();
	await expect(form.getByTestId('binding-folder')).toHaveText(FOLDER);
}

test('an admin uploads, tests and binds a hook, and an upload is rejected with its reason', async ({ page }) => {
	test.setTimeout(240_000);
	expect(existsSync(COMPONENT), `${COMPONENT} is missing: run scripts/build_hooks.sh build/hooks`).toBe(true);
	await signIn(page, devUser('admin'));
	let version = 0;
	const label = () => `reject_executables v${version}`;

	await test.step("create this run's folder", async () => {
		await openDriveRoot(page);
		await createFolder(page, FOLDER);
	});

	await test.step('upload the component', async () => {
		await page.goto('/admin/hooks');
		version = await uploadComponent(page);
		await expect(page.getByRole('button', { name: `Test and runs of ${label()}` })).toBeVisible();
	});

	await test.step('test it on an executable: rejected with the reason, nothing committed', async () => {
		await page.getByRole('button', { name: `Test and runs of ${label()}` }).click();
		const panel = page.getByRole('region', { name: label() });
		await panel.getByLabel('Sample file').setInputFiles(EXECUTABLE);
		await panel.getByRole('button', { name: 'Run test' }).click();
		const result = panel.getByTestId('test-result');
		await expect(result).toContainText('Before commit: Rejected');
		await expect(result).toContainText(REASON);
		await expect(panel.getByTestId('hook-run').first()).toContainText('Test');
	});

	await test.step("bind it before commit to this run's folder, enabled", async () => {
		await page.getByRole('button', { name: 'New binding' }).click();
		const form = page.getByRole('form', { name: 'New binding' });
		await form.getByLabel('Component version').selectOption({ label: label() });
		await form.getByLabel('Trigger').selectOption({ label: 'Before commit (can reject)' });
		await chooseFolder(page);
		await form.getByLabel('Enabled').check();
		await form.getByRole('button', { name: 'Create binding' }).click();
		const binding = page.getByTestId('hook-binding').filter({ hasText: label() });
		await expect(binding).toContainText(FOLDER);
		await expect(binding).toContainText('Enabled');
	});

	await test.step('an executable uploaded there is rejected with the reason; a text file passes', async () => {
		await openDriveRoot(page);
		await openFolder(page, FOLDER);
		await page.getByLabel('Upload files').setInputFiles(EXECUTABLE);
		const entry = page.getByTestId('upload-entry').filter({ hasText: EXECUTABLE.name });
		await expect(entry.getByTestId('upload-rejection')).toHaveText(REASON);
		await uploadText(page, `notes ${RUN}.txt`, 'plain text\n');
		await expect(row(page, EXECUTABLE.name)).toHaveCount(0);
		await expect(contents(page).getByRole('row')).not.toHaveCount(0);
	});

	await test.step('the rejection is in the run history; remove the binding', async () => {
		await page.goto('/admin/hooks');
		await page.getByRole('button', { name: `Test and runs of ${label()}` }).click();
		const runs = page.getByRole('region', { name: label() }).getByTestId('hook-run');
		await expect(runs.filter({ hasText: 'Before commit' }).filter({ hasText: REASON })).not.toHaveCount(0);
		await page.getByRole('button', { name: `Remove ${label()}` }).click();
		await page.getByRole('alertdialog', { name: 'Remove binding' }).getByRole('button', { name: 'Remove' }).click();
		await expect(page.getByTestId('hook-binding').filter({ hasText: label() })).toHaveCount(0);
	});
});
