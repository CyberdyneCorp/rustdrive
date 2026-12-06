import { spawn, type ChildProcess } from 'node:child_process';
import { resolve } from 'node:path';
import { expect, test } from '@playwright/test';
import { openDriveRoot, uploadText } from './drive.ts';
import { API_URL, devUser } from './env.ts';
import { api, bearerToken, signIn } from './session.ts';

/**
 * Phase-5 task 7.3, webhooks: the admin (who holds `drive.webhooks.manage`) creates a webhook in
 * Settings → Webhooks, uploads a file, and sees the delivery in the log as delivered. The
 * receiver is tests/events/receiver.py on the loopback: it checks each delivery with the receiver
 * example of docs/api/webhooks.md and answers 204 only when the signature holds, so "Delivered"
 * means the signature verified. The node runs with the egress development overrides
 * (serve-rustdrive.sh) so it may post to it over plain HTTP.
 */
const RUN = Date.now().toString(36);
const RECEIVER_PORT = Number(process.env.RUSTDRIVE_WEBHOOK_RECEIVER_PORT ?? '18425');
const RECEIVER = `http://127.0.0.1:${RECEIVER_PORT}`;
const TARGET = `${RECEIVER}/rustdrive-${RUN}`;
const FILE = `webhook ${RUN}.txt`;

let receiver: ChildProcess | undefined;

test.beforeAll(async () => {
	receiver = spawn('python3', ['-I', resolve('../tests/events/receiver.py'), String(RECEIVER_PORT)], { stdio: 'inherit' });
	await expect(async () => {
		expect((await fetch(`${RECEIVER}/deliveries`)).ok).toBe(true);
	}).toPass({ timeout: 15_000 });
});

test.afterAll(() => {
	receiver?.kill();
});

interface Received {
	verified: Array<{ type: string; fileId: string | null }>;
	refused: number;
}

test('an admin creates a webhook and sees a signed delivery in the log', async ({ page }) => {
	test.setTimeout(240_000);
	await signIn(page, devUser('admin'));

	await test.step('create the webhook and arm the receiver with its one-time secret', async () => {
		const listing = page.waitForRequest((r) => r.url().startsWith(`${API_URL}/v1/webhooks`) && r.method() === 'GET');
		await page.goto('/settings/webhooks');
		// The everyday token never holds rustdrive:admin (only /admin routes ask for it), so even an
		// admin sees only their own subscriptions here, not the whole tenant's.
		const me = (await (await api(await bearerToken(await listing), '/v1/me')).json()) as { scopes: string[] };
		expect(me.scopes).not.toContain('rustdrive:admin');
		await page.getByRole('button', { name: 'New webhook' }).click();
		await page.getByLabel('Target URL').fill(TARGET);
		await page.getByLabel('Event kinds').fill('file.created');
		await page.getByRole('button', { name: 'Create' }).click();
		const secret = await page.getByLabel('Signing secret').inputValue();
		expect(secret).toMatch(/^whsec_/);
		const armed = await fetch(`${RECEIVER}/secret`, { method: 'PUT', body: secret });
		expect(armed.status).toBe(204);
		await page.getByRole('button', { name: 'Done' }).click();
		await expect(page.getByTestId('webhook').filter({ hasText: TARGET })).toContainText('Active');
	});

	await test.step('upload a file', async () => {
		await openDriveRoot(page);
		await uploadText(page, FILE, `delivered ${RUN}\n`);
	});

	await test.step('the receiver verified the delivery', async () => {
		await expect(async () => {
			const received = (await (await fetch(`${RECEIVER}/deliveries`)).json()) as Received;
			expect(received.refused).toBe(0);
			expect(received.verified.some((d) => d.type === 'file.created')).toBe(true);
		}).toPass({ timeout: 60_000 });
	});

	await test.step('the delivery log shows it delivered', async () => {
		await page.goto('/settings/webhooks');
		const log = page.getByRole('region', { name: 'Delivery log' });
		await expect(async () => {
			await page.getByRole('button', { name: `Deliveries of ${TARGET}` }).click();
			await expect(log.getByTestId('delivery').filter({ hasText: 'file.created' })).toContainText('Delivered', { timeout: 2_000 });
		}).toPass({ timeout: 60_000 });
		await log.getByRole('button', { name: 'Close' }).click();
	});

	await test.step('delete the webhook, so the stack stops posting to this receiver', async () => {
		await page.getByRole('button', { name: `Delete ${TARGET}` }).click();
		await page.getByRole('alertdialog', { name: 'Delete webhook' }).getByRole('button', { name: 'Delete' }).click();
		await expect(page.getByTestId('webhook').filter({ hasText: TARGET })).toHaveCount(0);
	});
});
