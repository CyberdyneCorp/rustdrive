/**
 * Phase-4a task 4.4: an S3 access key made in Settings works with aws-cli until it is revoked,
 * and its secret never reaches browser storage. Needs the stack of playwright.stack.config.ts with
 * the `s3` role served too (web/tests/stack/serve-rustdrive.sh serves it on 127.0.0.1:8081), and
 * aws-cli: `AWS_CLI` names the program (default `aws`), `RUSTDRIVE_S3_URL` the endpoint.
 */
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { expect, test, type Page } from '@playwright/test';
import { devUser } from './env.ts';
import { signIn } from './session.ts';

const S3_URL = process.env.RUSTDRIVE_S3_URL ?? 'http://127.0.0.1:8081';
const AWS_CLI = process.env.AWS_CLI ?? 'aws';
const LABEL = `aws-cli ${Date.now().toString(36)}`;

interface Credential {
	id: string;
	secret: string;
}

/** `aws s3api list-objects-v2` on the caller's personal drive: the exit code and output. */
async function listPersonal({ id, secret }: Credential): Promise<{ ok: boolean; output: string }> {
	const env = {
		PATH: process.env.PATH ?? '',
		AWS_ACCESS_KEY_ID: id,
		AWS_SECRET_ACCESS_KEY: secret,
		AWS_DEFAULT_REGION: 'us-east-1',
		// No local profile or credentials file may apply.
		AWS_CONFIG_FILE: '/dev/null',
		AWS_SHARED_CREDENTIALS_FILE: '/dev/null'
	};
	const args = ['--endpoint-url', S3_URL, 's3api', 'list-objects-v2', '--bucket', 'personal', '--max-items', '5'];
	try {
		const { stdout } = await promisify(execFile)(AWS_CLI, args, { env, timeout: 60_000 });
		return { ok: true, output: stdout };
	} catch (error) {
		const { stderr = '', message } = error as { stderr?: string; message: string };
		return { ok: false, output: stderr || message };
	}
}

/**
 * Everything the page could have persisted, contents included: web storage, cookies, every
 * record of every IndexedDB object store, and every Cache Storage entry's URL and body.
 */
async function browserStorage(page: Page): Promise<string> {
	const stored = await page.evaluate(async () => {
		const request = <T>(req: IDBRequest<T>) =>
			new Promise<T>((resolve, reject) => {
				req.onsuccess = () => resolve(req.result);
				req.onerror = () => reject(req.error);
			});
		const indexedDb: unknown[] = [];
		for (const { name } of await indexedDB.databases()) {
			if (!name) continue;
			const db = await request(indexedDB.open(name));
			for (const store of Array.from(db.objectStoreNames)) {
				const records = await request(db.transaction(store).objectStore(store).getAll());
				indexedDb.push({ name, store, records });
			}
			db.close();
		}
		const cached: string[] = [];
		for (const name of await caches.keys()) {
			const cache = await caches.open(name);
			for (const key of await cache.keys()) {
				cached.push(key.url, (await (await cache.match(key))?.text()) ?? '');
			}
		}
		return {
			local: Object.entries(localStorage),
			session: Object.entries(sessionStorage),
			cookies: document.cookie,
			indexedDb,
			cached
		};
	});
	const cookies = await page.context().cookies();
	return JSON.stringify({ stored, cookies });
}

test('the storage reader sees IndexedDB records and cached response bodies', async ({ page }) => {
	const canary = `canary-${Date.now().toString(36)}`;
	// A document of the app's origin that runs no script, so nothing navigates away (the app
	// itself sends a visitor without a session to sign in).
	await page.goto('/config.json');
	await page.evaluate(async (value) => {
		const db = await new Promise<IDBDatabase>((resolve, reject) => {
			const open = indexedDB.open('storage-reader-check');
			open.onupgradeneeded = () => open.result.createObjectStore('values');
			open.onsuccess = () => resolve(open.result);
			open.onerror = () => reject(open.error);
		});
		await new Promise<void>((resolve, reject) => {
			const tx = db.transaction('values', 'readwrite');
			tx.objectStore('values').put({ nested: { value: `idb-${value}` } }, 'k');
			tx.oncomplete = () => resolve();
			tx.onerror = () => reject(tx.error);
		});
		db.close();
		const cache = await caches.open('storage-reader-check');
		await cache.put('/storage-reader-check', new Response(`cache-${value}`));
	}, canary);
	const stored = await browserStorage(page);
	expect(stored).toContain(`idb-${canary}`);
	expect(stored).toContain(`cache-${canary}`);
});

test('an S3 key made in Settings lists a bucket with aws-cli until it is revoked', async ({ page }) => {
	let credential: Credential = { id: '', secret: '' };

	await test.step('create an S3 key in Settings', async () => {
		await signIn(page, devUser('member'));
		await page.goto('/settings/access-keys');
		await page.getByRole('button', { name: 'New credential' }).click();
		const form = page.getByRole('form', { name: 'Create a credential' });
		await form.getByLabel('S3 access key').check();
		await form.getByLabel('Label').fill(LABEL);
		await form.getByRole('button', { name: 'Create' }).click();
		const id = (await page.getByTestId('created-key-id').textContent())?.trim() ?? '';
		const secret = await page.getByLabel('Secret access key').inputValue();
		expect(id).toMatch(/^RDK[A-Z2-7]{17}$/);
		expect(secret).toHaveLength(40);
		credential = { id, secret };
	});

	await test.step('the secret is in no browser storage while it is shown', async () => {
		expect(await browserStorage(page)).not.toContain(credential.secret);
	});

	await test.step('aws-cli lists the personal drive with it', async () => {
		const listed = await listPersonal(credential);
		expect(listed.ok, listed.output).toBe(true);
	});

	await test.step('revoke it', async () => {
		await page.getByRole('button', { name: 'Done' }).click();
		const row = page.getByTestId('access-key').filter({ hasText: LABEL });
		await expect(row).toBeVisible();
		await row.getByRole('button', { name: `Revoke ${LABEL}` }).click();
		await page
			.getByRole('alertdialog', { name: 'Revoke credential' })
			.getByRole('button', { name: 'Revoke' })
			.click();
		await expect(row).toHaveCount(0);
	});

	await test.step('the next aws-cli call fails', async () => {
		// Revocation reaches the node's credential cache through the event bus (decision C4).
		await expect
			.poll(async () => (await listPersonal(credential)).ok, {
				timeout: 10_000,
				intervals: [0, 500, 1_000]
			})
			.toBe(false);
		const refused = await listPersonal(credential);
		expect(refused.output).toMatch(/InvalidAccessKeyId|AccessDenied|SignatureDoesNotMatch/);
	});

	await test.step('the secret never reached browser storage', async () => {
		await page.reload();
		await expect(page.getByRole('heading', { name: 'Access keys' })).toBeVisible();
		expect(await browserStorage(page)).not.toContain(credential.secret);
	});
});
