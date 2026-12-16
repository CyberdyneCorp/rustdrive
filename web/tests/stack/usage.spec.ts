import { expect, test, type Browser, type BrowserContext, type Page } from '@playwright/test';
import { createFolder, openDriveRoot, uploadText } from './drive.ts';
import { devUser, WEB_URL } from './env.ts';
import { accessToken, api, signIn } from './session.ts';

/**
 * Quotas task 6.6: an admin sets the member's storage cap in Admin → Usage, the member then sees
 * the warning banner (the cap is set at about 85 % of what they store) and an upload larger than
 * the room left is refused with the cap message and not retried. The cap is cleared at the end,
 * so the rest of the suite runs uncapped. A cap needs no plan: it is enforced once the tenant's
 * counters were reconciled, which the worker does for every tenant when it starts.
 */
const RUN = Date.now().toString(36);
const MIB = 1024 * 1024;
const GIB = 1024 ** 3;

const opened: BrowserContext[] = [];
test.afterEach(async () => {
	await Promise.all(opened.splice(0).map((context) => context.close()));
});

async function newPage(browser: Browser): Promise<Page> {
	const context = await browser.newContext({ baseURL: WEB_URL });
	opened.push(context);
	return context.newPage();
}

interface Usage {
	caller: { usedBytes: number; pendingBytes: number; capBytes: number | null };
}

test('an admin caps a member, who sees the banner and whose upload past the cap is refused', async ({ browser }) => {
	test.setTimeout(180_000);
	const memberToken = accessToken(devUser('member'));
	const subject = ((await (await api(memberToken, '/v1/me')).json()) as { subject: string }).subject;
	const adminToken = accessToken(devUser('admin'), { adminScope: true });
	const member = await newPage(browser);

	try {
		await test.step('the member stores a file, so they are listed with their usage', async () => {
			await signIn(member, devUser('member'));
			await openDriveRoot(member);
			await createFolder(member, `Quota ${RUN}`);
			await uploadText(member, `seed ${RUN}.txt`, 'x'.repeat(MIB));
		});

		const usage = (await (await api(memberToken, '/v1/usage')).json()) as Usage;
		const stored = usage.caller.usedBytes + usage.caller.pendingBytes;
		// About 85 % used: above the 80 % warning. The refused upload is 1 MiB larger than the room left.
		const capBytes = Math.ceil(stored / 0.85);
		const tooBig = capBytes - stored + MIB;

		await test.step('the admin sets the cap in Admin → Usage', async () => {
			const admin = await newPage(browser);
			await signIn(admin, devUser('admin'));
			await admin.goto('/admin/usage');
			const rowOf = admin.getByTestId('usage-user').filter({ hasText: subject });
			while ((await rowOf.count()) === 0 && (await admin.getByRole('button', { name: 'Load more' }).count()) > 0) {
				await admin.getByRole('button', { name: 'Load more' }).click();
			}
			await rowOf.getByRole('button', { name: `Set the cap of ${subject}` }).click();
			await admin.getByLabel(`Cap of ${subject} in GB`).fill((capBytes / GIB).toFixed(12));
			await admin.getByRole('button', { name: 'Save' }).click();
			// The cell also loses its "No cap" while the form is open, so only the server says it is saved.
			const savedCap = async () => {
				const listed = (await (await api(adminToken, '/v1/admin/usage/users?pageSize=1000')).json()) as { users: Array<{ subject: string; capBytes: number | null }> };
				return listed.users.find((u) => u.subject === subject)?.capBytes ?? 0;
			};
			await expect.poll(async () => Math.abs((await savedCap()) - capBytes), { timeout: 15_000 }).toBeLessThan(16);
			await expect(rowOf.getByTestId('usage-cap')).not.toHaveText('No cap');
		});

		await test.step('the member sees the cap warning', async () => {
			await openDriveRoot(member);
			await expect(member.getByTestId('usage-banner')).toContainText('Your storage cap is at 80 % or more', { timeout: 70_000 });
		});

		await test.step('an upload past the cap is refused with the cap message, once', async () => {
			let creations = 0;
			member.on('request', (request) => {
				if (request.method() === 'POST' && new URL(request.url()).pathname === '/v1/uploads') creations += 1;
			});
			const name = `too big ${RUN}.bin`;
			await member.getByLabel('Upload files').setInputFiles({ name, mimeType: 'application/octet-stream', buffer: Buffer.alloc(tooBig, 1) });
			const entry = member.getByTestId('upload-entry').filter({ hasText: name });
			await expect(entry).toContainText('Failed: storage quota exceeded');
			await expect(entry.getByTestId('upload-quota')).toContainText('Your storage cap is reached');
			await member.waitForTimeout(3_000);
			expect(creations).toBe(1);
		});
	} finally {
		await api(adminToken, `/v1/admin/usage/users/${encodeURIComponent(subject)}/cap`, { method: 'DELETE' }).catch(() => undefined);
	}
});
