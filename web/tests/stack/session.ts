/** Signing in to the stack's Pyloros, from the browser and for direct API calls. */
import { execFileSync } from 'node:child_process';
import { expect, type Locator, type Page, type Request } from '@playwright/test';
import { API_URL, LOGIN_SCRIPT, PYLOROS_URL, WEB_URL, type DevUser } from './env.ts';

/**
 * Signs `user` in through Pyloros: the password sign-in that Pyloros' own login page posts,
 * which leaves its session cookie in the browser context, then the app's authorization-code
 * flow, which Pyloros answers without a prompt because `rustdrive-web` is a trusted client.
 */
export async function signIn(page: Page, user: DevUser): Promise<void> {
	const post = () =>
		page.context().request.post(`${PYLOROS_URL}/api/v1/auth/login`, {
			data: { email: user.email, password: user.password }
		});
	let login = await post();
	// Pyloros allows 10 password sign-ins per address per minute and the whole suite needs more:
	// a refused sign-in waits for the window to pass, once.
	if (login.status() === 429) {
		const retryAfter = Number(login.headers()['retry-after'] ?? '60');
		await page.waitForTimeout((Math.min(Number.isFinite(retryAfter) ? retryAfter : 60, 65) + 1) * 1000);
		login = await post();
	}
	expect(login.status(), await login.text()).toBe(200);
	await page.goto('/');
	await expect(page.getByTestId('user-name')).toBeVisible();
}

/**
 * Opens `path` and waits until the app has signed in again and is back on it. The app keeps its
 * session in memory, so every full page load runs the authorization-code flow through Pyloros
 * and `/auth/callback`. A reload issued before that round trip ends reloads the callback, whose
 * state the first load already spent, and the page stays on "does not belong to this browser
 * tab"; so this always navigates to `path` itself, never reloads, and returns once it is back.
 */
export async function openSignedIn(page: Page, path: string): Promise<void> {
	const target = new URL(path, WEB_URL);
	const [exchanged] = await Promise.all([
		page.waitForResponse(
			(r) => r.request().method() === 'POST' && r.url().startsWith(PYLOROS_URL) && new URL(r.url()).pathname.endsWith('/token')
		),
		page.goto(target.href)
	]);
	expect(exchanged.ok(), 'the sign-in round trip exchanged its code').toBe(true);
	await page.waitForURL((url) => url.pathname === target.pathname && url.search === target.search);
}

/**
 * Reopens `path` (by default the page's own) until `target` shows: for what reaches the page
 * after the request that caused it, such as a grant the relay delivers or a file a scan releases.
 */
export async function shownAfterReload(page: Page, target: Locator, path = page.url()): Promise<void> {
	expect(new URL(path, WEB_URL).pathname, 'reopen a page, not a sign-in response').not.toMatch(/^\/auth\//);
	await expect(async () => {
		await openSignedIn(page, path);
		await expect(target).toBeVisible({ timeout: 2_000 });
	}).toPass({ timeout: 60_000 });
}

/**
 * An access token for `user` from deploy/pyloros/login.sh, for setup the UI cannot do;
 * `adminScope` also asks for `rustdrive:admin`, which admin endpoints need.
 */
export function accessToken(user: DevUser, { adminScope = false } = {}): string {
	const args = adminScope ? [user.role, '--admin-scope'] : [user.role];
	return execFileSync(LOGIN_SCRIPT, args, { encoding: 'utf8' }).trim();
}

/** Calls the API with `token`; a non-2xx answer throws with its status and body. */
export async function api(token: string, path: string, init: RequestInit = {}): Promise<Response> {
	const response = await fetch(`${API_URL}${path}`, {
		...init,
		headers: { ...init.headers, authorization: `Bearer ${token}` }
	});
	if (!response.ok) throw new Error(`${init.method ?? 'GET'} ${path} -> ${response.status}: ${await response.text()}`);
	return response;
}

/** The bearer token in the authorization header of `request`, or an error naming its URL. */
export async function bearerToken(request: Request): Promise<string> {
	const token = /^Bearer (.+)$/.exec((await request.allHeaders()).authorization ?? '')?.[1];
	if (!token) throw new Error(`${request.url()} carries no bearer token`);
	return token;
}

/**
 * The identity-provider subject (the ID the share dialog takes for a user) of whoever sent
 * `request`, an API call of the signed-in app: read from its bearer token, so finding it costs no
 * extra sign-in against Pyloros' login rate limit.
 */
export async function subjectOf(request: Request): Promise<string> {
	const payload = (await bearerToken(request)).split('.')[1];
	if (!payload) throw new Error(`the access token sent to ${request.url()} is not a JWT`);
	const { sub } = JSON.parse(Buffer.from(payload, 'base64url').toString('utf8')) as { sub?: string };
	if (!sub) throw new Error(`the access token sent to ${request.url()} has no sub`);
	return sub;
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
