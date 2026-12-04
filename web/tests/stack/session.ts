/** Signing in to the stack's Pyloros, from the browser and for direct API calls. */
import { execFileSync } from 'node:child_process';
import { expect, type Page } from '@playwright/test';
import { API_URL, LOGIN_SCRIPT, PYLOROS_URL, type DevUser } from './env.ts';

/**
 * Signs `user` in through Pyloros: the password sign-in that Pyloros' own login page posts,
 * which leaves its session cookie in the browser context, then the app's authorization-code
 * flow, which Pyloros answers without a prompt because `rustdrive-web` is a trusted client.
 */
export async function signIn(page: Page, user: DevUser): Promise<void> {
	const login = await page.context().request.post(`${PYLOROS_URL}/api/v1/auth/login`, {
		data: { email: user.email, password: user.password }
	});
	expect(login.status(), await login.text()).toBe(200);
	await page.goto('/');
	await expect(page.getByTestId('user-name')).toBeVisible();
}

/** An access token for `user` from deploy/pyloros/login.sh, for setup the UI cannot do. */
export function accessToken(user: DevUser): string {
	return execFileSync(LOGIN_SCRIPT, [user.role], { encoding: 'utf8' }).trim();
}

async function api(token: string, path: string, init: RequestInit = {}): Promise<Response> {
	const response = await fetch(`${API_URL}${path}`, {
		...init,
		headers: { ...init.headers, authorization: `Bearer ${token}` }
	});
	if (!response.ok) throw new Error(`${init.method ?? 'GET'} ${path} -> ${response.status}: ${await response.text()}`);
	return response;
}

/** The id of the file called `name` in folder `parentId`. */
export async function fileId(token: string, parentId: string, name: string): Promise<string> {
	const params = new URLSearchParams({ parentId, pageSize: '1000' });
	const list = (await (await api(token, `/v1/files?${params}`)).json()) as { files: Array<{ id: string; name: string }> };
	const file = list.files.find((f) => f.name === name);
	if (!file) throw new Error(`no file ${name} in folder ${parentId}`);
	return file.id;
}

/** Uploads `content` as a new version of file `id` (the web app only uploads new files). */
export async function uploadVersion(token: string, id: string, content: string): Promise<void> {
	const params = new URLSearchParams({ uploadType: 'media', fileId: id });
	await api(token, `/v1/files?${params}`, { method: 'POST', headers: { 'content-type': 'text/plain' }, body: content });
}
