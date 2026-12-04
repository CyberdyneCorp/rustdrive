import { writeFile } from 'node:fs/promises';
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { API_URL, ISSUER } from './env.ts';

const MiB = 1024 * 1024;
/** The app sends 10 MiB chunks, so this is one full chunk and a 2 MiB last one. */
const FIRST_CHUNK = 10 * MiB;
const SIZE = 12 * MiB;

interface ServerUpload {
	offset: number;
	length: number;
	requests: Array<{ method: string; offset: number | null; token: string }>;
}

/** What the fake API holds for uploads of `name`. */
async function serverUploads(request: APIRequestContext, name: string): Promise<ServerUpload[]> {
	return (await request.get(`${API_URL}/__uploads?name=${encodeURIComponent(name)}`)).json();
}

const describe = (upload: ServerUpload | undefined) => upload?.requests.map((r) => `${r.method} ${r.offset ?? ''}`);

function sessionStorageDump(page: Page): Promise<Array<[string, string]>> {
	return page.evaluate(() => Object.entries(sessionStorage));
}

test('an upload interrupted by a reload resumes from the server offset with a fresh token', async ({
	page,
	request
}, testInfo) => {
	const name = `report-${testInfo.repeatEachIndex}.bin`;
	const path = testInfo.outputPath(name);
	await writeFile(path, Buffer.alloc(SIZE, 7));
	// The server stores the first chunk and leaves the second unanswered.
	await request.put(`${API_URL}/__hold?name=${name}`);

	await page.goto('/drives/drive-e2e');
	await page.getByLabel('Upload files').setInputFiles(path);
	await expect
		.poll(async () => describe((await serverUploads(request, name))[0]))
		.toEqual(['POST ', 'PATCH 0', `PATCH ${FIRST_CHUNK}`]);
	expect(await serverUploads(request, name)).toMatchObject([{ offset: FIRST_CHUNK, length: SIZE }]);

	// The tab remembers the upload URL, and nothing in session storage is a token.
	const tokens: string[] = await (await request.get(`${ISSUER}/__tokens`)).json();
	const stored = await sessionStorageDump(page);
	expect(stored.some(([key]) => key.startsWith('rustdrive.upload::'))).toBe(true);
	for (const token of tokens) expect(JSON.stringify(stored)).not.toContain(token);

	await page.reload();
	const entry = page.getByTestId('upload-entry').filter({ hasText: name });
	await expect(entry).toContainText('Interrupted');

	await request.delete(`${API_URL}/__hold?name=${name}`);
	await page.getByLabel('Upload files').setInputFiles(path);
	await expect(entry).toContainText('Done');
	await expect(page.getByRole('row', { name })).toBeVisible();

	// One upload, continued after a HEAD from the stored offset rather than created again.
	const [upload, ...others] = await serverUploads(request, name);
	expect(others).toEqual([]);
	expect(upload).toMatchObject({ offset: SIZE, length: SIZE });
	expect(describe(upload)).toEqual(['POST ', 'PATCH 0', `PATCH ${FIRST_CHUNK}`, 'HEAD ', `PATCH ${FIRST_CHUNK}`]);
	// The reload dropped the in-memory token: every request before it carries the first sign-in's
	// token, and every resumed request (HEAD and PATCH) the new sign-in's.
	const sent = upload!.requests.map((r) => r.token);
	const [before, after] = [sent[0]!, sent[3]!];
	expect(after).not.toBe(before);
	expect(sent.slice(0, 3)).toEqual([before, before, before]);
	expect(sent.slice(3)).toEqual([after, after]);
	expect(await (await request.get(`${ISSUER}/__tokens`)).json()).toEqual(expect.arrayContaining([before, after]));
	expect((await sessionStorageDump(page)).filter(([key]) => key.startsWith('rustdrive.upload::'))).toEqual([]);
});
